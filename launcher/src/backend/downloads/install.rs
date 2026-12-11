// ------------ Install ------------
// One game's install or update: the manager that owns it and the reconcile that brings its folder to the manifest.
// It reuses and patches installed files where it can, and previews what an install costs before it starts.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::control::Control;
use peebify_transfer::part::{discard_part, with_suffix};
use peebify_transfer::progress::gib;
use peebify_transfer::{progress, Sealed};
use serde_json::{json, Value};

use crate::backend::downloads::engine::{
    self, archive_space, ensure_disk_space, replacement_bytes, required_free_bytes, sizes_on_disk, status, BeforeWrite,
    FileProgress, JobCore, JobKind, MirrorSet, Stage, State, TransferJob, HEADROOM_INSTALL, READ_BACK_SHARE,
};
use crate::backend::downloads::extract::{self, remove_downloaded_packages, Extracted};
use crate::backend::downloads::manifest::{
    self, Base, Before, Cx, Delta, Entry, Hash, Manifest, PatchFile, PatchJob, Patched, Publisher, Source,
};
use crate::backend::downloads::members;
use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::downloads::repair::{self, behind_link, never_moved, remove_base, spelled_as, Cleaned, Pick};
use crate::backend::downloads::validator::{
    self, clear_install_marker, on_disk_stamp, prepare_install_dir, remove_part_files, undersized_files, Checked,
    Hashed, Record, RecordEntry, Triage, PATCH_SUFFIX, PENDING_SUFFIX, STAGED_SUFFIX,
};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{
    checksum_file, checksum_matches, finalize_replace, is_version_newer, manifest_key, remove_empty_parents, safe_join,
    CANCELLED_MSG,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;
use crate::backend::{err_response, ok_with};

const MAX_PACKAGE_REFETCH_ROUNDS: u32 = 3;
const MAX_LINK_REFRESHES: u32 = 3;

// Tells whether a download failed because the server refused its link, as it does once a signed link runs out.
fn link_refused(error: &str) -> bool {
    [401u16, 403, 410].iter().any(|status| {
        error.contains(&format!("HTTP {status} for ")) || error.contains(&format!("HTTP Error: {status} for "))
    })
}

// Points each file at the fresh manifest's link for the same file, keeping the old link for any it no longer lists.
fn relinked(files: Vec<Entry>, fresh: &Manifest) -> Vec<Entry> {
    let key = crate::backend::system::fs_util::manifest_key;
    let links: std::collections::HashMap<String, &Entry> =
        fresh.files().chain(&fresh.listed).map(|entry| (key(&entry.path), entry)).collect();
    files
        .into_iter()
        .map(|file| match links.get(&key(&file.path)) {
            Some(link) if link.size == file.size && link.hash == file.hash => {
                Entry { source: link.source.clone(), ..file }
            }
            _ => file,
        })
        .collect()
}

// Joins a base URL and a path with exactly one slash between them.
pub fn combine_url(base: &str, part: &str) -> String {
    let base = base.strip_suffix('/').unwrap_or(base);
    let part = part.strip_prefix('/').unwrap_or(part);
    format!("{base}/{part}")
}

// Percent-encodes text for a URL, leaving only RFC 3986's unreserved characters as they are.
pub fn url_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// Percent-encodes each part of a file's relative path while keeping its slashes.
pub fn encode_path(path: &str) -> String {
    path.split('/').map(url_component).collect::<Vec<_>>().join("/")
}

// Joins a base URL and a file's relative path as named on disk, percent-encoding the path.
pub fn file_url(base: &str, path: &str) -> String {
    combine_url(base, &encode_path(path))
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
            crate::backend::library::launch::local_game_version_for(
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
        let before = repair::installed_before(&publisher, dir).await;
        let cx = Cx { app: &self.app, profile, dir, purpose: JobKind::Install, job: self.transfer_job(dir) };
        let mut manifest = self.cancellable(publisher.manifest(&cx)).await?;
        self.set_patch(&manifest.version);
        self.install_mirrors(manifest.mirrors.clone());
        prepare_install_dir(dir, &self.profile_id())?;
        manifest.containers.iter().for_each(|c| extract::remove_other_packages(dir, c));
        let stage = Stage::at(dir, &manifest.version);
        let chunk_dirs = engine::staged_chunk_dirs(dir, &manifest.version);
        if engine::attach_chunks(&mut manifest, chunk_dirs) {
            log::info!("{}: chunks for {} come from the pre-download first.", self.profile_id(), manifest.version);
        }
        let placed = engine::place_patches(dir, &stage).await;
        if placed > 0 {
            log::info!("{}: {placed} pre-downloaded patch(es) were put in place.", self.profile_id());
        }

        self.verified.lock().clear();
        let files: Vec<Entry> = manifest.files().cloned().collect();
        let (path, listed, triaging) = (dir.to_path_buf(), files.clone(), Arc::clone(&publisher));
        let triage = host::spawn_blocking(move || triaging.triage(&path, &listed))
            .await
            .map_err(|e| format!("install record task panicked: {e}"))?;
        let extras = up_front(dir, &manifest, &before.record, &triage).await;
        let (fetch, hashed) = plan(self, &self.profile_id(), triage, &files, extras, &manifest.version, dir).await?;
        let mut sealed = Sealed::nothing_written();
        if fetch.is_empty() {
            log::info!("All files are valid for {}, no download needed.", self.profile_id());
        }
        let (early, last) = launched_last(&fetch, game_profiles::executable_name(profile));
        let reuse = plan_reuse(dir, &manifest, &before.record, &early).await;
        let spoken_for = reuse_targets(&reuse, false);
        let patches = delta_plan(self, dir, &manifest, &before.record, &early, &spoken_for, &hashed).await?;
        if !fetch.is_empty() || !manifest.containers.is_empty() {
            self.ensure_room(&manifest, &fetch, &reuse, &patches, dir, &stage).await?;
        }
        let mut patched = Patching::default();
        if !fetch.is_empty() {
            if !manifest.entries.is_empty() {
                validator::hold_record(dir, &manifest.version).await;
            }
            patched = run(self, dir, &manifest, reuse, patches, early, &hashed).await?;
            let mut fetch = std::mem::take(&mut patched.fetch);
            let taken = engine::place_files(self, dir, &stage, &mut fetch).await?;
            patched.written.extend(taken);
            if !patched.written.is_empty() {
                sealed = extract::seal_extracted(vec![Extracted::Files(std::mem::take(&mut patched.written))]).await?;
            }
            if !fetch.is_empty() || !last.is_empty() {
                Steps::begin_round(self, &[fetch.as_slice(), last.as_slice()].concat(), None);
            }
            if !fetch.is_empty() {
                sealed = self.download_fresh(&publisher, &cx, manifest.expiring, fetch.clone(), dir).await?;
            }
            if !last.is_empty() {
                log::info!("Every other file is in place, so the game's executable goes in last.");
                let mut last = last;
                let taken = engine::place_files(self, dir, &stage, &mut last).await?;
                if !taken.is_empty() {
                    sealed = extract::seal_extracted(vec![Extracted::Files(taken)]).await?;
                }
                if !last.is_empty() {
                    sealed = self.download_fresh(&publisher, &cx, manifest.expiring, last.clone(), dir).await?;
                }
                fetch.extend(last);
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
        stage: &Stage,
    ) -> Result<(), String> {
        let (moved, patched) = (reuse_targets(reuse, true), patched_outputs(patches));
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
            (self.update_write_bytes(dir, &whole, stage.files()).await?, 1.0)
        } else {
            let unpacked = manifest.listed.iter().map(|f| f.size).sum::<u64>() + manifest.containers.iter().map(|c| c.room).sum::<u64>();
            archive_space(download, unpacked)
        };
        let write_bytes = write_bytes.saturating_add(patch_room(dir, patches).await);
        ensure_disk_space(dir, write_bytes, multiplier, HEADROOM_INSTALL)?;
        let largest = fetch.iter().map(|f| f.size).max().unwrap_or(0);
        match crate::backend::system::fs_util::fat_limit_message(dir, largest) {
            Some(hint) => Err(hint),
            None => Ok(()),
        }
    }

    // Works out on a worker thread how much disk space writing the files needs, leaving out pre-downloaded ones.
    async fn update_write_bytes(&self, dir: &Path, files: &[Entry], staged: PathBuf) -> Result<u64, String> {
        let (dir, mut files) = (dir.to_path_buf(), files.to_vec());
        host::spawn_blocking(move || {
            if staged.is_dir() {
                files.retain(|entry| entry.chunked() || !whole_at(&staged, entry));
            }
            write_bytes(&dir, &files, peebify_transfer::ledger::CHECKPOINT_BYTES)
        })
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

    // Downloads the files, asking the publisher for fresh links and going on when the server refuses expired ones.
    async fn download_fresh(
        self: &Arc<Self>,
        publisher: &Arc<dyn Publisher>,
        cx: &Cx<'_>,
        expiring: bool,
        mut files: Vec<Entry>,
        dir: &Path,
    ) -> Result<Sealed, String> {
        let mut refreshed = 0;
        loop {
            match self.execute_download(files.clone(), dir).await {
                Err(e) if expiring && refreshed < MAX_LINK_REFRESHES && !self.is_cancelled() && link_refused(&e) => {
                    refreshed += 1;
                    log::info!("{}: the download links ran out ({e}), so fresh ones are asked for.", self.profile_id());
                    let fresh = self.cancellable(publisher.manifest(cx)).await?;
                    files = relinked(files, &fresh);
                }
                done => return done,
            }
        }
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
        let unremoved = patched.unremoved;
        let mut cleaned =
            repair::finalize_cleanup(&self.core, publisher, cx, &manifest, before, unremoved, false, Pick::All).await;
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
            validator::write_local_index(dir, &indexed(&manifest, files));
        }
        engine::settle(dir, &manifest.version).await;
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
            super::commands::mark_update_incomplete(&self.app, &self.profile_id());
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

// Returns what the local index lists: the files fetched, with archives swapped for what they unpacked when known.
fn indexed(manifest: &Manifest, fetched: &[Entry]) -> Vec<Entry> {
    match manifest.listed.is_empty() {
        true => fetched.to_vec(),
        false => manifest.installed(),
    }
}

// Splits the files to fetch into the rest and the game's executable, which goes in once everything else is sealed.
fn launched_last(fetch: &[Entry], executable: &str) -> (Vec<Entry>, Vec<Entry>) {
    let key = crate::backend::system::fs_util::manifest_key;
    let exe = key(executable);
    fetch.iter().cloned().partition(|f| exe.is_empty() || key(&f.path) != exe)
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

// ------------ Pre-download ------------
// Fetches what the next version (or an update out while the game runs) needs and the game cannot give into its
// staging folder, never into the game. Patches, chunks and whole files are kept apart until every one checks out.

const NONE_OFFERED: &str = "No pre-download is offered for this game right now.";
const PACKAGED: &str = "This update comes in packages, so it is installed once the game is closed.";
const CHECKING_STAGED: &str = "Checking the pre-downloaded files...";

// Tells whether the folder holds the entry whole at its size, with no unfinished marker beside it.
fn whole_at(dir: &Path, entry: &Entry) -> bool {
    let Ok(path) = safe_join(dir, &entry.path) else {
        return false;
    };
    let sized = std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == entry.size);
    sized && !peebify_transfer::part::with_suffix(&path, PENDING_SUFFIX).exists()
}

impl GameDownloadManager {
    // Runs the pre-download of the next version, or the released update with live, into the staging folder.
    pub async fn predownload_game(self: &Arc<Self>, dir: &Path, live: bool) -> Value {
        let Some(_power) = self.begin() else {
            return err_response("A download is already in progress.");
        };
        self.install_writes.begin(false);
        self.mirrors.reset(Vec::new(), None);
        log::info!("Pre-download for {} starting in {}", self.profile_id(), dir.display());
        let result = if self.is_cancelled() {
            Err("Download aborted by user.".to_string())
        } else {
            self.stage_next(dir, live).await
        };
        self.end();
        self.install_writes.end();
        self.verified.lock().clear();
        self.gate.clear_paused();
        self.clear_update_cache();
        match result {
            Ok(response) => response,
            Err(e) => self.fail(&e, None),
        }
    }

    // Plans the next or released version against the installed files and fetches what is missing into the staging.
    async fn stage_next(self: &Arc<Self>, dir: &Path, live: bool) -> Result<Value, String> {
        let profile = self.profile();
        let publisher = manifest::publisher(profile);
        self.core.stage_round(None);
        self.send_progress(Phase::Scanning, status::FETCHING_CONFIG, json!({}));
        let cx = Cx { app: &self.app, profile, dir, purpose: JobKind::Install, job: self.transfer_job(dir) };
        let manifest = match live {
            true => self.cancellable(publisher.manifest(&cx)).await?,
            false => self.cancellable(publisher.predownload(&cx)).await?.ok_or(NONE_OFFERED)?,
        };
        if !manifest.containers.is_empty() {
            return Err(PACKAGED.to_string());
        }
        let version = manifest.version.clone();
        let installed = publisher.installed_version(dir);
        if !installed.as_deref().is_some_and(|installed| is_version_newer(&version, installed)) {
            return Err(format!("Version {version} is not newer than the installed game, so nothing is fetched."));
        }
        match live {
            true => engine::drop_reached(dir, installed).await,
            false => engine::keep_only(dir, &version).await,
        }
        let stage = Stage::at(dir, &version);
        if stage.is_done(&version) {
            log::info!("{}: version {version} is already pre-downloaded.", self.profile_id());
            return Ok(self.staged(&version, stage.state().map_or(0, |state| state.bytes)));
        }
        stage.save(&State { version: version.clone(), done: false, bytes: 0 })?;
        self.set_patch(&version);
        self.install_mirrors(manifest.mirrors.clone());

        let before = repair::installed_before(&publisher, dir).await;
        let files: Vec<Entry> = manifest.files().cloned().collect();
        let (path, listed, triaging) = (dir.to_path_buf(), files.clone(), Arc::clone(&publisher));
        let triage = host::spawn_blocking(move || triaging.triage(&path, &listed))
            .await
            .map_err(|e| format!("install record task panicked: {e}"))?;
        let extras = up_front(dir, &manifest, &before.record, &triage).await;
        let (fetch, hashed) = plan(self, &self.profile_id(), triage, &files, extras, &version, dir).await?;
        let reuse = plan_reuse(dir, &manifest, &before.record, &fetch).await;
        let spoken_for = reuse_targets(&reuse, false);
        let patches = delta_plan(self, dir, &manifest, &before.record, &fetch, &spoken_for, &hashed).await?;
        let covered = patched_outputs(&patches);
        let wanted = |entry: &Entry| {
            let key = manifest_key(&entry.path);
            !spoken_for.contains(&key) && !covered.contains(&key)
        };
        let (chunked, whole): (Vec<Entry>, Vec<Entry>) = fetch.into_iter().filter(wanted).partition(Entry::chunked);

        let release_room = self.update_write_bytes(dir, &chunked, PathBuf::new()).await?
            + apply_room(dir, &patches).await;
        let patch_files = self.unstaged(&stage.patches(), patch_entries(&patches)).await?;
        let whole = self.unstaged(&stage.files(), whole).await?;
        let chunk_dir = stage.chunks();
        let (chunked, chunk_list) = host::spawn_blocking(move || manifest::unstaged_chunks(&chunk_dir, &chunked))
            .await
            .map_err(|e| format!("pre-download planning task panicked: {e}"))?;
        let everything: Vec<Entry> = [patch_files.as_slice(), whole.as_slice(), chunk_list.as_slice()].concat();
        let room: u64 = everything.iter().map(|entry| entry.size).sum();
        if !everything.is_empty() {
            ensure_disk_space(dir, room.saturating_add(release_room), 1.0, HEADROOM_INSTALL)?;
            log::info!(
                "{}: pre-downloading {} patch(es), {} file(s) and {} chunk(s) for {version}, {:.2} GB.",
                self.profile_id(),
                patch_files.len(),
                whole.len(),
                chunk_list.len(),
                room as f64 / f64::from(1u32 << 30)
            );
            Steps::begin_round(self, &everything, None);
        }
        let patched = if patch_files.is_empty() {
            None
        } else {
            Some(self.execute_download(patch_files.clone(), &stage.patches()).await?)
        };
        let fetched = match whole.is_empty() {
            true => None,
            false => Some(self.execute_download(whole.clone(), &stage.files()).await?),
        };
        if !chunked.is_empty() {
            self.stash(dir, &stage, &chunked).await?;
        }
        self.core.stage_round(None);
        if let Some(sealed) = patched {
            verify_fetched(self, &self.verified, &patch_files, patch_files.clone(), sealed, &stage.patches()).await?;
        }
        if let Some(sealed) = fetched {
            verify_fetched(self, &self.verified, &whole, whole.clone(), sealed, &stage.files()).await?;
        }
        let bytes = stage.size().await;
        stage.save(&State { version: version.clone(), done: true, bytes })?;
        let gib = bytes as f64 / f64::from(1u32 << 30);
        log::info!("{}: version {version} is pre-downloaded, {gib:.2} GB staged.", self.profile_id());
        Ok(self.staged(&version, bytes))
    }

    // Leaves out the entries the staging folder already holds whole and checked.
    async fn unstaged(self: &Arc<Self>, at: &Path, files: Vec<Entry>) -> Result<Vec<Entry>, String> {
        let (path, listed) = (at.to_path_buf(), files.clone());
        let whole = move || listed.into_iter().filter(|entry| whole_at(&path, entry)).collect::<Vec<Entry>>();
        let held = host::spawn_blocking(whole)
            .await
            .map_err(|e| format!("pre-download check task panicked: {e}"))?;
        if held.is_empty() {
            return Ok(files);
        }
        let invalid = Steps::check(self, at, held.clone(), CHECKING_STAGED, false).await?.invalid;
        let refused: HashSet<String> = invalid.iter().map(|entry| manifest_key(&entry.path)).collect();
        let good: HashSet<String> =
            held.iter().map(|entry| manifest_key(&entry.path)).filter(|key| !refused.contains(key)).collect();
        Ok(files.into_iter().filter(|entry| !good.contains(&manifest_key(&entry.path))).collect())
    }

    // Fetches the chunks into the staging folder while progress is published on a timer.
    async fn stash(self: &Arc<Self>, dir: &Path, stage: &Stage, chunked: &[Entry]) -> Result<(), String> {
        self.tracker.set_phase("downloading");
        self.report_transfer();
        let _publisher = self.core.publish_while_transferring();
        let hooks = Arc::new(FileProgress::transfer(&self.core).on(&self.mirrors));
        manifest::stash_chunks(&stage.chunks(), chunked, self.transfer_job(dir), hooks).await?;
        if self.is_cancelled() {
            return Err("Download was cancelled by the user.".to_string());
        }
        Ok(())
    }

    // Reports the pre-download complete and returns its result.
    fn staged(&self, version: &str, bytes: u64) -> Value {
        self.send_progress(Phase::Done, status::COMPLETED, json!({ "percentage": 100 }));
        ok_with(json!({ "version": version, "stagedBytes": bytes, "predownload": true }))
    }
}

// ------------ Patch Updates ------------
// An update can skip downloading a file by reusing an installed copy under another name or by patching old files.
// Both are only optimisations: a file goes in once it matches its entry, and any failure falls back to the download.

const ABORTED: &str = "Download aborted by user.";
const SMALL_DELTA_BYTES: u64 = 64 << 20;
const DELTA_LANES: u32 = 4;
const COPY_BUFFER: usize = 1 << 20;

#[derive(Default)]
pub(super) struct Patching {
    pub(super) fetch: Vec<Entry>,
    pub(super) written: Vec<PathBuf>,
    pub(super) unremoved: Vec<RecordEntry>,
    pub(super) freed_bytes: u64,
    pub(super) freed_files: u64,
}

// Returns the manifest keys of the given entries.
fn keys<'a>(files: impl IntoIterator<Item = &'a Entry>) -> HashSet<String> {
    files.into_iter().map(|file| manifest_key(&file.path)).collect()
}

// Tells whether the checksum is strong enough to match files by, MD5 or CRC64.
fn strong(hash: Hash) -> bool {
    matches!(hash, Hash::Md5(_) | Hash::Crc64(_))
}

// Fails with the abort message when the job has been cancelled.
fn check_control(control: &dyn Control) -> Result<(), String> {
    peebify_transfer::check_cancel(control, ABORTED)
}

// Tells whether two checksums are of the same kind.
fn same_kind(a: Hash, b: Hash) -> bool {
    std::mem::discriminant(&a) == std::mem::discriminant(&b)
}

// Maps each recorded file by its key, or nothing when the record is held back.
fn recorded_files(record: &Record) -> HashMap<String, &RecordEntry> {
    record.files().iter().filter(|_| !record.held()).map(|file| (manifest_key(&file.path), file)).collect()
}

// Tells whether the record vouches for the file at this size, time and checksum.
fn vouched_by(recorded: &HashMap<String, &RecordEntry>, key: &str, size: u64, hash: Hash, mtime: u64) -> bool {
    recorded
        .get(key)
        .is_some_and(|file| file.size == size && file.mtime == Some(mtime) && file.hash.eq_ignore_ascii_case(&hash.expected()))
}

// Reads the size and time of each file, leaving out those missing or behind a link.
fn plain_stamps(dir: &Path, paths: Vec<String>) -> HashMap<String, Option<(u64, u64)>> {
    let plain = |rel: &str| safe_join(dir, rel).is_ok_and(|file| !behind_link(dir, &file));
    paths.into_iter().map(|rel| (manifest_key(&rel), on_disk_stamp(dir, &rel).filter(|_| plain(&rel)))).collect()
}

// ------------ Reuse by Hash ------------
// A file the record vouches for, with the size and checksum an entry asks for, stands in for that entry's download:
// moved when the new build drops its old name, copied otherwise.
pub(super) struct Reuse {
    from: RecordEntry,
    to: Entry,
    moved: bool,
}

// Plans which fetched entries an installed file with the same size and checksum can stand in for.
pub(super) async fn plan_reuse(dir: &Path, manifest: &Manifest, record: &Record, fetch: &[Entry]) -> Vec<Reuse> {
    if record.held() || record.is_empty() || fetch.is_empty() {
        return Vec::new();
    }
    let wanted = keys(fetch);
    let kept = keys(manifest.files().chain(&manifest.listed));
    let bases: HashSet<String> = manifest.deltas.iter().flat_map(|d| d.bases.iter().map(|b| manifest_key(&b.path))).collect();
    let mut held: HashMap<(u64, String), &RecordEntry> = HashMap::new();
    for file in record.files() {
        if file.mtime.is_some() && strong(Hash::parse(&file.hash)) && !wanted.contains(&manifest_key(&file.path)) {
            held.entry((file.size, file.hash.to_lowercase())).or_insert(file);
        }
    }
    let mut pairs: Vec<(RecordEntry, Vec<Entry>)> = Vec::new();
    for entry in fetch.iter().filter(|entry| entry.size > 0 && strong(entry.hash)) {
        let Some(from) = held.get(&(entry.size, entry.hash.expected())) else {
            continue;
        };
        match pairs.iter_mut().find(|(source, _)| source.path == from.path) {
            Some((_, targets)) => targets.push(entry.clone()),
            None => pairs.push(((*from).clone(), vec![entry.clone()])),
        }
    }
    let dir = dir.to_path_buf();
    let untouched = host::spawn_blocking(move || {
        let real_dir = std::fs::canonicalize(&dir).ok();
        pairs.retain(|(from, _)| {
            let plain = |path: &PathBuf| !behind_link(&dir, path) && real_dir.as_deref().is_some_and(|real| spelled_as(real, path, &manifest_key(&from.path)));
            safe_join(&dir, &from.path).is_ok_and(|path| plain(&path)) && from.untouched(&dir)
        });
        pairs
    })
    .await
    .unwrap_or_default();
    let mut reuse = Vec::new();
    for (from, targets) in untouched {
        let key = manifest_key(&from.path);
        let droppable = !kept.contains(&key) && !bases.contains(&key) && !never_moved(&key);
        let last = targets.len() - 1;
        for (index, to) in targets.into_iter().enumerate() {
            reuse.push(Reuse { from: from.clone(), to, moved: droppable && index == last });
        }
    }
    reuse
}

// Returns the keys of the files reuse places, or only of those it moves when asked.
pub(super) fn reuse_targets(reuse: &[Reuse], moved_only: bool) -> HashSet<String> {
    reuse.iter().filter(|r| r.moved || !moved_only).map(|r| manifest_key(&r.to.path)).collect()
}

// Copies a file in large chunks and fails if it was cancelled or its size changed meanwhile.
fn copy_file(from: &Path, to: &Path, size: u64, control: &dyn Control) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("could not copy {} ({e})", from.display());
    let mut source = std::fs::File::open(from).map_err(failed)?;
    let mut target = std::fs::File::create(to).map_err(failed)?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut copied = 0u64;
    loop {
        check_control(control)?;
        let read = source.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read]).map_err(failed)?;
        copied += read as u64;
    }
    if copied != size {
        return Err(format!("{} changed while it was copied", from.display()));
    }
    Ok(())
}

// Moves or copies the recorded file into place, failing when it is no longer the one recorded.
fn place(dir: &Path, reuse: &Reuse, control: &dyn Control) -> Result<PathBuf, String> {
    let (from, to) = (safe_join(dir, &reuse.from.path)?, safe_join(dir, &reuse.to.path)?);
    if behind_link(dir, &from) || behind_link(dir, &to) || !reuse.from.untouched(dir) {
        return Err(format!("{} is no longer the file that was recorded", reuse.from.path));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("could not create {} ({e})", parent.display()))?;
    }
    if reuse.moved {
        finalize_replace(&from, &to)?;
        remove_empty_parents(&from, dir);
    } else {
        let staged = with_suffix(&to, STAGED_SUFFIX);
        let still = || reuse.from.untouched(dir).then_some(()).ok_or_else(|| format!("{} changed while it was copied", reuse.from.path));
        let copied = copy_file(&from, &staged, reuse.from.size, control).and_then(|()| still()).and_then(|()| finalize_replace(&staged, &to));
        if copied.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        copied?;
    }
    let _ = std::fs::remove_file(with_suffix(&to, PENDING_SUFFIX));
    Ok(to)
}

// Places every planned reuse and takes those files off the fetch list, downloading any that fail instead.
async fn run_reuse<S: Steps + ?Sized>(s: &S, dir: &Path, reuse: Vec<Reuse>, patching: &mut Patching) -> Result<(), String> {
    if reuse.is_empty() {
        return Ok(());
    }
    let targets: Vec<Entry> = reuse.iter().map(|item| item.to.clone()).collect();
    s.begin_round(&targets, Some("Reusing files already installed..."));
    s.note_write();
    let (dir, control) = (dir.to_path_buf(), s.control());
    let placed = host::spawn_blocking(move || {
        let mut placed: Vec<(Reuse, PathBuf)> = Vec::new();
        for item in reuse {
            check_control(control.as_ref())?;
            match place(&dir, &item, control.as_ref()) {
                Ok(path) => placed.push((item, path)),
                Err(e) if control.is_cancelled() => return Err(e),
                Err(e) => log::warn!("{} is downloaded instead of reused: {e}.", item.to.path),
            }
        }
        Ok(placed)
    })
    .await
    .map_err(|e| format!("reuse task panicked: {e}"))??;
    if placed.is_empty() {
        return Ok(());
    }
    let done: HashSet<String> = placed.iter().map(|(item, _)| manifest_key(&item.to.path)).collect();
    let bytes: u64 = placed.iter().map(|(item, _)| item.to.size).sum();
    log::info!(
        "Reused {} file(s) the install already held under another name ({} moved), {:.2} GB not downloaded.",
        placed.len(),
        placed.iter().filter(|(item, _)| item.moved).count(),
        gib(bytes as f64)
    );
    patching.fetch.retain(|entry| !done.contains(&manifest_key(&entry.path)));
    patching.written.extend(placed.into_iter().map(|(_, path)| path));
    Ok(())
}

// ------------ Checked Up Front ------------
// Old files the patches read and patches left from an earlier run are hashed in the same Check as the file list.
// A file that check reads anyway, at the same size and kind of checksum, is left to it.

// Lists the old files the patches read and any patches already fetched, for hashing in the update's Check.
pub(super) async fn up_front(dir: &Path, manifest: &Manifest, record: &Record, triage: &Triage) -> Vec<Entry> {
    if manifest.deltas.is_empty() {
        return Vec::new();
    }
    let listed: HashMap<String, &Entry> = manifest.entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let hashing: HashMap<String, (u64, Hash)> = manifest
        .files()
        .filter(|file| file.hash != Hash::None && !file.in_place())
        .map(|file| (manifest_key(&file.path), (file.size, file.hash)))
        .filter(|(key, _)| !triage.trusted.contains(key) && !triage.stale.contains(key))
        .collect();
    let (mut bases, mut patches, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for delta in &manifest.deltas {
        let outputs: Option<Vec<&Entry>> = delta.outputs.iter().map(|path| listed.get(&manifest_key(path)).copied()).collect();
        let Some(outputs) = outputs.filter(|outputs| outputs.iter().all(|output| output.hash != Hash::None)) else {
            continue;
        };
        let saved: u64 = outputs.iter().filter(|output| !triage.trusted.contains(&manifest_key(&output.path))).map(|o| o.fetch_size()).sum();
        if outputs.is_empty() || delta.patch.size == 0 || delta.patch.size >= saved {
            continue;
        }
        for base in delta.bases.iter().filter(|base| base.hash != Hash::None) {
            let key = manifest_key(&base.path);
            let hashed_there = hashing.get(&key).is_some_and(|(size, hash)| *size == base.size && same_kind(*hash, base.hash));
            if !hashed_there && seen.insert(key) {
                bases.push(Entry::new(base.path.clone(), base.size, base.hash, ""));
            }
        }
        if delta.patch.hash != Hash::None {
            patches.push(delta.patch.entry(format!("{}{PATCH_SUFFIX}", outputs[0].path)));
        }
    }
    let (path, paths) = (dir.to_path_buf(), bases.iter().chain(&patches).map(|entry| entry.path.to_string()).collect());
    let stamps = host::spawn_blocking(move || plain_stamps(&path, paths)).await.unwrap_or_default();
    let on_disk = |entry: &Entry| stamps.get(&manifest_key(&entry.path)).copied().flatten().filter(|(len, _)| *len == entry.size);
    let recorded = recorded_files(record);
    bases.retain(|base| on_disk(base).is_some_and(|(_, mtime)| !vouched_by(&recorded, &manifest_key(&base.path), base.size, base.hash, mtime)));
    patches.retain(|patch| on_disk(patch).is_some());
    bases.extend(patches);
    bases
}

// ------------ Planning ------------
// A delta is used when it writes a fetched file, costs less than that fetch, and its outputs and old files check out.
// An old file accepted by its size alone is read but never removed.
pub(super) struct Planned<'a> {
    delta: &'a Delta,
    outputs: Vec<Entry>,
    wanted: Vec<bool>,
    stamps: Vec<Option<u64>>,
}

impl Planned<'_> {
    // Returns the total size of the files the patch writes.
    fn bytes(&self) -> u64 {
        self.outputs.iter().map(|output| output.size).sum()
    }

    // Returns where the patch file is downloaded to, beside its first output.
    fn patch_path(&self) -> String {
        format!("{}{PATCH_SUFFIX}", self.outputs[0].path)
    }

    // Returns the outputs the update actually wants from this patch.
    fn written(&self) -> impl Iterator<Item = &Entry> {
        self.outputs.iter().zip(&self.wanted).filter(|(_, wanted)| **wanted).map(|(output, _)| output)
    }
}

// Returns the keys of every file the planned patches write.
pub(super) fn patched_outputs(planned: &[Planned<'_>]) -> HashSet<String> {
    planned.iter().flat_map(|plan| plan.written().map(|output| manifest_key(&output.path))).collect()
}

// Returns each planned patch as the entry that fetches it to where an update looks for it.
pub(super) fn patch_entries(planned: &[Planned<'_>]) -> Vec<Entry> {
    planned.iter().map(|plan| plan.delta.patch.entry(plan.patch_path())).collect()
}

// Picks the deltas worth using and drops those whose old files are missing or not what the patch expects.
pub(super) async fn delta_plan<'a, S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    manifest: &'a Manifest,
    record: &Record,
    fetch: &[Entry],
    spoken_for: &HashSet<String>,
    hashed: &Hashed,
) -> Result<Vec<Planned<'a>>, String> {
    if manifest.deltas.is_empty() || fetch.is_empty() {
        return Ok(Vec::new());
    }
    let listed: HashMap<String, &Entry> = manifest.entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let costs: HashMap<String, u64> =
        fetch.iter().map(|entry| (manifest_key(&entry.path), entry.fetch_size())).filter(|(key, _)| !spoken_for.contains(key)).collect();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut planned: Vec<Planned<'a>> = Vec::new();
    let mut unusable = 0usize;
    for delta in &manifest.deltas {
        let output_keys: Vec<String> = delta.outputs.iter().map(|path| manifest_key(path)).collect();
        let saved: u64 = output_keys.iter().filter_map(|key| costs.get(key)).sum();
        if saved == 0 {
            continue;
        }
        let outputs: Vec<Entry> = output_keys.iter().filter_map(|key| listed.get(key).map(|entry| (*entry).clone())).collect();
        let sound = outputs.len() == delta.outputs.len()
            && outputs.iter().all(|output| output.hash != Hash::None)
            && output_keys.iter().all(|key| !claimed.contains(key));
        if !sound || delta.patch.size == 0 || delta.patch.size >= saved {
            unusable += 1;
            continue;
        }
        claimed.extend(output_keys.iter().cloned());
        let wanted = output_keys.iter().map(|key| costs.contains_key(key)).collect();
        planned.push(Planned { delta, outputs, wanted, stamps: Vec::new() });
    }
    if unusable > 0 {
        log::info!("{unusable} patch(es) are not used: they save nothing, or the file list cannot check what they write.");
    }
    if planned.is_empty() {
        return Ok(planned);
    }

    let bases: Vec<String> = planned.iter().flat_map(|plan| plan.delta.bases.iter().map(|b| b.path.to_string())).collect();
    let path = dir.to_path_buf();
    let stamps: HashMap<String, Option<(u64, u64)>> = host::spawn_blocking(move || plain_stamps(&path, bases))
        .await
        .map_err(|e| format!("patch planning task panicked: {e}"))?;
    let recorded = recorded_files(record);
    let mut unsure: HashMap<String, Entry> = HashMap::new();
    let mut absent: HashSet<String> = HashSet::new();
    for base in planned.iter().flat_map(|plan| &plan.delta.bases) {
        let key = manifest_key(&base.path);
        match stamps.get(&key).copied().flatten() {
            Some((len, mtime)) if len == base.size => {
                if base.hash == Hash::None || vouched_by(&recorded, &key, base.size, base.hash, mtime) {
                    continue;
                }
                match hashed.knows(&key, Some((len, mtime)), base.hash) {
                    Some(true) => {}
                    Some(false) => {
                        absent.insert(key);
                    }
                    None => {
                        unsure.entry(key).or_insert_with(|| Entry::new(base.path.clone(), base.size, base.hash, ""));
                    }
                }
            }
            _ => {
                absent.insert(key);
            }
        }
    }
    let unsure: Vec<Entry> = unsure.into_values().collect();
    if !unsure.is_empty() {
        log::info!("Checking {} installed file(s) the patches are made for...", unsure.len());
        let differing = s.check(dir, unsure, "Checking the files to patch...", false).await?.invalid;
        absent.extend(keys(&differing));
    }
    let before = planned.len();
    planned.retain(|plan| plan.delta.bases.iter().all(|base| !absent.contains(&manifest_key(&base.path))));
    if planned.len() < before {
        log::info!(
            "{} patch(es) do not fit the installed files, so the files they cover are downloaded in full.",
            before - planned.len()
        );
    }
    for plan in &mut planned {
        let proven = |base: &Base| stamps.get(&manifest_key(&base.path)).copied().flatten().filter(|_| base.hash != Hash::None);
        plan.stamps = plan.delta.bases.iter().map(|base| proven(base).map(|(_, mtime)| mtime)).collect();
    }
    Ok(planned)
}

// Returns the room patching needs: growth plus one big patch or the small ones run together.
pub(super) fn delta_bytes(deltas: &[(u64, u64, bool)]) -> u64 {
    let growth: u64 = deltas.iter().map(|(growth, _, _)| growth).sum();
    let alone = deltas.iter().filter(|(_, _, small)| !small).map(|(_, staged, _)| *staged).max().unwrap_or(0);
    let mut small: Vec<u64> = deltas.iter().filter(|(_, _, small)| *small).map(|(_, staged, _)| *staged).collect();
    small.sort_unstable_by(|a, b| b.cmp(a));
    let together: u64 = small.iter().take(DELTA_LANES as usize).sum();
    growth.saturating_add(alone.max(together))
}

// Returns the disk space the planned patches need, counting the patch files not already in place.
pub(super) async fn patch_room(dir: &Path, planned: &[Planned<'_>]) -> u64 {
    let (path, listed) = (dir.to_path_buf(), patch_entries(planned));
    let fetched = move || listed.iter().filter(|entry| !whole_at(&path, entry)).map(|entry| entry.size).sum::<u64>();
    let whole: u64 = planned.iter().map(|p| p.delta.patch.size).sum();
    let patches = host::spawn_blocking(fetched).await.unwrap_or(whole);
    patches.saturating_add(apply_room(dir, planned).await)
}

// Returns the disk space applying the planned patches needs, without the patch files.
pub(super) async fn apply_room(dir: &Path, planned: &[Planned<'_>]) -> u64 {
    let outputs: Vec<Vec<(String, u64)>> =
        planned.iter().map(|plan| plan.outputs.iter().map(|output| (output.path.to_string(), output.size)).collect()).collect();
    let dir = dir.to_path_buf();
    let deltas = host::spawn_blocking(move || {
        let sized = |listed: &Vec<(String, u64)>| {
            let sizes = sizes_on_disk(&dir, listed);
            let growth = sizes.iter().map(|(size, on_disk)| size.saturating_sub(*on_disk)).sum();
            let staged: u64 = sizes.iter().map(|(size, on_disk)| (*size).min(*on_disk)).sum();
            let small = listed.iter().map(|(_, size)| size).sum::<u64>() <= SMALL_DELTA_BYTES;
            (growth, staged, small)
        };
        outputs.iter().map(sized).collect::<Vec<(u64, u64, bool)>>()
    })
    .await
    .unwrap_or_default();
    delta_bytes(&deltas)
}

// ------------ Applying ------------
// Patches are fetched as one download, then applied a few small ones at a time or a large one alone.
// Each output is proven against its entry before it replaces the old file, and a failure leaves it to the download.
enum Fail {
    Stopped(String),
    Fallback(String),
}

struct Meter {
    tick: Arc<dyn Fn(u64) + Send + Sync>,
    size: u64,
    done: AtomicU64,
}

impl Meter {
    // Creates a meter that reports progress up to the given size through the tick.
    fn new(tick: &Arc<dyn Fn(u64) + Send + Sync>, size: u64) -> Arc<Self> {
        Arc::new(Self { tick: Arc::clone(tick), size, done: AtomicU64::new(0) })
    }

    // Adds bytes to the meter, never reporting more than its size in total.
    fn add(&self, bytes: u64) {
        let before = self.done.fetch_add(bytes, Ordering::Relaxed).min(self.size);
        (self.tick)(bytes.min(self.size - before));
    }

    // Reports whatever the meter has not reported yet, so it ends full.
    fn fill(&self) {
        self.add(self.size);
    }
}

#[derive(Default)]
struct Applied {
    swapped: Vec<usize>,
    complete: bool,
}

// Returns the staging path a patched file is written to beside its final place.
fn staged_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    Ok(with_suffix(&safe_join(dir, rel)?, STAGED_SUFFIX))
}

// Checks every patched output's size and checksum, stopping on cancel and falling back on a mismatch.
fn verify_outputs(job: &PatchJob, patched: &Patched, checking: &Meter) -> Result<(), Fail> {
    for (index, output) in job.outputs.iter().enumerate() {
        let on_disk = std::fs::metadata(&output.path).map(|meta| meta.len()).ok();
        if on_disk != Some(output.size) {
            return Err(Fail::Fallback(format!("the patched {} is not the size the file list gives", output.rel)));
        }
        if patched.hashes.get(index).copied().flatten() == Some(output.hash) {
            checking.add(output.size);
            continue;
        }
        let expected = output.hash.expected();
        let hashed = checksum_file(&output.path, &expected, &mut || job.check().is_err(), &mut |read| checking.add(read));
        match hashed {
            Ok(actual) if checksum_matches(&expected, &actual) => {}
            Ok(_) => return Err(Fail::Fallback(format!("the patched {} does not match its checksum", output.rel))),
            Err(e) if e == CANCELLED_MSG => return Err(Fail::Stopped(ABORTED.to_string())),
            Err(e) => return Err(Fail::Fallback(e)),
        }
    }
    Ok(())
}

// Swaps the wanted outputs into place in order and stops swapping after the first one that fails.
fn swap_outputs(dir: &Path, job: &PatchJob, wanted: &[bool]) -> Applied {
    let mut applied = Applied { complete: true, ..Applied::default() };
    for (index, output) in job.outputs.iter().enumerate() {
        let swapped = wanted[index] && applied.complete && {
            let placed = safe_join(dir, &output.rel).and_then(|dest| finalize_replace(&output.path, &dest).map(|()| dest));
            match placed {
                Ok(dest) => {
                    let _ = std::fs::remove_file(with_suffix(&dest, PENDING_SUFFIX));
                    true
                }
                Err(e) => {
                    log::warn!("The patched {} could not be put in place, so it is downloaded instead: {e}", output.rel);
                    false
                }
            }
        };
        if swapped {
            applied.swapped.push(index);
        } else {
            applied.complete &= !wanted[index];
            let _ = std::fs::remove_file(&output.path);
        }
    }
    applied
}

// Applies one patch into staged files, proves them and swaps the wanted ones into place.
async fn apply_one<S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    plan: &Planned<'_>,
    tick: &Arc<dyn Fn(u64) + Send + Sync>,
) -> Result<Applied, Fail> {
    let control = s.control();
    peebify_transfer::wait_while_paused(control.as_ref()).await;
    if s.cancelled() {
        return Err(Fail::Stopped(ABORTED.to_string()));
    }
    let (mut bases, mut outputs) = (Vec::new(), Vec::new());
    for base in &plan.delta.bases {
        let path = safe_join(dir, &base.path).map_err(Fail::Fallback)?;
        bases.push(PatchFile { rel: base.path.clone(), path, size: base.size, hash: base.hash });
    }
    for output in &plan.outputs {
        let path = staged_path(dir, &output.path).map_err(Fail::Fallback)?;
        let _ = std::fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Fail::Fallback(format!("could not create {} ({e})", parent.display())))?;
        }
        outputs.push(PatchFile { rel: output.path.clone(), path, size: output.size, hash: output.hash });
    }
    let (writing, checking) = (Meter::new(tick, plan.bytes()), Meter::new(tick, plan.bytes()));
    let progress: Arc<dyn Fn(u64) + Send + Sync> = {
        let (writing, disk) = (Arc::clone(&writing), s.disk_writes());
        Arc::new(move |bytes| {
            disk(bytes);
            writing.add(bytes);
        })
    };
    let patch = safe_join(dir, &plan.patch_path()).map_err(Fail::Fallback)?;
    let job = PatchJob { patch, bases, outputs, control, progress };
    let discard = |job: &PatchJob| job.outputs.iter().for_each(|output| drop(std::fs::remove_file(&output.path)));

    let patched = plan.delta.apply.apply(&job).await;
    writing.fill();
    let patched = match patched {
        _ if s.cancelled() => {
            discard(&job);
            return Err(Fail::Stopped(ABORTED.to_string()));
        }
        Err(e) => {
            discard(&job);
            checking.fill();
            return Err(Fail::Fallback(e));
        }
        Ok(patched) => patched,
    };
    let (dir, wanted, job) = (dir.to_path_buf(), plan.wanted.clone(), job.clone());
    s.note_write();
    host::spawn_blocking(move || {
        let verified = verify_outputs(&job, &patched, &checking);
        checking.fill();
        if verified.is_err() {
            job.outputs.iter().for_each(|output| drop(std::fs::remove_file(&output.path)));
        }
        verified.map(|()| swap_outputs(&dir, &job, &wanted))
    })
    .await
    .map_err(|e| Fail::Fallback(format!("patch task panicked: {e}")))?
}

// Returns the keys of patches already on disk that are missing, the wrong size or fail their checksum.
async fn damaged_patches<S: Steps + ?Sized>(s: &S, dir: &Path, planned: &[Planned<'_>], hashed: &Hashed) -> Result<HashSet<String>, String> {
    let patches: Vec<Entry> =
        planned.iter().map(|plan| plan.delta.patch.entry(plan.patch_path())).filter(|patch| patch.hash != Hash::None).collect();
    if patches.is_empty() {
        return Ok(HashSet::new());
    }
    let (path, paths) = (dir.to_path_buf(), patches.iter().map(|patch| patch.path.to_string()).collect());
    let stamps = host::spawn_blocking(move || plain_stamps(&path, paths)).await.map_err(|e| format!("patch check task panicked: {e}"))?;
    let (mut damaged, mut unsure) = (HashSet::new(), Vec::new());
    for patch in patches {
        let key = manifest_key(&patch.path);
        let Some(stamp) = stamps.get(&key).copied().flatten().filter(|(len, _)| *len == patch.size) else {
            damaged.insert(key);
            continue;
        };
        match hashed.knows(&key, Some(stamp), patch.hash) {
            Some(true) => {}
            Some(false) => {
                damaged.insert(key);
            }
            None => unsure.push(patch),
        }
    }
    if !unsure.is_empty() {
        damaged.extend(keys(&s.check(dir, unsure, "Checking the patches already fetched...", false).await?.invalid));
    }
    Ok(damaged)
}

// Reuses installed files, fetches and applies the patches, and returns what is still left to download.
pub(super) async fn run<S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    manifest: &Manifest,
    reuse: Vec<Reuse>,
    planned: Vec<Planned<'_>>,
    fetch: Vec<Entry>,
    hashed: &Hashed,
) -> Result<Patching, String> {
    let mut patching = Patching { fetch, ..Patching::default() };
    let damaged = damaged_patches(s, dir, &planned, hashed).await?;
    run_reuse(s, dir, reuse, &mut patching).await?;
    let still: HashSet<String> = keys(&patching.fetch);
    let planned: Vec<Planned<'_>> = planned.into_iter().filter(|plan| plan.written().any(|o| still.contains(&manifest_key(&o.path)))).collect();
    if planned.is_empty() {
        return Ok(patching);
    }

    let patches: Vec<Entry> = planned.iter().map(|plan| plan.delta.patch.entry(plan.patch_path())).collect();
    let staged = |patch: &Entry| safe_join(dir, &patch.path).ok().and_then(|path| std::fs::metadata(path).ok()).is_some_and(|meta| meta.len() == patch.size);
    let missing: Vec<Entry> = patches.iter().filter(|patch| !staged(patch) || damaged.contains(&manifest_key(&patch.path))).cloned().collect();
    let covered = patched_outputs(&planned);
    let rest: u64 = patching.fetch.iter().filter(|entry| !covered.contains(&manifest_key(&entry.path))).map(Entry::fetch_size).sum();
    let (fetching, writing): (u64, u64) = (missing.iter().map(|patch| patch.size).sum(), planned.iter().map(Planned::bytes).sum());
    let share = |done: u64| done as f64 / (fetching + writing + rest).max(1) as f64 * 100.0;
    if !missing.is_empty() {
        s.stage_round(share(fetching));
        log::info!(
            "Fetching {} patch(es), {:.2} GB, for files that would take {:.2} GB to download.",
            missing.len(),
            gib(fetching as f64),
            gib(writing as f64)
        );
        s.begin_round(&missing, None);
        if let Err(e) = s.fetch(missing, dir).await {
            if s.cancelled() {
                return Err(e);
            }
            log::warn!("Not every patch could be fetched ({e}); the files they cover are downloaded in full.");
        }
    }
    let ready: Vec<&Planned<'_>> = planned.iter().zip(&patches).filter(|(_, patch)| staged(patch)).map(|(plan, _)| plan).collect();
    if ready.is_empty() {
        s.stage_round(100.0);
        return Ok(patching);
    }
    s.stage_round(share(fetching + writing));

    let tick = s.patching(ready.iter().map(|plan| plan.bytes() * 2).sum(), ready.iter().map(|plan| plan.outputs.len()).sum());
    let lanes = tokio::sync::Semaphore::new(DELTA_LANES as usize);
    let results = futures::future::join_all(ready.iter().map(|plan| {
        let (lanes, tick) = (&lanes, &tick);
        async move {
            let width = if plan.bytes() <= SMALL_DELTA_BYTES { 1 } else { DELTA_LANES };
            let _lane = lanes.acquire_many(width).await;
            apply_one(s, dir, plan, tick).await
        }
    }))
    .await;

    let kept = keys(manifest.files().chain(&manifest.listed));
    let (mut done, mut fell_back) = (HashSet::new(), 0usize);
    let mut spent: Vec<RecordEntry> = Vec::new();
    let mut stopped = None;
    for (plan, result) in ready.iter().zip(results) {
        match result {
            Ok(applied) => {
                for index in &applied.swapped {
                    let output = &plan.outputs[*index];
                    done.insert(manifest_key(&output.path));
                    patching.written.extend(safe_join(dir, &output.path).ok());
                }
                if applied.complete {
                    let bases = plan.delta.bases.iter().zip(&plan.stamps);
                    spent.extend(bases.map(|(b, mtime)| RecordEntry { path: b.path.to_string(), size: b.size, hash: b.hash.expected(), mtime: *mtime }));
                } else {
                    fell_back += 1;
                }
            }
            Err(Fail::Stopped(e)) => stopped = Some(e),
            Err(Fail::Fallback(e)) => {
                fell_back += 1;
                log::warn!("The patch for {} was not used, so the file is downloaded in full: {e}", plan.outputs[0].path);
            }
        }
    }
    if let Some(e) = stopped {
        return Err(e);
    }
    for patch in &patches {
        if let Ok(path) = safe_join(dir, &patch.path) {
            let _ = std::fs::remove_file(&path);
            discard_part(&path);
        }
    }
    log::info!(
        "Patched {} file(s); {} patch(es) of {} fell back to a full download.",
        done.len(),
        fell_back + planned.len() - ready.len(),
        planned.len()
    );
    patching.fetch.retain(|entry| !done.contains(&manifest_key(&entry.path)));

    let mut once = HashSet::new();
    spent.retain(|base| !kept.contains(&manifest_key(&base.path)) && base.mtime.is_some() && once.insert(manifest_key(&base.path)));
    if !spent.is_empty() {
        let (dir, playing) = (dir.to_path_buf(), crate::backend::system::http::shared_transfer().is_playing());
        let removed = host::spawn_blocking(move || {
            let (mut freed, mut unremoved) = ((0u64, 0u64), Vec::new());
            for base in &spent {
                match remove_base(&dir, base, &kept, playing) {
                    Ok(bytes) => freed = (freed.0 + bytes, freed.1 + 1),
                    Err(retry) => unremoved.extend(retry),
                }
            }
            (freed, unremoved)
        })
        .await
        .map_err(|e| format!("patch clean-up task panicked: {e}"))?;
        ((patching.freed_bytes, patching.freed_files), patching.unremoved) = removed;
    }
    s.stage_round(100.0);
    Ok(patching)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    // ------------ Install Tests ------------
    // The room an update needs, the executable held back for the end, the first write of an in-place update, and
    // planning, fetching and checking a download against a scripted job.

    #[test]
    fn file_paths_are_percent_encoded_per_segment_once() {
        let base = "https://cdn.example/game/";
        assert_eq!(
            file_url(base, "PGR_Data/Plugins/KRSDKRes/kr_goback@2x.png"),
            "https://cdn.example/game/PGR_Data/Plugins/KRSDKRes/kr_goback%402x.png"
        );
        assert_eq!(
            file_url(base, "res_font/Source Han Sans CN Regular.otf"),
            "https://cdn.example/game/res_font/Source%20Han%20Sans%20CN%20Regular.otf"
        );
        assert_eq!(file_url(base, "a/100%.txt"), "https://cdn.example/game/a/100%25.txt");
        assert_eq!(file_url(base, "a/%40.txt"), "https://cdn.example/game/a/%2540.txt", "a name is never read as encoded");
        assert_eq!(file_url(base, "数据/ü.bin"), "https://cdn.example/game/%E6%95%B0%E6%8D%AE/%C3%BC.bin");
        assert_eq!(file_url(base, "/Client/Bin-1.0_x~y.pak"), "https://cdn.example/game/Client/Bin-1.0_x~y.pak");
        assert_eq!(encode_path("a?b/c#d"), "a%3Fb/c%23d");
        assert_eq!(url_component("1.2 3"), "1.2%203");
    }

    #[test]
    fn archive_members_need_growth_and_room_beside_the_old_copy_of_one_file_per_worker() {
        let dir = crate::backend::system::fs_util::TempDir::new("member-room");
        let files: Vec<Entry> = (0..10u64)
            .map(|i| {
                std::fs::write(dir.0.join(format!("m{i}.bin")), vec![0u8; i as usize + 1]).unwrap();
                Entry::new(format!("m{i}.bin"), 100, Hash::Crc32(0), "").member_of(&[].into())
            })
            .collect();
        assert_eq!(write_bytes(&dir.0, &files, 0), 945 + 52);
        assert_eq!(write_bytes(&dir.0, &files, 1 << 30), 945 + 52 + 3, "the rest wait for the next checkpoint");
    }

    #[test]
    fn the_game_executable_is_held_back_for_the_last_round() {
        let entry = |path: &str| Entry::new(path, 1, Hash::Crc32(0), "");
        let fetch = vec![entry("Data/a.pak"), entry("ZenlessZoneZero.EXE"), entry("Data/ZenlessZoneZero.exe")];
        let (early, last) = launched_last(&fetch, "ZenlessZoneZero.exe");
        let paths = |list: &[Entry]| list.iter().map(|f| f.path.to_string()).collect::<Vec<_>>();
        assert_eq!(paths(&early), ["Data/a.pak", "Data/ZenlessZoneZero.exe"]);
        assert_eq!(paths(&last), ["ZenlessZoneZero.EXE"]);
        let (early, last) = launched_last(&fetch, "");
        assert_eq!((early.len(), last.len()), (3, 0));
    }

    #[test]
    fn only_the_first_write_of_an_in_place_update_is_recorded() {
        let writes = InstallWrites::default();
        let records = std::sync::atomic::AtomicUsize::new(0);
        let write = || {
            writes.before_write(|| {
                records.fetch_add(1, Ordering::SeqCst);
            })
        };
        writes.begin(false);
        write();
        assert_eq!(records.load(Ordering::SeqCst), 0);
        writes.begin(true);
        write();
        write();
        assert_eq!(records.load(Ordering::SeqCst), 1);
        writes.end();
        write();
        assert_eq!(records.load(Ordering::SeqCst), 1);
        writes.begin(true);
        write();
        assert_eq!(records.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn writers_wait_until_the_first_write_is_recorded() {
        let writes = Arc::new(InstallWrites::default());
        writes.begin(true);
        let saved = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let first = {
            let (writes, saved) = (Arc::clone(&writes), Arc::clone(&saved));
            std::thread::spawn(move || {
                writes.before_write(|| {
                    entered_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                    saved.store(true, Ordering::SeqCst);
                });
            })
        };
        entered_rx.recv().unwrap();
        writes.before_write(|| panic!("the record is saved once"));
        assert!(saved.load(Ordering::SeqCst));
        first.join().unwrap();
    }

    #[derive(Default)]
    struct Scripted {
        invalid: Mutex<std::collections::VecDeque<Vec<&'static str>>>,
        cancel_after_fetches: Option<usize>,
        checked: Mutex<Vec<(Vec<String>, String, bool)>>,
        check_rounds: Mutex<Vec<f64>>,
        rounds: Mutex<Vec<(Vec<String>, Option<String>)>>,
        fetched: Mutex<Vec<Vec<String>>>,
        finalized: std::sync::atomic::AtomicUsize,
    }

    impl Scripted {
        fn new(invalid: &[&[&'static str]]) -> Self {
            Self { invalid: Mutex::new(invalid.iter().map(|round| round.to_vec()).collect()), ..Self::default() }
        }
    }

    struct Running;

    impl Control for Running {
        fn is_cancelled(&self) -> bool {
            false
        }
    }

    impl Steps for Scripted {
        fn cancelled(&self) -> bool {
            self.cancel_after_fetches.is_some_and(|after| self.fetched.lock().len() >= after)
        }

        fn control(&self) -> Arc<dyn Control> {
            Arc::new(Running)
        }

        fn note_write(&self) {}

        fn stage_round(&self, _upto: f64) {}

        fn check_round(&self, upto: f64) {
            self.check_rounds.lock().push(upto);
        }

        fn patching(&self, _bytes: u64, _files: usize) -> Arc<dyn Fn(u64) + Send + Sync> {
            Arc::new(|_| {})
        }

        fn disk_writes(&self) -> Arc<dyn Fn(u64) + Send + Sync> {
            Arc::new(|_| {})
        }

        fn begin_round(&self, files: &[Entry], status: Option<&str>) {
            self.rounds.lock().push((paths(files), status.map(str::to_string)));
        }

        fn finalizing(&self) {
            self.finalized.fetch_add(1, Ordering::SeqCst);
        }

        fn check<'a>(
            &'a self,
            _dir: &'a Path,
            files: Vec<Entry>,
            status: &'a str,
            after_fetch: bool,
        ) -> BoxFuture<'a, Result<Checked, String>> {
            self.checked.lock().push((paths(&files), status.to_string(), after_fetch));
            let bad = self.invalid.lock().pop_front().unwrap_or_default();
            let mut hashed = Hashed::default();
            files.iter().for_each(|f| {
                hashed.note(crate::backend::system::fs_util::manifest_key(&f.path), (f.size, 1), f.hash.expected())
            });
            Box::pin(async move {
                Ok(Checked { invalid: files.into_iter().filter(|f| bad.contains(&&*f.path)).collect(), hashed })
            })
        }

        fn fetch<'a>(&'a self, files: Vec<Entry>, _dir: &'a Path) -> BoxFuture<'a, Result<Sealed, String>> {
            self.fetched.lock().push(paths(&files));
            Box::pin(async { Ok(Sealed::nothing_written()) })
        }
    }

    fn paths(files: &[Entry]) -> Vec<String> {
        files.iter().map(|f| f.path.to_string()).collect()
    }

    fn on_disk(dir: &crate::backend::system::fs_util::TempDir, path: &str, size: u64, written: usize) -> Entry {
        dir.write(path, &vec![0u8; written]);
        Entry::new(path, size, Hash::Crc32(0), "")
    }

    fn streamed(list: &[&str]) -> Mutex<HashSet<String>> {
        Mutex::new(list.iter().map(|p| p.to_string()).collect())
    }

    #[tokio::test]
    async fn planning_skips_trusted_files_fetches_stale_ones_unhashed_and_checks_the_rest() {
        let files: Vec<Entry> =
            ["a.pak", "b.pak", "c.pak", "d.pak"].iter().map(|p| Entry::new(*p, 4, Hash::Crc32(0), "")).collect();
        let triage = Triage { trusted: ["a.pak".to_string()].into(), stale: ["b.pak".to_string()].into() };
        let steps = Scripted::new(&[&["c.pak"]]);
        let (fetch, _) = plan(&steps, "game", triage, &files, Vec::new(), "2.1", Path::new("unused")).await.unwrap();
        assert_eq!(paths(&fetch), ["c.pak", "b.pak"]);
        assert_eq!(
            *steps.checked.lock(),
            [(vec!["c.pak".to_string(), "d.pak".to_string()], "Checking files for Patch 2.1...".to_string(), false)]
        );
        assert_eq!(*steps.check_rounds.lock(), [100.0], "the file list is the whole Check");
        assert_eq!(*steps.rounds.lock(), [(paths(&fetch), None)]);
        assert!(steps.fetched.lock().is_empty());
    }

    #[tokio::test]
    async fn the_old_files_a_patch_needs_are_the_rest_of_the_same_check_and_never_downloaded() {
        let files: Vec<Entry> = ["a.pak", "b.pak"].iter().map(|p| Entry::new(*p, 4, Hash::Crc32(0), "")).collect();
        let extras = vec![Entry::new("old/base.pak", 12, Hash::Crc32(7), "")];
        let steps = Scripted::new(&[&["a.pak"], &["old/base.pak"]]);
        let (fetch, hashed) =
            plan(&steps, "game", Triage::default(), &files, extras, "2.1", Path::new("unused")).await.unwrap();
        assert_eq!(paths(&fetch), ["a.pak"], "a flagged old file is not a download");
        let checked: Vec<(Vec<String>, String)> =
            steps.checked.lock().iter().map(|(files, status, _)| (files.clone(), status.clone())).collect();
        let status = |text: &str| text.to_string();
        assert_eq!(
            checked,
            [
                (vec!["a.pak".to_string(), "b.pak".to_string()], status("Checking files for Patch 2.1...")),
                (vec!["old/base.pak".to_string()], status("Checking the files to patch...")),
            ]
        );
        assert_eq!(*steps.check_rounds.lock(), [40.0, 100.0], "each part of the Check takes the share its bytes are");
        let key = crate::backend::system::fs_util::manifest_key("old/base.pak");
        assert_eq!(
            hashed.knows(&key, Some((12, 1)), Hash::Crc32(7)),
            Some(true),
            "what the second part hashed is handed on"
        );
        assert_eq!(hashed.knows(&key, Some((12, 2)), Hash::Crc32(7)), None, "but only while the file is unchanged");
    }

    #[tokio::test]
    async fn files_hashed_while_streaming_are_not_read_again() {
        let dir = crate::backend::system::fs_util::TempDir::new("verify-streamed");
        let files = vec![
            on_disk(&dir, "a.pak", 4, 4),
            on_disk(&dir, "b.pak", 4, 4),
            on_disk(&dir, "c.pak", 4, 4).member_of(&[].into()),
        ];
        let zipped =
            Entry { source: Source::Zip { url: "".into(), size: 4, hash: Hash::None }, ..on_disk(&dir, "d.pak", 4, 4) };
        let with_zip = [files.clone(), vec![zipped]].concat();
        let steps = Scripted::new(&[&[]]);
        let sealed = verify_fetched(
            &steps,
            &streamed(&["a.pak", "c.pak", "d.pak"]),
            &with_zip,
            with_zip.clone(),
            Sealed::nothing_written(),
            dir.path(),
        )
        .await;
        assert_eq!(sealed.map(|_| ()), Ok(()));
        assert_eq!(
            *steps.checked.lock(),
            [(vec!["b.pak".to_string(), "d.pak".to_string()], "Verifying integrity...".to_string(), true)],
            "a file from another source is hashed again even when listed as verified"
        );
        assert_eq!(steps.finalized.load(Ordering::SeqCst), 0);

        let steps = Scripted::default();
        let sealed = verify_fetched(
            &steps,
            &streamed(&["a.pak", "b.pak", "c.pak"]),
            &files,
            files.clone(),
            Sealed::nothing_written(),
            dir.path(),
        )
        .await;
        assert_eq!(sealed.map(|_| ()), Ok(()));
        assert!(steps.checked.lock().is_empty());
        assert_eq!(steps.finalized.load(Ordering::SeqCst), 1);
        assert!(steps.fetched.lock().is_empty());
    }

    #[tokio::test]
    async fn only_the_first_check_after_a_fetch_looks_for_short_files() {
        let dir = crate::backend::system::fs_util::TempDir::new("verify-short");
        let files = vec![on_disk(&dir, "a.pak", 4, 4), on_disk(&dir, "b.pak", 8, 2)];
        let verified = streamed(&["a.pak", "b.pak"]);
        let steps = Scripted::new(&[&[]]);
        let sealed =
            verify_fetched(&steps, &verified, &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
        assert_eq!(sealed.map(|_| ()), Ok(()));
        assert_eq!(steps.finalized.load(Ordering::SeqCst), 1);
        assert_eq!(
            *steps.rounds.lock(),
            [(vec!["b.pak".to_string()], Some("Re-fetching 1 incomplete package...".to_string()))]
        );
        assert_eq!(*steps.fetched.lock(), [vec!["b.pak".to_string()]]);
        assert_eq!(*steps.checked.lock(), [(vec!["b.pak".to_string()], "Verifying integrity...".to_string(), true)]);
        assert_eq!(*verified.lock(), HashSet::from(["a.pak".to_string()]));
    }

    #[tokio::test]
    async fn a_file_still_corrupt_after_every_refetch_round_fails_the_install() {
        let dir = crate::backend::system::fs_util::TempDir::new("verify-corrupt");
        let files = vec![on_disk(&dir, "x.pak", 4, 4)];
        let rounds = vec![&["x.pak"][..]; MAX_PACKAGE_REFETCH_ROUNDS as usize + 1];
        let steps = Scripted::new(&rounds);
        let sealed =
            verify_fetched(&steps, &streamed(&[]), &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
        assert_eq!(
            sealed.map(|_| ()),
            Err(format!(
                "Validation failed: 1 file(s) are still corrupt after {MAX_PACKAGE_REFETCH_ROUNDS} re-fetch attempts."
            ))
        );
        assert_eq!(steps.fetched.lock().len(), MAX_PACKAGE_REFETCH_ROUNDS as usize);
        assert_eq!(steps.checked.lock().len(), MAX_PACKAGE_REFETCH_ROUNDS as usize + 1);
        let round = (vec!["x.pak".to_string()], Some("Re-fetching 1 incomplete package...".to_string()));
        assert_eq!(*steps.rounds.lock(), vec![round; MAX_PACKAGE_REFETCH_ROUNDS as usize]);
    }

    #[tokio::test]
    async fn a_cancel_between_rounds_stops_before_the_next_check() {
        let dir = crate::backend::system::fs_util::TempDir::new("verify-cancel");
        let files = vec![on_disk(&dir, "x.pak", 4, 4)];
        let steps = Scripted { cancel_after_fetches: Some(1), ..Scripted::new(&[&["x.pak"], &["x.pak"]]) };
        let sealed =
            verify_fetched(&steps, &streamed(&[]), &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
        assert_eq!(sealed.map(|_| ()), Err("Download aborted by user.".to_string()));
        assert_eq!(steps.fetched.lock().len(), 1);
        assert_eq!(steps.checked.lock().len(), 1);
    }

    // ------------ One Check, Then the Download ------------
    // A patched update on the real job: the card's Check fills once and hands over to the Download stage.
    // The patching reads as Patch with what it writes on the disk graph, and the overall percent never steps back.
    struct Joined;

    impl super::super::manifest::Patcher for Joined {
        fn apply<'a>(
            &'a self,
            job: &'a super::super::manifest::PatchJob,
        ) -> BoxFuture<'a, Result<super::super::manifest::Patched, String>> {
            Box::pin(async move {
                let mut bytes = std::fs::read(&job.bases[0].path).map_err(|e| e.to_string())?;
                bytes.extend(std::fs::read(&job.patch).map_err(|e| e.to_string())?);
                std::thread::sleep(Duration::from_millis(250));
                std::fs::write(&job.outputs[0].path, &bytes).map_err(|e| e.to_string())?;
                job.wrote(bytes.len() as u64);
                Ok(super::super::manifest::Patched::unchecked())
            })
        }
    }

    #[tokio::test]
    async fn a_patched_update_checks_once_patches_on_the_download_stage_and_never_steps_back() {
        use super::super::manifest::{Base, Delta, Patch};
        use crate::views::actions::{overall_percent, stage_index_for, stage_label, stages_for};
        use crate::views::ipc::QueueJob;
        let md5 = |bytes: &[u8]| Hash::parse(&crate::backend::system::fs_util::md5_hex(bytes));
        let dir = crate::backend::system::fs_util::TempDir::new("update-events");
        let (old, diff, rest) = (b"the old pak".as_slice(), b"+diff".as_slice(), b"a whole new file".as_slice());
        dir.write("Old/a.pak", old);
        dir.write("Game/a.pak.peebify-patch", diff);
        let new = [old, diff].concat();
        let delta = Delta::single(
            Patch::whole("https://cdn.example/a.diff", diff.len() as u64, md5(diff)),
            Base::new("Old/a.pak", old.len() as u64, md5(old)),
            "Game/a.pak",
            Arc::new(Joined),
        );
        let entries = vec![
            Entry::new("Game/a.pak", new.len() as u64, md5(&new), "https://cdn.example/a.pak"),
            Entry::new("Game/c.bin", rest.len() as u64, md5(rest), "https://cdn.example/c.bin"),
        ];
        let manifest = Manifest { version: "2.0".to_string(), entries, deltas: vec![delta], ..Manifest::default() };

        let app = App::new();
        let seen = Arc::new(Mutex::new(Vec::<QueueJob>::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| {
            if let Some(job) =
                event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hi3"))
            {
                log.lock().push(serde_json::from_value(job.clone()).unwrap());
            }
        });
        let mgr = GameDownloadManager::new(app.clone(), crate::backend::library::game_profiles::profile("hi3"));
        let (dir, record) = (dir.path(), validator::Record::default());
        mgr.core.stage_round(None);
        mgr.send_progress(Phase::Scanning, super::super::engine::status::FETCHING_CONFIG, json!({}));
        let extras = super::up_front(dir, &manifest, &record, &Triage::default()).await;
        let files: Vec<Entry> = manifest.files().cloned().collect();
        let (fetch, hashed) =
            plan(&mgr, "hi3", Triage::default(), &files, extras, &manifest.version, dir).await.unwrap();
        let patches = super::delta_plan(&mgr, dir, &manifest, &record, &fetch, &HashSet::new(), &hashed).await.unwrap();
        let patched = super::run(&mgr, dir, &manifest, Vec::new(), patches, fetch, &hashed).await.unwrap();
        assert_eq!(paths(&patched.fetch), ["Game/c.bin"]);
        Steps::begin_round(&mgr, &patched.fetch, None);
        mgr.tracker.set_phase("downloading");
        mgr.report_transfer();
        mgr.publish(Phase::Cancelled, json!({ "status": super::super::engine::status::CANCELLED }));

        let jobs: Vec<QueueJob> = seen.lock().iter().filter(|job| job.phase != "cancelled").cloned().collect();
        let stages = stages_for("update");
        let at: Vec<(isize, f64)> =
            jobs.iter().map(|job| (stage_index_for(job, stages), overall_percent(job, "update"))).collect();
        assert!(at.windows(2).all(|pair| pair[0].1 <= pair[1].1), "the percent stepped back: {at:?}");
        assert!(at.windows(2).all(|pair| pair[0].0 <= pair[1].0), "a stage was entered twice: {at:?}");
        assert_eq!((at.first().map(|a| a.0), at.last().map(|a| a.0)), (Some(0), Some(1)), "{at:?}");
        let checking: Vec<f64> = jobs.iter().filter(|job| job.phase == "scanning").map(|job| job.percent).collect();
        assert!(checking.windows(2).all(|pair| pair[0] <= pair[1]) && checking.last() == Some(&100.0), "{checking:?}");
        let patching: Vec<&QueueJob> = jobs.iter().filter(|job| job.phase == "patching").collect();
        assert!(patching.iter().all(|job| stage_label(job, &stages[1]) == "Patch" && job.network_speed == 0.0));
        assert!(patching.iter().any(|job| job.disk_speed > 0.0), "the patcher's writes show on the disk graph");
        assert_eq!(std::fs::read(dir.join("Game/a.pak")).unwrap(), new);
    }

    #[test]
    fn the_hashing_after_a_download_fills_the_start_of_finalize_and_a_pause_leaves_the_bar() {
        let app = App::new();
        let seen = Arc::new(Mutex::new(Vec::<(String, f64)>::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| {
            if let Some(job) =
                event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "endfield"))
            {
                log.lock().push((job["phase"].as_str().unwrap().to_string(), job["percent"].as_f64().unwrap()));
            }
        });
        let mgr = GameDownloadManager::new(app.clone(), crate::backend::library::game_profiles::profile("endfield"));
        let tracker = &mgr.tracker;
        let last = || seen.lock().last().cloned().unwrap();
        let file = [Entry::new("a.pak", 1000, Hash::Crc32(0), "")];
        Steps::begin_round(&mgr, &file, None);
        tracker.set_phase("downloading");
        tracker.queue_read_back(1000);
        tracker.add_bytes("a.pak", 1000);
        tracker.read_back(500);
        mgr.report_transfer();
        assert_eq!(last(), ("verifying".to_string(), READ_BACK_SHARE / 2.0));

        mgr.verify_round(false);
        tracker.begin("validating", 100.0, 1, None);
        let verify =
            || mgr.send_progress(Update::new(Phase::Verifying).kind("verify"), "Verifying integrity...", json!({}));
        verify();
        assert_eq!(last().1, READ_BACK_SHARE / 2.0, "the check after the read-back starts where it stood");
        tracker.update_validation_progress(50.0);
        verify();
        assert_eq!(last().1, READ_BACK_SHARE * 0.75);
        mgr.gate.pause();
        mgr.send_progress(Phase::Downloading, super::super::engine::status::PAUSED, json!({}));
        assert_eq!(last(), ("verifying".to_string(), READ_BACK_SHARE * 0.75), "a pause leaves the bar where it stood");
        mgr.gate.resume();
        tracker.update_validation_progress(50.0);
        verify();
        assert_eq!(last().1, READ_BACK_SHARE);
        mgr.report_finalizing(READ_BACK_SHARE);
        assert_eq!(last(), ("finalizing".to_string(), READ_BACK_SHARE));
        mgr.publish(Phase::Cancelled, json!({ "status": super::super::engine::status::CANCELLED }));
    }

    #[test]
    fn a_refused_link_is_swapped_for_the_fresh_one_of_the_same_file() {
        assert!(link_refused("Failed to fetch a.zip.001: HTTP 403 for URL https://cdn.example/a.zip.001?auth_key=1"));
        assert!(!link_refused("HTTP 404 for URL https://cdn.example/a.zip.001"));
        let old =
            |name: &str| Entry::new(name, 5, Hash::Md5([1; 16]), format!("https://cdn.example/{name}?auth_key=old"));
        let files = vec![old("a.zip.001"), old("a.zip.002")];
        let fresh = Manifest {
            entries: vec![
                Entry::new("a.zip.001", 5, Hash::Md5([1; 16]), "https://cdn.example/a.zip.001?auth_key=new"),
                Entry::new("a.zip.002", 6, Hash::Md5([1; 16]), "https://cdn.example/a.zip.002?auth_key=new"),
            ],
            ..Manifest::default()
        };
        let relinked = relinked(files, &fresh);
        assert_eq!(relinked[0].url(), "https://cdn.example/a.zip.001?auth_key=new");
        assert_eq!(
            relinked[1].url(),
            "https://cdn.example/a.zip.002?auth_key=old",
            "a file that changed keeps its link"
        );
    }
}

#[cfg(test)]
mod delta_tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::{Duration, Instant};

    use futures::future::BoxFuture;
    use parking_lot::Mutex;
    use peebify_transfer::Sealed;

    use crate::backend::downloads::engine::StageSpan;
    use crate::backend::downloads::manifest::{Base, Patch, Patcher, Source};
    use crate::backend::downloads::validator::{Checked, FileCheck, FileValidator};
    use crate::backend::system::fs_util::{md5_hex, TempDir};

    use super::*;

    // ------------ Patch Update Tests ------------
    // Reuse by hash and deltas against a scripted job and toy patchers: what is patched, what is fetched, every way a
    // patch can fail without ever being taken for a success, and the one download stage its rounds report.

    #[derive(Default)]
    struct Gate {
        cancelled: AtomicBool,
        paused: AtomicBool,
    }

    impl Control for Gate {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }

        fn is_paused(&self) -> bool {
            self.paused.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct Reports {
        stage: Mutex<StageSpan>,
        round: Mutex<(f64, f64)>,
        seen: Mutex<Vec<(&'static str, f64)>>,
    }

    impl Reports {
        fn start(&self, total: f64) {
            *self.round.lock() = (0.0, total);
        }

        fn note(&self, phase: &'static str) {
            let (done, total) = *self.round.lock();
            let round = if total > 0.0 { (done / total * 100.0).min(100.0) } else { 0.0 };
            let shown = self.stage.lock().percent(round).unwrap_or(round);
            self.seen.lock().push((phase, shown));
        }

        fn add(&self, phase: &'static str, bytes: u64) {
            self.round.lock().0 += bytes as f64;
            self.note(phase);
        }

        fn percents(&self) -> Vec<f64> {
            self.seen.lock().iter().map(|(_, percent)| *percent).collect()
        }
    }

    #[derive(Default)]
    struct Fake {
        reports: Arc<Reports>,
        gate: Arc<Gate>,
        served: Mutex<HashMap<String, Vec<u8>>>,
        fetched: Mutex<Vec<Vec<String>>>,
        checked: Mutex<Vec<Vec<String>>>,
        writes: AtomicUsize,
        patch_total: AtomicU64,
        patch_done: Arc<AtomicU64>,
        disk: Arc<AtomicU64>,
    }

    impl Fake {
        fn serving(objects: &[(&str, &[u8])]) -> Self {
            let fake = Self::default();
            *fake.served.lock() = objects.iter().map(|(url, bytes)| (url.to_string(), bytes.to_vec())).collect();
            fake
        }
    }

    fn paths(files: &[Entry]) -> Vec<String> {
        files.iter().map(|file| file.path.to_string()).collect()
    }

    fn valid(dir: &Path, file: &Entry) -> bool {
        safe_join(dir, &file.path).is_ok_and(|path| {
            FileValidator::check(&path, file.size, &file.hash.expected(), None, |_| {}) == Ok(FileCheck::Valid)
        })
    }

    impl Steps for Fake {
        fn cancelled(&self) -> bool {
            self.gate.is_cancelled()
        }

        fn control(&self) -> Arc<dyn Control> {
            Arc::clone(&self.gate) as Arc<dyn Control>
        }

        fn note_write(&self) {
            self.writes.fetch_add(1, Ordering::SeqCst);
        }

        fn begin_round(&self, files: &[Entry], _status: Option<&str>) {
            self.reports.start(files.iter().map(Entry::fetch_size).sum::<u64>() as f64);
            self.reports.note("downloading");
        }

        fn stage_round(&self, upto: f64) {
            self.reports.start(0.0);
            self.reports.stage.lock().round(upto);
        }

        fn check_round(&self, _upto: f64) {}

        fn disk_writes(&self) -> Arc<dyn Fn(u64) + Send + Sync> {
            let disk = Arc::clone(&self.disk);
            Arc::new(move |bytes| {
                disk.fetch_add(bytes, Ordering::SeqCst);
            })
        }

        fn patching(&self, bytes: u64, _files: usize) -> Arc<dyn Fn(u64) + Send + Sync> {
            self.patch_total.store(bytes, Ordering::SeqCst);
            self.reports.start(bytes as f64);
            self.reports.note("patching");
            let (done, reports) = (Arc::clone(&self.patch_done), Arc::clone(&self.reports));
            Arc::new(move |bytes| {
                done.fetch_add(bytes, Ordering::SeqCst);
                reports.add("patching", bytes);
            })
        }

        fn finalizing(&self) {}

        fn check<'a>(
            &'a self,
            dir: &'a Path,
            files: Vec<Entry>,
            _status: &'a str,
            _after_fetch: bool,
        ) -> BoxFuture<'a, Result<Checked, String>> {
            self.checked.lock().push(paths(&files));
            let mut checked = Checked { invalid: Vec::new(), hashed: Hashed::default() };
            for file in files {
                let (path, stamp) = (safe_join(dir, &file.path).unwrap(), on_disk_stamp(dir, &file.path));
                let (check, actual) =
                    FileValidator::hashed(&path, file.size, &file.hash.expected(), None, |_| {}).unwrap();
                if let Some((stamp, actual)) = stamp.zip(actual) {
                    checked.hashed.note(manifest_key(&file.path), stamp, actual);
                }
                if check != FileCheck::Valid {
                    checked.invalid.push(file);
                }
            }
            Box::pin(async move { Ok(checked) })
        }

        fn fetch<'a>(&'a self, files: Vec<Entry>, dir: &'a Path) -> BoxFuture<'a, Result<Sealed, String>> {
            self.fetched.lock().push(paths(&files));
            let mut missing = None;
            for file in &files {
                let object = self.served.lock().get(file.url()).cloned();
                let bytes = match (&file.source, object) {
                    (Source::Range { offset, .. }, Some(object)) => {
                        object[*offset as usize..(*offset + file.size) as usize].to_vec()
                    }
                    (_, Some(object)) => object,
                    (_, None) => {
                        missing = Some(format!("HTTP 404 for {}", file.url()));
                        continue;
                    }
                };
                let path = safe_join(dir, &file.path).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, bytes).unwrap();
                self.reports.add("downloading", file.fetch_size());
            }
            Box::pin(async move { missing.map_or(Ok(Sealed::nothing_written()), Err) })
        }
    }

    type Apply = Box<dyn Fn(&PatchJob) -> Result<Patched, String> + Send + Sync>;

    struct Script(Apply);

    impl Patcher for Script {
        fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>> {
            Box::pin(async move { (self.0)(job) })
        }
    }

    fn script(apply: impl Fn(&PatchJob) -> Result<Patched, String> + Send + Sync + 'static) -> Arc<dyn Patcher> {
        Arc::new(Script(Box::new(apply)))
    }

    fn joined(bases: &[&[u8]], patch: &[u8], output: usize, outputs: usize) -> Vec<u8> {
        let mut bytes = bases.concat();
        bytes.extend_from_slice(patch);
        if outputs > 1 {
            bytes.push(b'0' + output as u8);
        }
        bytes
    }

    fn join_files(job: &PatchJob) -> Result<Patched, String> {
        use peebify_transfer::control::{FileEvent, FileHooks};
        job.check()?;
        let bases: Vec<Vec<u8>> = job.bases.iter().map(|base| std::fs::read(&base.path).unwrap()).collect();
        let bases: Vec<&[u8]> = bases.iter().map(Vec::as_slice).collect();
        let patch = std::fs::read(&job.patch).unwrap();
        for (index, output) in job.outputs.iter().enumerate() {
            let bytes = joined(&bases, &patch, index, job.outputs.len());
            std::fs::write(&output.path, &bytes).unwrap();
            job.event(FileEvent::Written { delta: bytes.len() as u64 });
            job.wait_if_paused();
        }
        Ok(Patched::unchecked())
    }

    fn md5(bytes: &[u8]) -> Hash {
        Hash::parse(&md5_hex(bytes))
    }

    fn entry(path: &str, bytes: &[u8]) -> Entry {
        Entry::new(path, bytes.len() as u64, md5(bytes), format!("https://cdn.example/full/{path}"))
    }

    fn base(path: &str, bytes: &[u8]) -> Base {
        Base::new(path, bytes.len() as u64, md5(bytes))
    }

    fn whole(url: &str, bytes: &[u8]) -> Patch {
        Patch::whole(url, bytes.len() as u64, md5(bytes))
    }

    fn game(entries: Vec<Entry>, deltas: Vec<Delta>) -> Manifest {
        Manifest { version: "2.0".to_string(), entries, deltas, ..Manifest::default() }
    }

    fn needed(dir: &TempDir, manifest: &Manifest) -> Vec<Entry> {
        manifest.entries.iter().filter(|file| !valid(dir.path(), file)).cloned().collect()
    }

    async fn update(fake: &Fake, dir: &TempDir, manifest: &Manifest, record: &Record) -> Result<Patching, String> {
        let fetch = needed(dir, manifest);
        let reuse = plan_reuse(dir.path(), manifest, record, &fetch).await;
        let planned =
            delta_plan(fake, dir.path(), manifest, record, &fetch, &reuse_targets(&reuse, false), &Hashed::default())
                .await?;
        run(fake, dir.path(), manifest, reuse, planned, fetch, &Hashed::default()).await
    }

    fn leftovers(dir: &TempDir) -> Vec<String> {
        crate::backend::system::fs_util::list_files(dir.path())
            .into_iter()
            .map(|(path, _)| path.to_string_lossy().into_owned())
            .filter(|path| path.ends_with(STAGED_SUFFIX) || path.contains(PATCH_SUFFIX))
            .collect()
    }

    const OLD: &[u8] = b"the old pak";
    const DIFF: &[u8] = b"+diff";
    const DIFF_URL: &str = "https://cdn.example/patch/a.diff";

    fn one_file(dir: &TempDir, apply: Arc<dyn Patcher>) -> (Manifest, Vec<u8>) {
        dir.write("Game/a.pak", OLD);
        let new = joined(&[OLD], DIFF, 0, 1);
        let delta = Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/a.pak", apply);
        (game(vec![entry("Game/a.pak", &new), entry("Game/same.bin", b"same")], vec![delta]), new)
    }

    #[tokio::test]
    async fn a_patch_turns_the_old_file_into_the_new_one_and_only_the_patch_is_fetched() {
        let dir = TempDir::new("delta-single");
        let (manifest, new) = one_file(&dir, script(join_files));
        dir.write("Game/same.bin", b"same");
        let record = Record::of(dir.path(), "1.0", &[entry("Game/a.pak", OLD)]);
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

        let fetch = needed(&dir, &manifest);
        assert_eq!(paths(&fetch), ["Game/a.pak"]);
        let planned = delta_plan(&fake, dir.path(), &manifest, &record, &fetch, &HashSet::new(), &Hashed::default())
            .await
            .unwrap();
        assert_eq!(patched_outputs(&planned), HashSet::from([manifest_key("Game/a.pak")]));
        assert_eq!(
            patch_room(dir.path(), &planned).await,
            5 + 5 + 11,
            "the patch, the growth and the old copy beside the new"
        );
        let patched = run(&fake, dir.path(), &manifest, Vec::new(), planned, fetch, &Hashed::default()).await.unwrap();

        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
        assert!(patched.fetch.is_empty(), "nothing is left for the download");
        assert_eq!(*fake.fetched.lock(), [vec!["Game/a.pak.peebify-patch".to_string()]]);
        assert!(fake.checked.lock().is_empty(), "a base the record vouches for is not hashed");
        assert_eq!(patched.written, [dir.path().join("Game").join("a.pak")]);
        assert_eq!(
            (fake.patch_total.load(Ordering::SeqCst), fake.patch_done.load(Ordering::SeqCst)),
            (32, 32),
            "written, then checked"
        );
        assert_eq!(
            (patched.freed_files, leftovers(&dir)),
            (0, Vec::<String>::new()),
            "the base is the output, so it stays"
        );
        assert!(fake.writes.load(Ordering::SeqCst) > 0, "the install is marked as being written");
    }

    #[tokio::test]
    async fn a_base_that_is_not_the_build_the_patch_expects_sends_its_file_to_the_download() {
        let dir = TempDir::new("delta-base");
        let (manifest, _) = one_file(&dir, script(|_| panic!("a patch must not run on a wrong base")));
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

        std::fs::write(dir.path().join("Game/a.pak"), b"THE OLD PAK").unwrap();
        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        assert_eq!(paths(&patched.fetch), ["Game/a.pak", "Game/same.bin"]);
        assert_eq!(*fake.checked.lock(), [vec!["Game/a.pak".to_string()]], "an unrecorded base is hashed");
        assert!(fake.fetched.lock().is_empty() && patched.written.is_empty());
        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), b"THE OLD PAK");

        std::fs::write(dir.path().join("Game/a.pak"), OLD).unwrap();
        let record = Record::of(dir.path(), "1.0", &[entry("Game/a.pak", OLD)]);
        std::fs::write(dir.path().join("Game/a.pak"), b"a modded pk").unwrap();
        let later =
            std::fs::metadata(dir.path().join("Game/a.pak")).unwrap().modified().unwrap() + Duration::from_secs(5);
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("Game/a.pak"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        let patched = update(&fake, &dir, &manifest, &record).await.unwrap();
        assert_eq!(
            paths(&patched.fetch),
            ["Game/a.pak", "Game/same.bin"],
            "a file changed since it was recorded is hashed, not trusted"
        );
        assert_eq!(fake.checked.lock().len(), 2);

        std::fs::remove_file(dir.path().join("Game/a.pak")).unwrap();
        let patched = update(&fake, &dir, &manifest, &record).await.unwrap();
        assert_eq!(patched.fetch.len(), 2);
        assert_eq!(fake.checked.lock().len(), 2, "a missing base needs no hashing");
        assert!(fake.fetched.lock().is_empty() && leftovers(&dir).is_empty());
    }

    #[tokio::test]
    async fn a_record_held_by_an_unfinished_update_vouches_for_nothing() {
        let dir = TempDir::new("delta-held");
        let (manifest, new) = one_file(&dir, script(join_files));
        Record::of(dir.path(), "1.0", &[entry("Game/a.pak", OLD)]).save(dir.path()).unwrap();
        Record::hold(dir.path(), "2.0");
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

        let patched = update(&fake, &dir, &manifest, &Record::load(dir.path())).await.unwrap();

        assert_eq!(*fake.checked.lock(), [vec!["Game/a.pak".to_string()]]);
        assert_eq!(paths(&patched.fetch), ["Game/same.bin"]);
        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
    }

    #[tokio::test]
    async fn a_patch_that_cannot_be_fetched_leaves_its_file_to_the_download() {
        let dir = TempDir::new("delta-fetch");
        let (manifest, _) = one_file(&dir, script(|_| panic!("there is no patch to apply")));
        let fake = Fake::default();

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

        assert_eq!(paths(&patched.fetch), ["Game/a.pak", "Game/same.bin"]);
        assert_eq!(fake.fetched.lock().len(), 1);
        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), OLD);
        assert_eq!((fake.patch_total.load(Ordering::SeqCst), leftovers(&dir)), (0, Vec::<String>::new()));
    }

    #[tokio::test]
    async fn a_patch_that_fails_to_apply_or_writes_the_wrong_file_is_never_swapped_in() {
        let failing = |job: &PatchJob| {
            std::fs::write(&job.outputs[0].path, b"half a file").unwrap();
            Err("the diff is damaged".to_string())
        };
        let wrong_bytes = |job: &PatchJob| {
            std::fs::write(&job.outputs[0].path, vec![b'x'; job.outputs[0].size as usize]).unwrap();
            Ok(Patched::unchecked())
        };
        let wrong_size = |job: &PatchJob| {
            std::fs::write(&job.outputs[0].path, b"short").unwrap();
            Ok(Patched::hashed(vec![Some(job.outputs[0].hash)]))
        };
        let lying = |job: &PatchJob| {
            std::fs::write(&job.outputs[0].path, vec![b'y'; job.outputs[0].size as usize]).unwrap();
            Ok(Patched::hashed(vec![Some(md5(b"some other file"))]))
        };
        let nothing = |_: &PatchJob| Ok(Patched::unchecked());
        let cases: [(&str, Arc<dyn Patcher>); 5] = [
            ("fails", script(failing)),
            ("wrong-bytes", script(wrong_bytes)),
            ("wrong-size", script(wrong_size)),
            ("lying", script(lying)),
            ("nothing", script(nothing)),
        ];
        for (name, apply) in cases {
            let dir = TempDir::new(&format!("delta-{name}"));
            let (manifest, _) = one_file(&dir, apply);
            let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

            let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

            assert_eq!(
                paths(&patched.fetch),
                ["Game/a.pak", "Game/same.bin"],
                "{name}: the file still goes to the download"
            );
            assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), OLD, "{name}: the old file stays whole");
            assert!(patched.written.is_empty() && leftovers(&dir).is_empty(), "{name}");
            assert_eq!(patched.freed_files, 0, "{name}");
        }
    }

    fn pair(dir: &TempDir, apply: Arc<dyn Patcher>) -> (Manifest, [Vec<u8>; 2]) {
        let (pak, sig) = (b"old pak bytes".as_slice(), b"old sig".as_slice());
        dir.write("Game/x.pak", pak);
        dir.write("Game/x.sig", sig);
        let new = [joined(&[pak, sig], DIFF, 0, 2), joined(&[pak, sig], DIFF, 1, 2)];
        let delta = Delta::new(
            whole(DIFF_URL, DIFF),
            vec![base("Game/x.pak", pak), base("Game/x.sig", sig)],
            vec!["Game/x.pak".into(), "Game/x.sig".into()],
            apply,
        );
        (game(vec![entry("Game/x.pak", &new[0]), entry("Game/x.sig", &new[1])], vec![delta]), new)
    }

    #[tokio::test]
    async fn an_interrupted_patch_run_is_safe_to_run_again() {
        let dir = TempDir::new("delta-again");
        let stop = Arc::new(Gate::default());
        let stopping = {
            let stop = Arc::clone(&stop);
            script(move |job| {
                std::fs::write(&job.outputs[0].path, b"half").unwrap();
                stop.cancelled.store(true, Ordering::SeqCst);
                Err("stopped".to_string())
            })
        };
        let (manifest, _) = pair(&dir, stopping);
        let fake = Fake { gate: stop, ..Fake::serving(&[(DIFF_URL, DIFF)]) };

        let stopped = update(&fake, &dir, &manifest, &Record::default()).await;
        assert_eq!(stopped.err().as_deref(), Some(ABORTED));
        assert_eq!(std::fs::read(dir.path().join("Game/x.pak")).unwrap(), b"old pak bytes");
        assert!(dir.path().join("Game/x.pak.peebify-patch").is_file(), "the fetched patch waits for the next run");
        assert!(!dir.path().join("Game/x.pak.peebify-new").exists());

        let (manifest, new) = pair(&dir, script(join_files));
        let fake = Fake::default();
        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        assert!(fake.fetched.lock().is_empty(), "the patch already on disk is used");
        assert!(patched.fetch.is_empty() && leftovers(&dir).is_empty());
        assert_eq!(std::fs::read(dir.path().join("Game/x.pak")).unwrap(), new[0]);
        assert_eq!(std::fs::read(dir.path().join("Game/x.sig")).unwrap(), new[1]);
        assert_eq!(patched.written.len(), 2);

        let again = update(&Fake::default(), &dir, &manifest, &Record::default()).await.unwrap();
        assert!(again.fetch.is_empty() && again.written.is_empty(), "files already right are left alone");

        dir.write("Game/x.sig", b"old sig");
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);
        let half = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        assert_eq!(paths(&half.fetch), ["Game/x.sig"], "with its base already replaced, the rest is downloaded");
        assert!(fake.fetched.lock().is_empty());
        assert_eq!(std::fs::read(dir.path().join("Game/x.pak")).unwrap(), new[0]);
    }

    #[tokio::test]
    async fn a_cancel_while_patching_stops_the_job_and_swaps_nothing() {
        let dir = TempDir::new("delta-cancel");
        let stop = Arc::new(Gate::default());
        let cancelling = {
            let stop = Arc::clone(&stop);
            script(move |job| {
                let done = join_files(job);
                stop.cancelled.store(true, Ordering::SeqCst);
                done
            })
        };
        let (manifest, _) = pair(&dir, cancelling);
        let fake = Fake { gate: stop, ..Fake::serving(&[(DIFF_URL, DIFF)]) };

        let stopped = update(&fake, &dir, &manifest, &Record::default()).await;

        assert_eq!(stopped.err().as_deref(), Some(ABORTED));
        assert_eq!(std::fs::read(dir.path().join("Game/x.pak")).unwrap(), b"old pak bytes");
        assert_eq!(std::fs::read(dir.path().join("Game/x.sig")).unwrap(), b"old sig");
        assert!(
            !dir.path().join("Game/x.pak.peebify-new").exists() && !dir.path().join("Game/x.sig.peebify-new").exists()
        );
    }

    #[tokio::test]
    async fn a_paused_job_patches_nothing_until_it_is_resumed() {
        let dir = TempDir::new("delta-pause");
        let seen_paused = Arc::new(AtomicBool::new(false));
        let watching = {
            let seen_paused = Arc::clone(&seen_paused);
            script(move |job| {
                seen_paused.fetch_or(job.paused(), Ordering::SeqCst);
                join_files(job)
            })
        };
        let (manifest, new) = one_file(&dir, watching);
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);
        fake.gate.paused.store(true, Ordering::SeqCst);
        let (gate, started) = (Arc::clone(&fake.gate), Instant::now());
        let resume = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            gate.paused.store(false, Ordering::SeqCst);
        });

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

        resume.join().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(400), "the patch ran while the job was paused");
        assert!(!seen_paused.load(Ordering::SeqCst));
        assert_eq!(paths(&patched.fetch), ["Game/same.bin"]);
        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
    }

    #[tokio::test]
    async fn several_outputs_are_swapped_together_and_bases_the_new_build_dropped_are_removed() {
        let dir = TempDir::new("delta-moved");
        let (pak, sig, shared) = (b"pak 45 old".as_slice(), b"sig 45".as_slice(), b"shared file".as_slice());
        dir.write("Client/Content/Paks/p45.pak", pak);
        dir.write("Client/Content/Paks/p45.sig", sig);
        dir.write("Client/shared.bin", shared);
        let old = [
            entry("Client/Content/Paks/p45.pak", pak),
            entry("Client/Content/Paks/p45.sig", sig),
            entry("Client/shared.bin", shared),
        ];
        let record = Record::of(dir.path(), "3.7.2", &old);
        let new = [joined(&[pak, sig, shared], DIFF, 0, 2), joined(&[pak, sig, shared], DIFF, 1, 2)];
        let outputs = ["Client/Saved/Resources/3.8.0/Base/p45.pak", "Client/Saved/Resources/3.8.0/Base/p45.sig"];
        let delta = Delta::new(
            whole(DIFF_URL, DIFF),
            old.iter().map(|file| Base::new(file.path.clone(), file.size, file.hash)).collect(),
            outputs.iter().map(|path| (*path).into()).collect(),
            script(join_files),
        );
        let manifest = game(vec![entry(outputs[0], &new[0]), entry(outputs[1], &new[1]), old[2].clone()], vec![delta]);
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

        let patched = update(&fake, &dir, &manifest, &record).await.unwrap();

        assert!(patched.fetch.is_empty() && fake.checked.lock().is_empty());
        assert_eq!(std::fs::read(dir.path().join(outputs[0])).unwrap(), new[0]);
        assert_eq!(std::fs::read(dir.path().join(outputs[1])).unwrap(), new[1]);
        assert_eq!((patched.freed_files, patched.freed_bytes), (2, 16), "both spent bases are gone");
        assert!(!dir.path().join("Client/Content").exists(), "and the folder they emptied");
        assert!(dir.path().join("Client/shared.bin").is_file(), "a base the new build still lists stays");
        assert!(patched.unremoved.is_empty() && leftovers(&dir).is_empty());
    }

    #[tokio::test]
    async fn a_patch_can_be_a_slice_of_a_shared_blob_and_its_base_can_have_another_name() {
        let dir = TempDir::new("delta-range");
        let old = b"old block bytes";
        dir.write("Asb/0a1b.block", old);
        let new = joined(&[old], DIFF, 0, 1);
        let blob = [b"head".as_slice(), DIFF, b"tail"].concat();
        let patch = Patch::range("https://cdn.example/diffs/blob_1", 4, DIFF.len() as u64);
        assert_eq!(
            patch.entry("x").source,
            Source::Range { url: "https://cdn.example/diffs/blob_1".into(), offset: 4 }
        );
        let delta = Delta::single(patch, base("Asb/0a1b.block", old), "Asb/9f8e.block", script(join_files));
        let manifest = game(vec![entry("Asb/9f8e.block", &new)], vec![delta]);
        let fake = Fake::serving(&[("https://cdn.example/diffs/blob_1", &blob)]);

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

        assert_eq!(*fake.checked.lock(), [vec!["Asb/0a1b.block".to_string()]]);
        assert_eq!(*fake.fetched.lock(), [vec!["Asb/9f8e.block.peebify-patch".to_string()]]);
        assert_eq!(std::fs::read(dir.path().join("Asb/9f8e.block")).unwrap(), new);
        assert!(
            !dir.path().join("Asb/0a1b.block").exists(),
            "the old name, proven to be the old build's file, is removed"
        );
        assert_eq!((patched.freed_files, patched.fetch.len()), (1, 0));
    }

    #[tokio::test]
    async fn a_patch_that_saves_nothing_or_cannot_be_checked_is_not_planned() {
        let dir = TempDir::new("delta-unusable");
        dir.write("Game/a.pak", OLD);
        dir.write("Game/b.pak", OLD);
        let never = || script(|_| panic!("an unusable patch must not run"));
        let new = joined(&[OLD], DIFF, 0, 1);
        let unhashed = Entry::new("Game/b.pak", new.len() as u64, Hash::None, "https://cdn.example/full/b.pak");
        let big = vec![b'p'; new.len()];
        let deltas = vec![
            Delta::single(whole("https://cdn.example/big", &big), base("Game/a.pak", OLD), "Game/a.pak", never()),
            Delta::single(whole(DIFF_URL, DIFF), base("Game/b.pak", OLD), "Game/b.pak", never()),
            Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/unlisted.pak", never()),
            Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/fine.pak", never()),
            Delta::new(whole(DIFF_URL, DIFF), vec![base("Game/a.pak", OLD)], Vec::new(), never()),
        ];
        dir.write("Game/fine.pak", b"fine");
        let manifest = game(vec![entry("Game/a.pak", &new), unhashed.clone(), entry("Game/fine.pak", b"fine")], deltas);
        let fake = Fake::serving(&[(DIFF_URL, DIFF), ("https://cdn.example/big", &big)]);
        let fetch = vec![entry("Game/a.pak", &new), unhashed];

        let planned =
            delta_plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &Hashed::default())
                .await
                .unwrap();
        assert!(planned.is_empty());

        let twice = vec![
            Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/a.pak", script(join_files)),
            Delta::single(whole(DIFF_URL, DIFF), base("Game/b.pak", OLD), "game\\A.pak", never()),
        ];
        let manifest = game(vec![entry("Game/a.pak", &new)], twice);
        let planned = delta_plan(
            &fake,
            dir.path(),
            &manifest,
            &Record::default(),
            &fetch[..1],
            &HashSet::new(),
            &Hashed::default(),
        )
        .await
        .unwrap();
        assert_eq!(planned.len(), 1, "a file is written by one patch only");
        let spoken = HashSet::from([manifest_key("Game/a.pak")]);
        assert!(delta_plan(&fake, dir.path(), &manifest, &Record::default(), &fetch[..1], &spoken, &Hashed::default())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_file_the_install_holds_under_another_name_is_moved_or_copied_instead_of_downloaded() {
        let dir = TempDir::new("reuse");
        let (a, b, c) = (b"alpha bytes".as_slice(), b"bravo bytes".as_slice(), b"charlie".as_slice());
        dir.write("old/a.bin", a);
        dir.write("keep/b.bin", b);
        dir.write("old/c.bin", c);
        let installed = [entry("old/a.bin", a), entry("keep/b.bin", b), entry("old/c.bin", c)];
        let record = Record::of(dir.path(), "1.0", &installed);
        let entries = vec![
            entry("new/a.bin", a),
            entry("keep/b.bin", b),
            entry("copy/b.bin", b),
            entry("new/c1.bin", c),
            entry("new/c2.bin", c),
            entry("new/d.bin", b"brand new"),
        ];
        let manifest = game(entries, Vec::new());
        let fake = Fake::default();

        let patched = update(&fake, &dir, &manifest, &record).await.unwrap();

        assert_eq!(paths(&patched.fetch), ["new/d.bin"]);
        assert!(fake.fetched.lock().is_empty() && fake.checked.lock().is_empty());
        for (path, bytes) in
            [("new/a.bin", a), ("keep/b.bin", b), ("copy/b.bin", b), ("new/c1.bin", c), ("new/c2.bin", c)]
        {
            assert_eq!(std::fs::read(dir.path().join(path)).unwrap(), bytes, "{path}");
        }
        assert!(!dir.path().join("old").exists(), "names the new build dropped were moved away");
        assert_eq!(patched.written.len(), 4);
        assert!(leftovers(&dir).is_empty() && fake.writes.load(Ordering::SeqCst) > 0);
    }

    #[tokio::test]
    async fn only_an_untouched_recorded_file_with_a_strong_checksum_is_reused() {
        let dir = TempDir::new("reuse-not");
        let bytes = b"same bytes".as_slice();
        dir.write("old/a.bin", bytes);
        dir.write("old/weak.bin", bytes);
        let weak = |path: &str| Entry::new(path, bytes.len() as u64, Hash::Crc32(crc32fast::hash(bytes)), "");
        let record = Record::of(dir.path(), "1.0", &[entry("old/a.bin", bytes), weak("old/weak.bin")]);
        let manifest = game(vec![entry("new/a.bin", bytes), weak("new/weak.bin")], Vec::new());
        let fetch = needed(&dir, &manifest);

        assert_eq!(
            plan_reuse(dir.path(), &manifest, &record, &fetch).await.len(),
            1,
            "the weakly hashed file is downloaded"
        );
        assert!(
            plan_reuse(dir.path(), &manifest, &Record::default(), &fetch).await.is_empty(),
            "nothing recorded, nothing reused"
        );
        Record::of(dir.path(), "1.0", &[entry("old/a.bin", bytes)]).save(dir.path()).unwrap();
        Record::hold(dir.path(), "2.0");
        assert!(
            plan_reuse(dir.path(), &manifest, &Record::load(dir.path()), &fetch).await.is_empty(),
            "a held record vouches for nothing"
        );

        let based = Delta::single(whole(DIFF_URL, DIFF), base("old/a.bin", bytes), "new/other.bin", script(join_files));
        let with_delta = game(vec![entry("new/a.bin", bytes)], vec![based]);
        let reuse = plan_reuse(dir.path(), &with_delta, &record, &fetch[..1]).await;
        assert!(
            reuse_targets(&reuse, true).is_empty() && reuse_targets(&reuse, false).len() == 1,
            "a patch base is copied, not moved"
        );

        std::fs::write(dir.path().join("old/a.bin"), b"SAME BYTES").unwrap();
        let later =
            std::fs::metadata(dir.path().join("old/a.bin")).unwrap().modified().unwrap() + Duration::from_secs(5);
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("old/a.bin"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(
            plan_reuse(dir.path(), &manifest, &record, &fetch).await.is_empty(),
            "a file changed since it was recorded is not trusted"
        );
        let patched = update(&Fake::default(), &dir, &manifest, &record).await.unwrap();
        assert_eq!(patched.fetch.len(), 2);
        assert_eq!(std::fs::read(dir.path().join("old/a.bin")).unwrap(), b"SAME BYTES");
    }

    struct Meddler {
        path: PathBuf,
        done: AtomicBool,
    }

    impl Control for Meddler {
        fn is_cancelled(&self) -> bool {
            if !self.done.swap(true, Ordering::SeqCst) {
                std::fs::write(&self.path, b"BRAVO BYTES").unwrap();
                let later = std::fs::metadata(&self.path).unwrap().modified().unwrap() + Duration::from_secs(5);
                std::fs::OpenOptions::new().write(true).open(&self.path).unwrap().set_modified(later).unwrap();
            }
            false
        }
    }

    #[test]
    fn a_file_that_changes_while_it_is_copied_is_not_put_in_place() {
        let dir = TempDir::new("reuse-meddled");
        let bytes = b"bravo bytes".as_slice();
        let source = dir.write("keep/b.bin", bytes);
        let record = Record::of(dir.path(), "1.0", &[entry("keep/b.bin", bytes)]);
        let reuse = Reuse { from: record.files()[0].clone(), to: entry("copy/b.bin", bytes), moved: false };

        let refused = place(dir.path(), &reuse, &Meddler { path: source, done: AtomicBool::new(false) }).unwrap_err();

        assert!(refused.contains("changed while it was copied"), "{refused}");
        assert!(!dir.path().join("copy/b.bin").exists() && leftovers(&dir).is_empty());
    }

    #[tokio::test]
    async fn an_old_file_accepted_by_its_size_alone_is_read_but_never_removed() {
        let dir = TempDir::new("delta-unproven-base");
        let old = b"old block bytes";
        let kept = dir.write("Game/Saved/slot.sav", old);
        let new = joined(&[old], DIFF, 0, 1);
        let unproven = Base::new("Game/Saved/slot.sav", old.len() as u64, Hash::None);
        let manifest = game(
            vec![entry("Game/new.pak", &new)],
            vec![Delta::single(whole(DIFF_URL, DIFF), unproven, "Game/new.pak", script(join_files))],
        );
        let fake = Fake::serving(&[(DIFF_URL, DIFF)]);

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

        assert_eq!(std::fs::read(dir.path().join("Game/new.pak")).unwrap(), new);
        assert!(kept.is_file(), "a file only its size spoke for was deleted");
        assert_eq!((patched.freed_files, patched.unremoved.len()), (0, 0));
    }

    #[test]
    fn patching_needs_room_for_the_growth_and_the_largest_files_staged_at_once() {
        let (large, small) = (false, true);
        assert_eq!(delta_bytes(&[]), 0);
        assert_eq!(delta_bytes(&[(100, 30_000, large), (0, 7_000, large), (5, 6_000, large)]), 105 + 30_000);
        let many: Vec<(u64, u64, bool)> = (0..10).map(|i| (1, 10 + i, small)).collect();
        assert_eq!((DELTA_LANES, delta_bytes(&many)), (4, 10 + 19 + 18 + 17 + 16));
        assert_eq!(delta_bytes(&[(0, 50, large), (0, 20, small), (0, 20, small), (0, 20, small)]), 60);
        assert_eq!(delta_bytes(&[(40, 0, large)]), 40, "a new file only grows the install");
    }

    // ------------ One Download Stage ------------
    // A patched update fetches patches, patches, then downloads what is left.
    // The percent those rounds report is one bar.
    const B_URL: &str = "https://cdn.example/patch/b.diff";
    const B_DIFF: &[u8] = b"+second diff";

    fn three_rounds(dir: &TempDir, second: Arc<dyn Patcher>) -> (Manifest, Fake) {
        let old_b = b"the old b pak, a little longer".as_slice();
        dir.write("Game/a.pak", OLD);
        dir.write("Game/b.pak", old_b);
        let (new_a, new_b, whole_c) = (joined(&[OLD], DIFF, 0, 1), joined(&[old_b], B_DIFF, 0, 1), vec![7u8; 60]);
        let deltas = vec![
            Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/a.pak", script(join_files)),
            Delta::single(whole(B_URL, B_DIFF), base("Game/b.pak", old_b), "Game/b.pak", second),
        ];
        let manifest =
            game(vec![entry("Game/a.pak", &new_a), entry("Game/b.pak", &new_b), entry("Game/c.bin", &whole_c)], deltas);
        let fake = Fake::serving(&[
            (DIFF_URL, DIFF),
            (B_URL, B_DIFF),
            ("https://cdn.example/full/Game/b.pak", &new_b),
            ("https://cdn.example/full/Game/c.bin", &whole_c),
        ]);
        (manifest, fake)
    }

    async fn download_the_rest(fake: &Fake, dir: &TempDir, patched: &Patching) {
        if !patched.fetch.is_empty() {
            fake.begin_round(&patched.fetch, None);
            fake.fetch(patched.fetch.clone(), dir.path()).await.unwrap();
        }
    }

    fn never_steps_back(fake: &Fake) -> Vec<(&'static str, f64)> {
        let seen = fake.reports.seen.lock().clone();
        assert!(seen.windows(2).all(|pair| pair[0].1 <= pair[1].1), "the percent stepped back: {seen:?}");
        assert_eq!(
            (seen.first().map(|first| first.1), seen.last().map(|last| last.1)),
            (Some(0.0), Some(100.0)),
            "{seen:?}"
        );
        seen
    }

    #[tokio::test]
    async fn a_patched_update_reads_as_one_download_stage_that_never_steps_back() {
        let dir = TempDir::new("stage-patched");
        let (manifest, fake) = three_rounds(&dir, script(join_files));

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        assert_eq!(paths(&patched.fetch), ["Game/c.bin"]);
        fake.reports.note("downloading");
        download_the_rest(&fake, &dir, &patched).await;

        let seen = never_steps_back(&fake);
        let (patches, outputs) =
            ((DIFF.len() + B_DIFF.len()) as f64, (manifest.entries[0].size + manifest.entries[1].size) as f64);
        let total = patches + outputs + 60.0;
        let first = seen.iter().position(|(phase, _)| *phase == "patching").unwrap();
        let last = seen.iter().rposition(|(phase, _)| *phase == "patching").unwrap();
        let near = |shown: f64, share: f64| (shown - share / total * 100.0).abs() < 1e-9;
        assert!(
            seen[..first].iter().all(|(phase, _)| *phase == "downloading") && near(seen[first].1, patches),
            "{seen:?}"
        );
        assert!(
            near(seen[last].1, patches + outputs),
            "the patching ends at the share of the patches and what they write: {seen:?}"
        );
        assert!(
            near(seen[last + 1].1, patches + outputs),
            "a report before the last round begins stays where the patching ended"
        );
        assert!(seen[last + 1..].iter().all(|(phase, _)| *phase == "downloading"));
        assert!(manifest.entries.iter().all(|file| valid(dir.path(), file)));
    }

    #[tokio::test]
    async fn a_patch_that_falls_back_leaves_the_stage_climbing_to_the_end() {
        let dir = TempDir::new("stage-fallback");
        let (manifest, fake) = three_rounds(&dir, script(|_| Err("the patch does not apply".to_string())));

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        assert_eq!(
            paths(&patched.fetch),
            ["Game/b.pak", "Game/c.bin"],
            "the file whose patch failed joins the download"
        );
        let before = fake.reports.seen.lock().last().map(|last| last.1).unwrap();
        download_the_rest(&fake, &dir, &patched).await;

        let seen = never_steps_back(&fake);
        assert!(
            before < 100.0 && seen.iter().filter(|(_, percent)| *percent > before).count() >= 2,
            "the larger download fills what is left: {seen:?}"
        );
        assert!(manifest.entries.iter().all(|file| valid(dir.path(), file)));
    }

    #[tokio::test]
    async fn a_pause_and_resume_report_the_stage_where_it_stands() {
        let dir = TempDir::new("stage-paused");
        let shared: Arc<Mutex<Option<Arc<Reports>>>> = Arc::new(Mutex::new(None));
        let handed = Arc::clone(&shared);
        let pausing = script(move |job| {
            let reports = handed.lock().clone().unwrap();
            let before = reports.percents().last().copied();
            reports.note("downloading");
            reports.note("downloading");
            assert_eq!(reports.percents().last().copied(), before, "a pause moved the bar");
            join_files(job)
        });
        let (mut manifest, fake) = three_rounds(&dir, pausing);
        manifest.deltas.swap(0, 1);
        *shared.lock() = Some(Arc::clone(&fake.reports));

        let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
        download_the_rest(&fake, &dir, &patched).await;

        never_steps_back(&fake);
        assert!(patched.fetch.len() == 1 && manifest.entries.iter().all(|file| valid(dir.path(), file)));
    }

    // ------------ Checked Once ------------
    // The old files and fetched patches an update's check hashed up front are proven by that checksum: planning and
    // patching read none of them again, and one that changed since, or did not match, is never used unproven.
    fn dropped_name(dir: &TempDir) -> (Manifest, Vec<u8>) {
        dir.write("Old/a.pak", OLD);
        dir.write("Game/a.pak.peebify-patch", DIFF);
        let new = joined(&[OLD], DIFF, 0, 1);
        let delta = Delta::single(whole(DIFF_URL, DIFF), base("Old/a.pak", OLD), "Game/a.pak", script(join_files));
        (game(vec![entry("Game/a.pak", &new)], vec![delta]), new)
    }

    #[tokio::test]
    async fn the_old_files_and_patches_the_check_hashed_up_front_are_not_read_again() {
        let dir = TempDir::new("delta-up-front");
        let (manifest, new) = dropped_name(&dir);
        let fake = Fake::default();

        let extras = up_front(dir.path(), &manifest, &Record::default(), &Triage::default()).await;
        assert_eq!(paths(&extras), ["Old/a.pak", "Game/a.pak.peebify-patch"]);
        let hashed = fake.check(dir.path(), extras, "", false).await.unwrap().hashed;
        let fetch = needed(&dir, &manifest);
        let planned = delta_plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed)
            .await
            .unwrap();
        let patched = run(&fake, dir.path(), &manifest, Vec::new(), planned, fetch, &hashed).await.unwrap();

        assert_eq!(fake.checked.lock().len(), 1, "only the up-front check read the files");
        assert!(fake.fetched.lock().is_empty() && patched.fetch.is_empty());
        assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
        assert_eq!(
            fake.disk.load(Ordering::SeqCst),
            new.len() as u64,
            "what the patcher wrote is fed to the disk rate"
        );
        assert!(up_front(dir.path(), &game(Vec::new(), Vec::new()), &Record::default(), &Triage::default())
            .await
            .is_empty());

        let other = TempDir::new("delta-up-front-in-place");
        let (in_place, _) = one_file(&other, script(join_files));
        let extras = up_front(other.path(), &in_place, &Record::default(), &Triage::default()).await;
        assert_eq!(paths(&extras), ["Game/a.pak"], "the file list's check never reads an old file of another size");
    }

    #[tokio::test]
    async fn an_old_file_changed_after_the_check_or_not_matching_it_is_never_used_unproven() {
        let dir = TempDir::new("delta-up-front-changed");
        let (manifest, _) = dropped_name(&dir);
        let fake = Fake::default();
        let extras = up_front(dir.path(), &manifest, &Record::default(), &Triage::default()).await;
        let hashed = fake.check(dir.path(), extras, "", false).await.unwrap().hashed;

        std::fs::write(dir.path().join("Old/a.pak"), b"THE OLD PAK").unwrap();
        let later =
            std::fs::metadata(dir.path().join("Old/a.pak")).unwrap().modified().unwrap() + Duration::from_secs(5);
        std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("Old/a.pak"))
            .unwrap()
            .set_modified(later)
            .unwrap();
        let fetch = needed(&dir, &manifest);
        let planned = delta_plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed)
            .await
            .unwrap();
        assert!(
            planned.is_empty() && fake.checked.lock().len() == 2,
            "a file changed since it was hashed is hashed again"
        );

        let hashed = fake
            .check(dir.path(), vec![Entry::new("Old/a.pak", OLD.len() as u64, md5(OLD), "")], "", false)
            .await
            .unwrap()
            .hashed;
        let planned = delta_plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed)
            .await
            .unwrap();
        assert!(
            planned.is_empty() && fake.checked.lock().len() == 3,
            "a file hashed wrong is refused without a second read"
        );
    }
}
