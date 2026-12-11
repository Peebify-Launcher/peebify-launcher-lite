// ------------ Repair And Clean-up ------------
// One game's repair, the Finalizing clean-up that removes what a finished job leaves, and the clean-up job that
// runs it on its own from the publisher's file list.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{
    ensure_disk_space, status, FileProgress, JobCore, JobKind, MirrorSet, TransferJob, HEADROOM_REPAIR, SCAN_PHASE,
};
use crate::backend::downloads::extract::{self, remove_downloaded_packages};
use crate::backend::downloads::install::write_bytes;
use crate::backend::downloads::manifest::{self, Before, Cx, Entry, Leftovers, Manifest, Publisher};
use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::downloads::validator;
use crate::backend::downloads::validator::{
    modified_nanos, Record, RecordEntry, Tidied, Unknown, GAME_CONFIG_FILE, INSTALL_MARKER_FILE, INSTALL_RECORD_FILE,
    LOCAL_INDEX_FILE, PART_ARTIFACT_SUFFIXES, PENDING_SUFFIX,
};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{
    fmt_io, is_version_newer, manifest_key, remove_empty_parents, safe_join, same_version,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

// ------------ Repair ------------
// One game's repair: the manager that owns it, the manifest and package repairs, and the advice shown when a repair
// cannot fetch a file.

pub struct GameRepairManager {
    core: Arc<JobCore>,
    stale: StaleRefusal,
}

impl std::ops::Deref for GameRepairManager {
    type Target = JobCore;

    // Lets the manager be used as its job core.
    fn deref(&self) -> &JobCore {
        &self.core
    }
}

impl GameRepairManager {
    // Creates the repair manager for the game profile.
    pub fn new(app: App, profile: &'static Value) -> Arc<Self> {
        Arc::new(Self {
            core: JobCore::new(app, JobKind::Repair, profile),
            stale: StaleRefusal::default(),
        })
    }

    // Lets a running repair carry on while the game is played.
    pub fn keep_repairing_while_playing(&self) {
        self.keep_while_playing();
    }

    // Returns the phase the repair shows for the stage its tracker is in.
    fn stage_phase(&self) -> Phase {
        match self.tracker.phase().as_str() {
            "repairing" => Phase::Repairing,
            "extracting" => Phase::Extracting,
            "validating" => SCAN_PHASE,
            _ => Phase::Downloading,
        }
    }

    // Pauses the repair, ignored while unpacking since that cannot pause.
    pub fn pause_repair(&self) {
        if self.tracker.phase() == "extracting" {
            log::info!("Pause ignored because unpacking cannot be paused.");
            return;
        }
        if self.is_running() && self.gate.pause() {
            if self.tracker.phase() == "extracting" {
                self.gate.resume();
                log::info!("Pause ignored because unpacking cannot be paused.");
                return;
            }
            self.set_paused_power(true);
            self.publish(self.stage_phase(), json!({ "status": status::PAUSED }));
            log::info!("Repair paused ({}).", self.profile_id());
        }
    }

    // Resumes a paused repair and shows the status of the stage it was in.
    pub fn resume_repair(&self) {
        if self.is_running() && self.gate.resume() {
            self.set_paused_power(false);
            self.tracker.reset_speed_baseline();
            let phase = self.stage_phase();
            let status = match phase {
                Phase::Repairing => status::REPAIRING,
                Phase::Extracting => status::UNPACKING,
                _ => status::VALIDATING,
            };
            self.publish(Update::new(phase).resumed(), json!({ "status": status }));
            log::info!("Repair resumed ({}).", self.profile_id());
        }
    }

    // Cancels the repair.
    pub fn cancel_repair(&self) {
        self.cancel();
    }

    // Runs a quick or full repair of the folder and reports a failure, refusing if one already runs.
    pub async fn repair_game(self: &Arc<Self>, game_path: &Path, mode: &str) {
        let Some(_power) = self.begin() else {
            self.publish(
                Phase::Error,
                json!({ "status": status::ERROR, "error": "Repair process is already running." }),
            );
            return;
        };
        let start = chrono::Utc::now().timestamp_millis();
        self.stale.take();
        let result = if self.is_cancelled() {
            Err("Repair aborted".to_string())
        } else {
            self.run_repair(game_path, mode == "quick", start).await
        };
        if let Err(e) = result {
            self.fail(&e, self.stale.take());
        }
        self.end();
    }

    // Refuses while the game runs, then runs the publisher's own repair or the file list repair.
    async fn run_repair(self: &Arc<Self>, game_path: &Path, quick: bool, start_ms: i64) -> Result<(), String> {
        if let Some(message) =
            crate::backend::library::file_ops::running_refusal(&self.app, self.profile()).await
        {
            return Err(message);
        }
        let publisher = manifest::publisher(self.profile());
        if let Some(repair) = publisher.repair(&self.core, game_path, start_ms) {
            return repair.await;
        }
        self.repair_file_list(publisher, game_path, quick, start_ms).await
    }

    // ------------ Manifest Repair ------------
    // Checks the record's files by size (quick) or the manifest's by checksum (full), and fetches the bad ones again.
    // A latest-build game always checks the manifest, quick skipping files recorded at it.

    // Checks the files, cleans up, fetches the bad ones again and records the repaired install.
    async fn repair_file_list(self: &Arc<Self>, publisher: Arc<dyn Publisher>, game_path: &Path, quick: bool, start_ms: i64) -> Result<(), String> {
        let policy = publisher.policy(game_path);
        let latest = policy.latest;
        let by_size = quick && !policy.checksums;
        let mut manifest: Option<Manifest> = None;
        let local = if quick && !latest { Some(self.local_entries(game_path).await) } else { None };
        let files = match local {
            Some(Ok(local)) => {
                log::info!("Quick repair using local index: {} files", local.len());
                local
            }
            local => {
                if let Some(Err(local_error)) = local {
                    log::warn!("Local index failed ({local_error}), falling back to remote index");
                }
                let fetched = self.fetch_manifest(publisher.as_ref(), game_path, false).await?;
                if !latest {
                    self.refuse_stale_repair(game_path, &fetched.version)?;
                }
                log::info!(
                    "{} repair using remote index: {} files",
                    if quick { "Quick" } else { "Full" },
                    fetched.entries.len()
                );
                manifest.insert(fetched).entries.clone()
            }
        };
        if files.is_empty() && !manifest.as_ref().is_some_and(|m| m.containers.iter().any(|c| c.unpack.is_some())) {
            return Err("Invalid game index structure.".to_string());
        }
        let from_remote = manifest.is_some();
        let vouched = from_remote && !by_size;
        let mut cleaned = Cleaned::default();
        if let Some(fetched) = &manifest {
            let before = installed_before(&publisher, game_path).await;
            let job = self.transfer_job(game_path, None);
            let cx = Cx { app: &self.app, profile: self.profile(), dir: game_path, purpose: JobKind::Repair, job };
            let (unremoved, pick) = (Vec::new(), Pick::All);
            cleaned =
                finalize_cleanup(&self.core, publisher.as_ref(), &cx, fetched, before, unremoved, true, pick).await;
            validator::keep_tidied(game_path, cleaned.clone().tidied()).await;
            if publisher.keeps_local_index() {
                validator::write_local_index(game_path, &fetched.entries);
            }
        }

        let trusted = match (&manifest, quick && !by_size) {
            (Some(fetched), true) => self.recorded_at(game_path, fetched).await,
            _ => HashSet::new(),
        };
        let check = files.iter().filter(|f| !trusted.contains(&manifest_key(&f.path))).cloned().collect();
        let corrupt = self.validate_files(check, game_path, by_size).await?;
        if self.is_cancelled() {
            return Err("cancelled".to_string());
        }

        let mut sealed = Sealed::nothing_written();
        let (mut packaged, mut wanted_files) = (false, 0);
        if !corrupt.is_empty() || files.is_empty() {
            let mut fetched = match manifest.take() {
                Some(fetched) => fetched,
                None => {
                    let fetched = self.fetch_manifest(publisher.as_ref(), game_path, true).await?;
                    self.refuse_stale_repair(game_path, &fetched.version)?;
                    fetched
                }
            };
            if fetched.containers.iter().any(|c| c.unpack.is_some()) {
                let wanted = (!files.is_empty()).then(|| corrupt.iter().map(|f| f.path.to_string()).collect::<HashSet<_>>());
                wanted_files = wanted.as_ref().map_or(0, HashSet::len);
                sealed = self.repair_package(publisher.as_ref(), &mut fetched, wanted, game_path).await?;
                packaged = true;
            } else {
                let fetch = if from_remote { corrupt } else { listed_in(&fetched, &corrupt)? };
                sealed = self.repair_corrupt_files(fetch, fetched.mirrors.clone(), game_path).await?;
            }
            if self.is_cancelled() {
                return Err("cancelled".to_string());
            }
            manifest = Some(fetched);
        }
        if let Some(fetched) = &manifest {
            if vouched {
                manifest::make_dirs(game_path, &fetched.dirs);
                validator::record_install(game_path, fetched, Some(cleaned.tidied())).await;
            }
            if packaged || vouched && policy.records {
                if let Err(e) = publisher.after_seal(&self.core, game_path, fetched, &sealed).await {
                    log::warn!("Could not write the files of version {} after the repair: {e}", fetched.version);
                }
                self.clear_update_cache();
            }
        }

        let repaired = self.tracker.repaired_files();
        if !by_size && repaired >= wanted_files {
            self.clear_unfinished_update();
        }
        self.complete(start_ms, repaired, files.len().max(repaired), &cleaned);
        Ok(())
    }

    // ------------ Package Repair ------------
    // A game that comes as one package has no file to fetch for a damaged file: its package is fetched again (a whole
    // one staged is reused) and unpacked over the game.

    // Fetches the game's package again where needed and unpacks the damaged files over the game.
    async fn repair_package(
        self: &Arc<Self>,
        publisher: &dyn Publisher,
        fetched: &mut Manifest,
        wanted: Option<HashSet<String>>,
        game_path: &Path,
    ) -> Result<Sealed, String> {
        let container = fetched.containers.iter().find(|c| c.unpack.is_some()).ok_or("There is no package to repair from.")?;
        extract::remove_other_packages(game_path, container);
        let trusted = publisher.triage(game_path, &container.parts).trusted;
        let to_check = container.parts.iter().filter(|p| !trusted.contains(&manifest_key(&p.path))).cloned().collect();
        let fetch: Vec<Entry> = validator::check_files(&self.core, game_path, to_check, false, status::VALIDATING, false)
            .await?
            .into_iter()
            .map(|(part, _)| part)
            .collect();
        if !fetch.is_empty() {
            self.tracker.reset();
            self.tracker.set_totals(fetch.iter().map(|p| p.size).sum::<u64>() as f64, 1);
            self.repair_corrupt_files(fetch, fetched.mirrors.clone(), game_path).await?;
        }
        self.gate.wait_while_paused().await;
        if self.is_cancelled() {
            return Err("Repair aborted".to_string());
        }
        let (files, sealed) = extract::unpack_package(&self.core, game_path, container, wanted.as_ref()).await?;
        remove_downloaded_packages(&extract::downloaded_package_paths(game_path, &container.parts));

        let repaired = match &wanted {
            Some(wanted) if !files.is_empty() => files.iter().filter(|f| wanted.contains(&*f.path)).count(),
            Some(wanted) => wanted.len(),
            None => files.len(),
        };
        if let Some(wanted) = wanted.as_ref().filter(|w| repaired < w.len()) {
            log::warn!("{} damaged file(s) are not in the {} package.", wanted.len() - repaired, fetched.version);
        }
        match &wanted {
            _ if !files.is_empty() => fetched.entries = files,
            Some(wanted) => {
                for entry in fetched.entries.iter_mut().filter(|e| wanted.contains(&*e.path)) {
                    let on_disk = crate::backend::system::fs_util::safe_join(game_path, &entry.path)
                        .ok()
                        .and_then(|p| std::fs::metadata(p).ok());
                    entry.size = on_disk.map_or(entry.size, |meta| meta.len());
                }
            }
            None => {}
        }
        (0..repaired).for_each(|_| self.tracker.increment_repaired_files());
        Ok(sealed)
    }

    // Stops the repair when a newer version than the installed one is out.
    fn refuse_stale_repair(&self, game_path: &Path, remote_version: &str) -> Result<(), String> {
        let local =
            crate::backend::library::launch::local_game_version_for(self.profile(), &game_path.to_string_lossy());
        self.stale.check(remote_version, local.as_deref())
    }

    // Returns the files the record vouches for when it is for the fetched version, otherwise none.
    async fn recorded_at(&self, game_path: &Path, fetched: &Manifest) -> HashSet<String> {
        let (dir, version, files) = (game_path.to_path_buf(), fetched.version.trim().to_string(), fetched.entries.clone());
        host::spawn_blocking(move || {
            let record = validator::Record::load(&dir);
            if record.version == version {
                return record.vouches(&dir, &files);
            }
            log::info!("Quick repair: no recorded install for {version}, so every file is checked in full.");
            HashSet::new()
        })
        .await
        .unwrap_or_default()
    }

    // Reads the file list from the install record or the game's own index, needing at least 100 files.
    async fn local_entries(&self, game_path: &Path) -> Result<Vec<Entry>, String> {
        self.tracker.set_phase("fetching");
        self.publish(
            Phase::Downloading,
            json!({ "status": status::FETCHING_INDEX, "message": "Reading local file index..." }),
        );
        let dir = game_path.to_path_buf();
        host::spawn_blocking(move || {
            let recorded = validator::Record::load(&dir).entries();
            let origin = || validator::read_index_file(&dir.join("OriginResource.json"));
            for (name, files) in [("the install record", recorded), ("OriginResource.json", origin())] {
                if files.len() >= 100 {
                    log::info!("Found {} files in {name}", files.len());
                    return Ok(files);
                }
                if !files.is_empty() {
                    log::warn!("Only {} files found in {name}, checking next option...", files.len());
                }
            }
            Err("Quick Check failed: No valid local index found with sufficient files. Please run a Full Check."
                .to_string())
        })
        .await
        .map_err(|e| format!("local index task panicked: {e}"))?
    }

    // Fetches the publisher's manifest for the repair, showing the fetch on the current phase.
    async fn fetch_manifest(&self, publisher: &dyn Publisher, game_path: &Path, after_scan: bool) -> Result<Manifest, String> {
        let phase = if after_scan {
            SCAN_PHASE
        } else {
            self.tracker.set_phase("fetching");
            Phase::Downloading
        };
        self.publish(phase, json!({ "status": status::FETCHING_REPAIR_CONFIG }));
        let job = self.transfer_job(game_path, None);
        let cx = Cx { app: &self.app, profile: self.profile(), dir: game_path, purpose: JobKind::Repair, job };
        self.cancellable(publisher.manifest(&cx)).await
    }

    // Checks the files by size or by checksum and returns those that are damaged or missing.
    async fn validate_files(self: &Arc<Self>, files: Vec<Entry>, game_path: &Path, quick: bool) -> Result<Vec<Entry>, String> {
        log::info!(
            "Repair {} ({}, {}): validating {} files",
            self.profile_id(),
            if quick { "quick" } else { "full" },
            game_profiles::install_mode(self.profile()).unwrap_or("default"),
            files.len()
        );
        self.publish(
            SCAN_PHASE,
            json!({ "status": status::VALIDATING, "message": format!("Validating {} files...", files.len()) }),
        );
        let flagged = validator::check_files(&self.core, game_path, files, quick, status::VALIDATING, false).await?;
        Ok(flagged.into_iter().map(|(file, _)| file).collect())
    }

    // Downloads the damaged files again after checking for disk space and write access.
    async fn repair_corrupt_files(
        self: &Arc<Self>,
        corrupt: Vec<Entry>,
        publisher: Vec<String>,
        game_path: &Path,
    ) -> Result<Sealed, String> {
        let total_files = corrupt.len();
        let total_bytes: u64 = corrupt.iter().map(Entry::fetch_size).sum();
        let chunked = corrupt.iter().any(Entry::chunked);
        let space_needed = {
            let (dir, files) = (game_path.to_path_buf(), corrupt.clone());
            host::spawn_blocking(move || write_bytes(&dir, &files, 0))
                .await
                .unwrap_or(total_bytes)
        };
        ensure_disk_space(game_path, space_needed, 1.0, HEADROOM_REPAIR)?;
        if let Err(e) = crate::backend::system::fs_util::probe_writable(game_path) {
            if crate::backend::system::fs_util::is_access_denied(&e) {
                log::warn!("{} is not writable: {e}", game_path.display());
                return Err(crate::backend::system::fs_util::not_writable_message(game_path));
            }
            log::warn!("Could not probe {} for write access: {e}", game_path.display());
        }

        self.tracker.set_totals(total_bytes as f64, self.tracker.total_files());
        self.tracker
            .set_file_sizes(corrupt.iter().map(|f| (f.path.to_string(), f.fetch_size() as f64)).collect());
        self.tracker.set_phase("repairing");

        log::info!(
            "Starting repair of {total_files} files ({:.2}GB)",
            peebify_transfer::progress::gib(total_bytes as f64)
        );
        self.send_progress(Phase::Repairing, "Repairing missing/corrupted files", json!({}));

        let bases = publisher.iter().map(|base| base.trim_end_matches('/').to_string()).filter(|base| !base.is_empty());
        let route = Some(Arc::new(MirrorSet::new(bases.collect(), Some(0))));
        let started = Instant::now();
        let _publisher = self.core.publish_while_transferring();
        let job = self.transfer_job(game_path, route);
        let fetched = manifest::fetch_entries(game_path, &corrupt, job, Arc::new(FileProgress::transfer(&self.core)), None).await;
        let sealed = fetched.map_err(|e| repair_failure(&e))?;
        if !chunked {
            for _ in 0..total_files {
                self.tracker.increment_repaired_files();
            }
        }

        log::info!(
            "Repair complete for {}: {} of {total_files} files repaired, {:.2}GB fetched in {:.1}s",
            self.profile_id(),
            self.tracker.repaired_files(),
            peebify_transfer::progress::gib(total_bytes as f64),
            started.elapsed().as_secs_f64()
        );
        Ok(sealed)
    }

    // Returns the transfer hooks for the folder, routed through the given mirrors.
    pub(super) fn transfer_job(
        &self,
        install_dir: &Path,
        route: Option<Arc<MirrorSet>>,
    ) -> Arc<dyn peebify_transfer::JobHooks> {
        TransferJob::new(&self.core, install_dir, route).shared()
    }

    // Reports the repair done with its summary, dropping the update cache when files were fixed.
    pub(super) fn complete(&self, start_ms: i64, repaired: usize, total_validated: usize, cleaned: &Cleaned) {
        let message = completion_message(start_ms, repaired, total_validated);
        log::info!("Repair completed for {}: {message}", self.profile_id());

        if repaired > 0 {
            log::info!(
                "Clearing GameManager update cache for {} after repair completion",
                self.profile_id()
            );
            self.clear_update_cache();
        }

        let mut done = cleaned.payload();
        done["status"] = json!(status::COMPLETED);
        done["message"] = json!(message);
        self.publish(Phase::Done, done);
    }
}

// Words the repair summary: how many files were fixed and how long it took, or that all are valid.
pub(super) fn completion_message(start_ms: i64, repaired: usize, validated: usize) -> String {
    let duration = (chrono::Utc::now().timestamp_millis() - start_ms) as f64 / 1000.0;
    if repaired > 0 {
        format!(
            "Successfully repaired {repaired} files out of {validated} validated in {duration:.1}s"
        )
    } else {
        format!("All {validated} files are valid!")
    }
}

#[derive(Default)]
struct StaleRefusal(AtomicBool);

impl StaleRefusal {
    // Refuses the repair when the remote version is newer than the installed one and remembers it.
    fn check(&self, remote_version: &str, local: Option<&str>) -> Result<(), String> {
        match local {
            Some(local) if crate::backend::system::fs_util::is_version_newer(remote_version, local) => {
                log::info!(
                    "Repair stopped: version {remote_version} is available while the install is on {local}."
                );
                self.0.store(true, Ordering::Relaxed);
                Err("An update is available. Update the game first, then repair.".to_string())
            }
            _ => Ok(()),
        }
    }

    // Returns the error code for a refusal due to a pending update once, then clears it.
    fn take(&self) -> Option<&'static str> {
        self.0.swap(false, Ordering::Relaxed).then_some("repairNeedsUpdate")
    }
}

// Turns missing or mismatched file errors into advice to update the game or run a full repair.
fn repair_failure(error: &str) -> String {
    let file_of = |text: &str| -> String {
        text.split('?')
            .next()
            .unwrap_or(text)
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(text)
            .to_string()
    };
    if let Some(code) = http::permanent_client_status(error) {
        let file = error.split_whitespace().last().map(file_of).unwrap_or_default();
        return format!(
            "The download server has no usable copy of {file} (HTTP {code}). The file index is likely outdated (was the game updated?). Update the game first, or run a Full Repair."
        );
    }
    if let Some(name) = error
        .strip_prefix("The server sent a copy of ")
        .and_then(|rest| rest.strip_suffix(" that does not match its checksum. Try again later."))
    {
        return format!(
            "{} doesn't match the file index even after re-downloading. The index is likely outdated (was the game updated?). Run a Full Repair, or update the game first.",
            file_of(name)
        );
    }
    error.to_string()
}

// Looks up each file in the manifest, failing when some are no longer part of the game.
fn listed_in(manifest: &Manifest, files: &[Entry]) -> Result<Vec<Entry>, String> {
    let listed: HashMap<String, &Entry> =
        manifest.entries.iter().map(|e| (manifest_key(&e.path), e)).collect();
    let found: Vec<Entry> = files
        .iter()
        .filter_map(|f| listed.get(&manifest_key(&f.path)).map(|e| (*e).clone()))
        .collect();
    match files.len() - found.len() {
        0 => Ok(found),
        gone => Err(format!(
            "{gone} file(s) the local index lists are no longer part of the game's file list. Run a Full Repair."
        )),
    }
}

// ------------ Finalize Clean-up ------------
// Removes what a finished job leaves: dropped files, earlier leftovers, Peebify's artifacts and publisher leftovers.
// Each removal is proven safe first, unknown files are only counted, and no file's contents are ever read.

const STATE_FILES: &[&str] = &[
    INSTALL_RECORD_FILE,
    INSTALL_MARKER_FILE,
    LOCAL_INDEX_FILE,
    GAME_CONFIG_FILE,
    "steam_appid.txt",
    "GameVersion.json",
    "reverse1999_version.ini",
    "launcher.settings",
    "Version.txt",
    ".peebify-gf2.json",
    "GENERAL_DATA.bin.bak",
    "UserEngine.ini",
];
const STATE_DIRS: &[&str] = &["launcherDownloadConfig", super::engine::STAGE_DIR];
const USER_DIRS: &[&str] = &["Saved", "Persistent", "LocalStorage", "LocalCache", "ShaderCache", "D3DSCache", "Screenshots", "ScreenShot", "PhotoAlbum"];
pub(in crate::backend) const SCREENSHOT_DIRS: &[&str] = &["Screenshots", "ScreenShot", "PhotoAlbum"];
const MOD_DIRS: &[&str] = &["Mods", "~mods", "LogicMods"];
const WRITTEN_ATOMICALLY: &[&str] = &[INSTALL_RECORD_FILE, LOCAL_INDEX_FILE, GAME_CONFIG_FILE];
const PART_SUFFIX: &str = ".part";
const PART_RECORDS: &[&str] = &[".segments.json", ".id.json"];
const LOCKED_RETRY_MS: u64 = 100;
const LOCKED_RETRIES: u32 = 5;
const LOCKED_BUDGET_MS: u64 = 2000;
const LOGGED_KEPT: usize = 25;
const PROGRESS_EVERY: usize = 64;
const MASS_DROP_BYTES: u64 = 1 << 30;

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::backend) struct Cleaned {
    pub(in crate::backend) freed_bytes: u64,
    pub(in crate::backend) freed_files: u64,
    pub(in crate::backend) unknown_bytes: u64,
    pub(in crate::backend) unknown_files: u64,
    pub(in crate::backend) leftovers: Vec<RecordEntry>,
    pub(in crate::backend) planned: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::backend) enum Pick {
    #[default]
    All,
    Only(HashSet<String>),
    Preview,
}

impl Cleaned {
    // Adds the bytes and files to what the clean-up freed.
    pub(in crate::backend) fn freed(&mut self, bytes: u64, files: u64) {
        self.freed_bytes += bytes;
        self.freed_files += files;
    }

    // Hands over the leftovers and unknown-file counts for the install record, emptying the leftover list.
    pub(in crate::backend) fn tidied(&mut self) -> Tidied {
        let unknown = Unknown { files: self.unknown_files, bytes: self.unknown_bytes };
        Tidied { leftovers: std::mem::take(&mut self.leftovers), unknown }
    }

    // Returns the freed and unknown counts for the job's final progress update.
    pub(in crate::backend) fn payload(&self) -> Value {
        json!({
            "freedBytes": self.freed_bytes,
            "freedFiles": self.freed_files,
            "unknownBytes": self.unknown_bytes,
            "unknownFiles": self.unknown_files,
        })
    }
}

// Sweeps the game folder after a job and returns what it freed, or only lists it, keeping all leftovers on failure.
pub(super) async fn finalize_cleanup<P: Publisher + ?Sized>(
    job: &Arc<JobCore>,
    publisher: &P,
    cx: &Cx<'_>,
    manifest: &Manifest,
    before: Before,
    unremoved: Vec<RecordEntry>,
    repairing: bool,
    pick: Pick,
) -> Cleaned {
    let hook = publisher.leftovers(cx, manifest, &before).await;
    let installed: Vec<Box<str>> = manifest.entries.iter().chain(&manifest.listed).map(|e| e.path.clone()).collect();
    let previous = if before.record.is_empty() && !installed.is_empty() {
        log::debug!(
            "{}: nothing is recorded for the installed version ({}), so its publisher is asked what it held.",
            job.profile_id(),
            before.version.as_deref().unwrap_or("unknown")
        );
        publisher.previous_files(cx, &before).await.unwrap_or_else(|e| {
            log::warn!("{}: could not list the files of the version installed before: {e}", job.profile_id());
            Vec::new()
        })
    } else {
        Vec::new()
    };
    let ledger: Vec<RecordEntry> = unremoved.into_iter().chain(before.record.leftovers().iter().cloned()).collect();
    let held: u64 = manifest.entries.iter().chain(&manifest.listed).map(|entry| entry.size).sum();
    let sweep = Sweep {
        dir: cx.dir.to_path_buf(),
        installed,
        ceiling: held.max(MASS_DROP_BYTES),
        parts: manifest.containers.iter().flat_map(|c| c.parts.iter().map(|p| p.path.clone())).collect(),
        recorded: before.record.files().to_vec(),
        ledger: ledger.clone(),
        previous: previous.iter().map(RecordEntry::of).collect(),
        hook,
        spare_current: repairing,
        playing: crate::backend::system::http::shared_transfer().is_playing(),
        pick,
    };
    let worker = Arc::clone(job);
    let swept = host::spawn_blocking(move || {
        let report = |fraction: f64| {
            if !repairing {
                worker.report_finalizing(50.0 + 15.0 * fraction.clamp(0.0, 1.0));
            }
        };
        sweep.run(&|| worker.is_cancelled(), &report)
    })
    .await;
    swept.unwrap_or_else(|e| {
        log::warn!("{}: the clean-up did not finish: {e}", job.profile_id());
        Cleaned { leftovers: ledger, ..Cleaned::default() }
    })
}

// Reads the installed version and install record before a job changes the folder, empty if that fails.
pub(super) async fn installed_before<P: Publisher + ?Sized + 'static>(publisher: &Arc<P>, dir: &Path) -> Before {
    let (publisher, dir) = (Arc::clone(publisher), dir.to_path_buf());
    host::spawn_blocking(move || Before { version: publisher.installed_version(&dir), record: Record::load(&dir) })
        .await
        .unwrap_or_else(|_| Before { version: None, record: Record::default() })
}

// ------------ Sweep ------------
// The clean-up itself, on plain lists so it runs the same for every game: the new build, the record and its leftovers,
// what the publisher names and their folders. A preview only lists what would go; a confirmed list limits removals.
pub(super) struct Sweep {
    pub(super) dir: PathBuf,
    pub(super) installed: Vec<Box<str>>,
    pub(super) ceiling: u64,
    pub(super) parts: Vec<Box<str>>,
    pub(super) recorded: Vec<RecordEntry>,
    pub(super) ledger: Vec<RecordEntry>,
    pub(super) previous: Vec<RecordEntry>,
    pub(super) hook: Leftovers,
    pub(super) spare_current: bool,
    pub(super) playing: bool,
    pub(super) pick: Pick,
}

#[derive(Clone, Copy, PartialEq)]
enum Proof {
    Recorded,
    Listed,
    Artifact,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Removed(u64),
    Gone,
    Kept(&'static str),
    Failed(String),
}

#[derive(Default)]
struct Tally {
    files: u64,
    bytes: u64,
}

impl Tally {
    // Counts one more file of the given size.
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }
}

struct Remover<'a> {
    dir: &'a Path,
    real_dir: Option<PathBuf>,
    keep: &'a HashSet<String>,
    rules: Vec<String>,
    owned: Vec<String>,
    playing: bool,
    budget_ms: u64,
    kept_logged: usize,
    kept: u64,
    pick: &'a Pick,
    planned: Vec<(String, u64)>,
}

// Formats bytes as gigabytes with two decimals for the logs.
fn gb(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / f64::from(1u32 << 30))
}

// Tells whether the name matches any of the names, ignoring case.
fn named(names: &[&str], part: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(part))
}

// Tells whether the path is a launcher or version file, or lies in a launcher state folder.
fn is_state(key: &str) -> bool {
    let mut parts = key.rsplit('/');
    let name = parts.next().unwrap_or_default();
    named(STATE_FILES, name) || named(STATE_DIRS, name) || parts.any(|part| named(STATE_DIRS, part))
}

// Tells whether a folder on the path has one of the names, counting the last part only when whole.
fn inside(folders: &[&str], key: &str, whole: bool) -> bool {
    let mut parts = key.rsplit('/');
    if !whole {
        parts.next();
    }
    parts.any(|part| named(folders, part))
}

// Tells whether the path is a state file or sits in a saves, settings or mods folder.
fn guarded(key: &str) -> bool {
    is_state(key) || inside(USER_DIRS, key, false) || inside(MOD_DIRS, key, false)
}

// Tells whether the file must never be moved: a state file or anything in a mods folder.
pub(super) fn never_moved(key: &str) -> bool {
    is_state(key) || inside(MOD_DIRS, key, false)
}

// Tells whether the file's real name on disk matches the key exactly, not another spelling of it.
pub(super) fn spelled_as(real_dir: &Path, path: &Path, key: &str) -> bool {
    let real = std::fs::canonicalize(path).ok();
    real.as_deref().and_then(|real| real.strip_prefix(real_dir).ok()).is_some_and(|rel| manifest_key(&rel.to_string_lossy()) == key)
}

// Tells whether the entry is a symbolic link or another reparse point.
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

// Tells whether a folder between the game folder and the path is a link, true when outside it.
pub(super) fn behind_link(dir: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(dir) else {
        return true;
    };
    let mut at = dir.to_path_buf();
    let mut parts: Vec<_> = rel.components().collect();
    parts.pop();
    for part in parts {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            _ => return true,
        }
    }
    false
}

// Returns how many names link to the file, without following a link at the path itself.
fn link_count(path: &Path) -> std::io::Result<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_ALL: u32 = 7;
    const BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT: u32 = 0x0220_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

// Returns the folder part of a relative path, empty for a file at the top.
fn folder_of(rel: &str) -> String {
    let normal = rel.replace('\\', "/");
    let parts: Vec<&str> = normal.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    parts[..parts.len().saturating_sub(1)].join("/")
}

// Returns the file name a download artifact belongs to, or nothing when the name is not an artifact.
fn artifact_stem(name: &str) -> Option<&str> {
    let suffixes = PART_ARTIFACT_SUFFIXES.iter().chain(std::iter::once(&PENDING_SUFFIX));
    let stem = suffixes.filter_map(|suffix| name.strip_suffix(suffix)).find(|stem| !stem.is_empty());
    stem.or_else(|| name.strip_suffix(".tmp").filter(|stem| named(WRITTEN_ATOMICALLY, stem)))
}

// Tells whether an artifact may go: a bare part file needs a known file or a Peebify sidecar beside it.
fn part_proven(name: &str, stem: &str, known: bool, beside: impl Fn(&str) -> bool) -> bool {
    let bare_part = name.ends_with(PART_SUFFIX) && artifact_stem(stem).is_none();
    !bare_part || known || PART_RECORDS.iter().any(|record| beside(&format!("{name}{record}")))
}

impl Remover<'_> {
    // Tells whether the publisher says to keep the path or a folder holding it.
    fn ruled(&self, key: &str) -> bool {
        self.rules.iter().any(|rule| key == rule || key.strip_prefix(rule.as_str()).is_some_and(|rest| rest.starts_with('/')))
    }

    // Tells whether a sized, non-artifact file lies in a user folder the publisher says it owns.
    fn owns(&self, key: &str, proof: Proof, sized: bool) -> bool {
        let under = |rule: &String| key.strip_prefix(rule.as_str()).is_some_and(|rest| rest.starts_with('/'));
        sized && proof != Proof::Artifact && self.owned.iter().any(under)
    }

    // Returns why the file must be kept, or nothing when the rules allow removing it.
    fn refusal(&self, key: &str, proof: Proof, sized: bool, stamped: bool) -> Option<&'static str> {
        if key.is_empty() {
            return Some("it names no file");
        }
        if self.keep.contains(key) {
            return Some("the new build lists it");
        }
        if self.ruled(key) {
            return Some("the game keeps it");
        }
        if is_state(key) {
            return Some("it is a launcher or version file");
        }
        if inside(MOD_DIRS, key, false) {
            return Some("it sits in a mods folder");
        }
        if inside(USER_DIRS, key, false) && !(proof == Proof::Recorded && stamped) && !self.owns(key, proof, sized) {
            return Some("it sits in a folder of saves or settings");
        }
        None
    }

    // Tells whether the path's real spelling under the game folder matches the key.
    fn spelled(&self, path: &Path, key: &str) -> bool {
        self.real_dir.as_deref().is_some_and(|real_dir| spelled_as(real_dir, path, key))
    }

    // Removes a file if it is proven safe and logs the first few it keeps and why.
    fn remove(&mut self, rel: &str, size: Option<u64>, mtime: Option<u64>, proof: Proof) -> Outcome {
        let outcome = self.try_remove(rel, size, mtime, proof);
        if let Outcome::Kept(why) = &outcome {
            self.kept += 1;
            if proof != Proof::Artifact && self.kept_logged < LOGGED_KEPT {
                self.kept_logged += 1;
                log::info!("Clean-up kept {rel}: {why}.");
            }
        }
        outcome
    }

    // Removes the file only when it passes every check of name, place, size, time, spelling and links.
    fn try_remove(&mut self, rel: &str, size: Option<u64>, mtime: Option<u64>, proof: Proof) -> Outcome {
        let key = manifest_key(rel);
        if let Some(why) = self.refusal(&key, proof, size.is_some(), mtime.is_some()) {
            return Outcome::Kept(why);
        }
        let Ok(path) = safe_join(self.dir, rel) else {
            return Outcome::Kept("its path does not stay inside the game folder");
        };
        if behind_link(self.dir, &path) {
            return Outcome::Kept("it sits behind a link");
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Outcome::Gone,
            Err(e) => return Outcome::Failed(fmt_io("could not be read", &e)),
        };
        if !meta.is_file() || is_link(&meta) {
            return Outcome::Kept("it is not a plain file");
        }
        if size.is_some_and(|size| size != meta.len()) {
            return Outcome::Kept("its size changed since it was installed");
        }
        if mtime.is_some_and(|mtime| modified_nanos(&meta) != Some(mtime)) {
            return Outcome::Kept("it was modified since it was installed");
        }
        if !self.spelled(&path, &key) {
            return Outcome::Kept("its name is another spelling of a file's real name");
        }
        match link_count(&path) {
            Ok(1) => {}
            Ok(_) => return Outcome::Kept("another name links to it"),
            Err(e) => return Outcome::Failed(fmt_io("could not be opened", &e)),
        }
        match self.pick {
            Pick::Only(confirmed) if !confirmed.contains(&key) => return Outcome::Kept("it was not in the confirmed list"),
            Pick::Preview => {
                self.planned.push((rel.replace('\\', "/"), meta.len()));
                return Outcome::Removed(meta.len());
            }
            Pick::All | Pick::Only(_) => {}
        }
        match self.delete(&path, &meta) {
            Ok(()) => {
                remove_empty_parents(&path, self.dir);
                Outcome::Removed(meta.len())
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    // Deletes the file, clearing read-only and retrying briefly while locked unless a game runs.
    fn delete(&mut self, path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
        let read_only = |on: bool| {
            let mut perms = meta.permissions();
            perms.set_readonly(on);
            std::fs::set_permissions(path, perms).is_ok()
        };
        let (mut cleared, mut retries) = (false, 0u32);
        loop {
            let e = match std::fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => e,
            };
            let code = e.raw_os_error();
            if code == Some(5) && !cleared && meta.permissions().readonly() && read_only(false) {
                cleared = true;
                continue;
            }
            let locked = matches!(code, Some(32) | Some(33));
            if !locked || self.playing || retries >= LOCKED_RETRIES || self.budget_ms < LOCKED_RETRY_MS {
                if cleared {
                    read_only(true);
                }
                return Err(fmt_io("could not be removed", &e));
            }
            retries += 1;
            self.budget_ms -= LOCKED_RETRY_MS;
            std::thread::sleep(std::time::Duration::from_millis(LOCKED_RETRY_MS));
        }
    }

    // Removes a whole folder the publisher names, unless any file inside must be kept.
    fn remove_tree(&mut self, rel: &str) -> Option<Tally> {
        let key = manifest_key(rel);
        let holds_current = self.keep.iter().any(|kept| kept.strip_prefix(key.as_str()).is_some_and(|rest| rest.starts_with('/')));
        let user_folder = inside(USER_DIRS, &key, true) || inside(MOD_DIRS, &key, true);
        let refused = key.is_empty() || holds_current || self.ruled(&key) || is_state(&key) || user_folder;
        let path = safe_join(self.dir, rel).ok().filter(|_| !refused)?;
        let plain = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta));
        if behind_link(self.dir, &path) || !plain || !self.spelled(&path, &key) {
            return None;
        }
        let mut held = Tally::default();
        let mut listed = Vec::new();
        for (file, len) in crate::backend::system::fs_util::list_files(&path) {
            let inner_rel = file.strip_prefix(self.dir).map(|rel| rel.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            let inner = manifest_key(&inner_rel);
            let unconfirmed = matches!(self.pick, Pick::Only(confirmed) if !confirmed.contains(&inner));
            if inner.is_empty() || guarded(&inner) || self.ruled(&inner) || unconfirmed {
                log::info!("Clean-up kept the folder {rel}: it holds {}.", file.display());
                return None;
            }
            held.add(len);
            listed.push((inner_rel, len));
        }
        if *self.pick == Pick::Preview {
            self.planned.extend(listed);
            return Some(held);
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {
                remove_empty_parents(&path, self.dir);
                Some(held)
            }
            Err(e) => {
                log::warn!("Clean-up could not remove the folder {rel}: {e}");
                None
            }
        }
    }
}

impl Sweep {
    // Runs the clean-up over the folder and returns what it freed, what is left and the unknown files.
    pub(super) fn run(self, cancelled: &dyn Fn() -> bool, progress: &dyn Fn(f64)) -> Cleaned {
        let key_of = |rel: &Box<str>| manifest_key(rel);
        let prune = !self.installed.is_empty();
        let keep: HashSet<String> = self.installed.iter().chain(&self.parts).map(key_of).collect();
        let mut remover = Remover {
            dir: &self.dir,
            real_dir: std::fs::canonicalize(&self.dir).ok(),
            keep: &keep,
            rules: self.hook.keep.iter().map(key_of).filter(|rule| !rule.is_empty()).collect(),
            owned: self.hook.owned.iter().map(key_of).filter(|rule| inside(USER_DIRS, rule, false)).collect(),
            playing: self.playing,
            budget_ms: LOCKED_BUDGET_MS,
            kept_logged: 0,
            kept: 0,
            pick: &self.pick,
            planned: Vec::new(),
        };
        let mut cleaned = Cleaned::default();
        if !prune {
            cleaned.leftovers = self.ledger.clone();
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut dropped: Vec<&RecordEntry> = [&self.ledger, &self.recorded, &self.previous]
            .into_iter()
            .flatten()
            .filter(|_| prune)
            .filter(|file| {
                let key = manifest_key(&file.path);
                !keep.contains(&key) && seen.insert(key)
            })
            .collect();
        let waited: HashSet<String> = self.ledger.iter().map(|file| manifest_key(&file.path)).collect();
        let fresh = |file: &&RecordEntry| !waited.contains(&manifest_key(&file.path));
        let on_disk = |file: &RecordEntry| {
            let meta = safe_join(&self.dir, &file.path).ok().and_then(|path| std::fs::symlink_metadata(path).ok());
            meta.is_some_and(|meta| meta.is_file() && meta.len() == file.size)
        };
        let at_stake: u64 = dropped.iter().filter(|file| fresh(file) && on_disk(file)).map(|file| file.size).sum();
        if at_stake > self.ceiling {
            log::warn!(
                "Clean-up kept {} file(s) the new file list no longer names, {}: that is more than the new build holds, so the list is not believed.",
                dropped.iter().filter(|file| fresh(file)).count(),
                gb(at_stake)
            );
            dropped.retain(|file| !fresh(file));
        }
        let mut folders: BTreeMap<String, String> = BTreeMap::from([(String::new(), String::new())]);
        let mut known: HashSet<String> = HashSet::new();
        let listed = self.hook.files.iter().map(|file| &*file.path);
        let covered = self.installed.iter().chain(&self.parts).map(|path| &**path);
        let lists = [&self.ledger, &self.recorded, &self.previous].into_iter().flatten().map(|file| file.path.as_str());
        for rel in covered.chain(lists).chain(listed) {
            let folder = folder_of(rel);
            folders.entry(manifest_key(&folder)).or_insert(folder);
            known.insert(manifest_key(rel));
        }
        let total = (dropped.len() + self.hook.files.len() + self.hook.dirs.len() + folders.len()).max(1);
        let mut done = 0usize;
        let step = |done: &mut usize| {
            *done += 1;
            if *done % PROGRESS_EVERY == 0 {
                progress(*done as f64 / total as f64);
            }
        };

        let mut pruned = Tally::default();
        for file in dropped {
            if cancelled() {
                cleaned.leftovers.push(file.clone());
                continue;
            }
            match remover.remove(&file.path, Some(file.size), file.mtime, Proof::Recorded) {
                Outcome::Removed(bytes) => pruned.add(bytes),
                Outcome::Failed(why) => {
                    log::warn!("Clean-up: {} {why}, so the next update tries again.", file.path);
                    cleaned.leftovers.push(file.clone());
                }
                Outcome::Gone | Outcome::Kept(_) => {}
            }
            step(&mut done);
        }
        let changed = remover.kept;

        let (mut told, mut told_dirs) = (Tally::default(), 0u64);
        for file in &self.hook.files {
            if cancelled() {
                break;
            }
            match remover.remove(&file.path, file.size, None, Proof::Listed) {
                Outcome::Removed(bytes) => told.add(bytes),
                Outcome::Failed(why) => log::warn!("Clean-up: {} {why}.", file.path),
                Outcome::Gone | Outcome::Kept(_) => {}
            }
            step(&mut done);
        }
        for rel in &self.hook.dirs {
            if cancelled() {
                break;
            }
            if let Some(held) = remover.remove_tree(rel) {
                told.files += held.files;
                told.bytes += held.bytes;
                told_dirs += 1;
            }
            step(&mut done);
        }

        let waiting_keys: HashSet<String> = cleaned.leftovers.iter().map(|file| manifest_key(&file.path)).collect();
        let game_folders: HashSet<String> = self.installed.iter().map(|path| manifest_key(&folder_of(path))).collect();
        let (mut artifacts, mut unknown) = (Tally::default(), Tally::default());
        for (folder_key, folder) in &folders {
            if cancelled() {
                break;
            }
            step(&mut done);
            let probe = if folder.is_empty() { Ok(self.dir.join("_")) } else { safe_join(&self.dir, &format!("{folder}/_")) };
            let Some(probe) = probe.ok().filter(|probe| !behind_link(&self.dir, probe)) else {
                continue;
            };
            if is_state(folder_key) || inside(USER_DIRS, folder_key, true) || inside(MOD_DIRS, folder_key, true) || remover.ruled(folder_key) {
                continue;
            }
            let Some(entries) = probe.parent().and_then(|path| std::fs::read_dir(path).ok()) else {
                continue;
            };
            let files: Vec<(String, u64)> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .filter_map(|entry| Some((entry.file_name().to_str()?.to_string(), entry.metadata().ok()?.len())))
                .collect();
            let names: HashSet<String> = files.iter().map(|(name, _)| name.to_lowercase()).collect();
            let within = |name: &str| if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
            for (name, len) in &files {
                let rel = within(name);
                let key = manifest_key(&rel);
                if keep.contains(&key) {
                    continue;
                }
                let Some(stem) = artifact_stem(name) else {
                    let counted = game_folders.contains(folder_key)
                        && !waiting_keys.contains(&key)
                        && !is_state(&key)
                        && !remover.ruled(&key);
                    if counted {
                        unknown.add(*len);
                    }
                    continue;
                };
                let stem_key = manifest_key(&within(stem));
                if self.spare_current && keep.contains(&stem_key) {
                    continue;
                }
                if !part_proven(name, stem, known.contains(&stem_key), |sidecar| names.contains(&sidecar.to_lowercase())) {
                    continue;
                }
                if let Outcome::Removed(bytes) = remover.remove(&rel, None, None, Proof::Artifact) {
                    artifacts.add(bytes);
                }
            }
        }
        progress(1.0);

        cleaned.freed(pruned.bytes + told.bytes + artifacts.bytes, pruned.files + told.files + artifacts.files);
        (cleaned.unknown_bytes, cleaned.unknown_files) = (unknown.bytes, unknown.files);
        cleaned.planned = std::mem::take(&mut remover.planned);
        if self.pick == Pick::Preview {
            log::info!("Clean-up preview found {} file(s) to remove, {}.", cleaned.planned.len(), gb(cleaned.freed_bytes));
            return cleaned;
        }
        if pruned.files > 0 {
            log::info!("Clean-up removed {} file(s) the new version no longer ships, {}.", pruned.files, gb(pruned.bytes));
        }
        if changed > 0 {
            log::info!("Clean-up kept {changed} dropped file(s) it could not prove safe to remove.");
        }
        if !cleaned.leftovers.is_empty() {
            log::info!("Clean-up left {} file(s) for the next update to remove.", cleaned.leftovers.len());
        }
        if told.files > 0 || told_dirs > 0 {
            log::info!(
                "Clean-up removed {} file(s) and {told_dirs} folder(s) the game's updates left behind, {}.",
                told.files,
                gb(told.bytes)
            );
        }
        if artifacts.files > 0 {
            log::info!("Clean-up removed {} unfinished download file(s), {}.", artifacts.files, gb(artifacts.bytes));
        }
        if unknown.files > 0 {
            log::info!("Clean-up found {} unknown file(s) among the game's files, {}; they are kept.", unknown.files, gb(unknown.bytes));
        }
        cleaned
    }
}

// Removes an old file a patch replaced, giving it back as a leftover when the removal failed.
pub(super) fn remove_base(dir: &Path, base: &RecordEntry, keep: &HashSet<String>, playing: bool) -> Result<u64, Option<RecordEntry>> {
    let mut remover = Remover {
        dir,
        real_dir: std::fs::canonicalize(dir).ok(),
        keep,
        rules: Vec::new(),
        owned: Vec::new(),
        playing,
        budget_ms: LOCKED_RETRY_MS * u64::from(LOCKED_RETRIES),
        kept_logged: 0,
        kept: 0,
        pick: &Pick::All,
        planned: Vec::new(),
    };
    match remover.remove(&base.path, Some(base.size), base.mtime, Proof::Recorded) {
        Outcome::Removed(bytes) => Ok(bytes),
        Outcome::Failed(why) => {
            log::warn!("{} {why}, so the clean-up tries again.", base.path);
            Err(Some(base.clone()))
        }
        Outcome::Gone | Outcome::Kept(_) => Err(None),
    }
}

// ------------ Start-up Sweep ------------
// The start-up sweep may take a Peebify artifact, or a bare part file the record or a sidecar proves.
// Never one in a saves, mods or launcher folder, behind a link, or that is a link itself.

// Tells whether a file found by the start-up sweep is a download artifact that is safe to remove.
pub(in crate::backend) fn stray_artifact(dir: &Path, path: &Path, recorded: &HashSet<String>) -> bool {
    let (Some(name), Ok(rel)) = (path.file_name().and_then(|name| name.to_str()), path.strip_prefix(dir)) else {
        return false;
    };
    let Some(stem) = artifact_stem(name) else {
        return false;
    };
    let key = manifest_key(&rel.to_string_lossy());
    if key.is_empty() || guarded(&key) || behind_link(dir, path) {
        return false;
    }
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_link(&meta)) {
        return false;
    }
    let folder = folder_of(&key);
    let stem_key = if folder.is_empty() { manifest_key(stem) } else { manifest_key(&format!("{folder}/{stem}")) };
    part_proven(name, stem, recorded.contains(&stem_key), |sidecar| path.with_file_name(sidecar).is_file())
}

// ------------ Clean-up Job ------------
// Runs the Finalizing clean-up as a job of its own, from the publisher's file list and the earlier install record.
// A file list for another version than the one installed is refused, so nothing the installed build uses is taken.

pub(in crate::backend) const CLEANUP_KIND: &str = "cleanup";

type Refusal = (String, Option<&'static str>);

// Returns a queue update in the given phase, marked as a clean-up.
fn cleanup_update(phase: Phase) -> Update {
    Update::new(phase).kind(CLEANUP_KIND)
}

// Runs the clean-up job for the game folder, limited to the confirmed files when given, refusing if one already runs.
pub(in crate::backend) async fn clean_up(job: &Arc<JobCore>, game_path: &Path, confirmed: Option<HashSet<String>>) -> Value {
    let Some(_power) = job.begin() else {
        let error = "A clean-up is already running.";
        job.publish(cleanup_update(Phase::Error), json!({ "status": status::ERROR, "error": error }));
        return crate::backend::err_response(error);
    };
    let publisher = manifest::publisher(job.profile());
    let pick = confirmed.map_or(Pick::All, Pick::Only);
    let reply = match clean_files(job, &publisher, game_path, pick).await {
        Ok(cleaned) => {
            let mut done = cleaned.payload();
            done["status"] = json!(status::COMPLETED);
            done["percentage"] = json!(100);
            job.publish(cleanup_update(Phase::Done), done);
            crate::backend::ok_with(cleaned.payload())
        }
        Err((error, code)) => job.fail(&error, code),
    };
    job.end();
    reply
}

// Lists what a clean-up of the folder would remove, each file with its size, and removes nothing.
pub(in crate::backend) async fn preview_clean_up(job: &Arc<JobCore>, game_path: &Path) -> Value {
    let publisher = manifest::publisher(job.profile());
    match clean_files(job, &publisher, game_path, Pick::Preview).await {
        Ok(mut cleaned) => {
            cleaned.planned.sort();
            let bytes: u64 = cleaned.planned.iter().map(|(_, size)| size).sum();
            let files: Vec<Value> = cleaned.planned.iter().map(|(path, size)| json!({ "path": path, "size": size })).collect();
            crate::backend::ok_with(json!({ "count": files.len(), "bytes": bytes, "files": files }))
        }
        Err((error, code)) => {
            let mut refused = crate::backend::err_response(error);
            refused["code"] = json!(code);
            refused
        }
    }
}

// Fetches the file list, refuses a different version, then sweeps the folder and saves what is left, or only lists it.
pub(super) async fn clean_files<P: Publisher + ?Sized + 'static>(
    job: &Arc<JobCore>,
    publisher: &Arc<P>,
    dir: &Path,
    pick: Pick,
) -> Result<Cleaned, Refusal> {
    let preview = pick == Pick::Preview;
    if !preview {
        job.publish(cleanup_update(Phase::Downloading), json!({ "status": status::FETCHING_REPAIR_CONFIG, "percentage": 0 }));
    }
    let cx = Cx { app: &job.app, profile: job.profile(), dir, purpose: JobKind::Repair, job: TransferJob::new(job, dir, None).shared() };
    let fetched = job.cancellable(publisher.manifest(&cx)).await.map_err(|e| (e, None))?;
    let before = installed_before(publisher, dir).await;
    if let Some(refused) = other_build(&fetched.version, &before) {
        log::info!("{}: clean-up refused: {}", job.profile_id(), refused.0);
        return Err(refused);
    }
    if job.is_cancelled() {
        return Err(("Clean-up aborted".to_string(), None));
    }
    if preview {
        return Ok(finalize_cleanup(job, publisher.as_ref(), &cx, &fetched, before, Vec::new(), true, pick).await);
    }
    job.publish(cleanup_update(Phase::Finalizing), json!({ "status": status::CLEANING_UP, "percentage": 0 }));
    let cleaned = finalize_cleanup(job, publisher.as_ref(), &cx, &fetched, before, Vec::new(), true, pick).await;
    validator::keep_tidied(dir, cleaned.clone().tidied()).await;
    if job.is_cancelled() {
        return Err(("Clean-up aborted".to_string(), None));
    }
    log::info!(
        "{}: clean-up freed {} file(s), {} bytes; {} unknown file(s) kept.",
        job.profile_id(),
        cleaned.freed_files,
        cleaned.freed_bytes,
        cleaned.unknown_files
    );
    Ok(cleaned)
}

// Returns why the clean-up must not run when the file list is for another version, or nothing.
fn other_build(listed: &str, before: &Before) -> Option<Refusal> {
    let recorded = Some(before.record.version.as_str()).filter(|version| !version.trim().is_empty());
    let installed = before.version.as_deref().or(recorded).map(str::trim).filter(|version| !version.is_empty())?;
    let listed = listed.trim();
    if listed.is_empty() || same_version(listed, installed) {
        return None;
    }
    if is_version_newer(listed, installed) {
        return Some(("An update is available. Update the game first, then clean up.".to_string(), Some("repairNeedsUpdate")));
    }
    Some((format!("The game's file list is for version {listed}, but {installed} is installed, so nothing was removed."), None))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use futures::future::BoxFuture;
    use parking_lot::Mutex;

    use crate::backend::downloads::install::Preview;
    use crate::backend::downloads::manifest::{Entry, Hash, Manifest};
    use crate::backend::downloads::validator::Record;
    use crate::backend::library::game_profiles;
    use crate::backend::system::fs_util::TempDir;
    use crate::backend::system::host::App;

    use super::*;

    // ------------ Repair Tests ------------

    #[test]
    fn index_mismatches_read_as_repair_advice() {
        let missing = repair_failure("HTTP Error: 404 for URL https://cdn.example.com/game/Client/pakchunk1.pak?sign=x");
        assert!(missing.starts_with("The download server has no usable copy of pakchunk1.pak (HTTP 404)."), "{missing}");
        let stale = repair_failure(
            "The server sent a copy of Client/Content/a.pak that does not match its checksum. Try again later.",
        );
        assert!(stale.starts_with("a.pak doesn't match the file index"), "{stale}");
        assert_eq!(repair_failure("Repair aborted"), "Repair aborted");
    }

    #[test]
    fn a_repair_stopped_for_an_update_fails_with_its_code() {
        let stale = StaleRefusal::default();
        let refused = stale.check("1.2.0", Some("1.1.0")).map_err(|e| format!("Repair failed: {e}"));
        assert!(refused.is_err());
        assert_eq!(stale.take(), Some("repairNeedsUpdate"));
        assert_eq!(stale.take(), None);
        assert!(stale.check("1.1.0", Some("1.1.0")).is_ok());
        assert!(stale.check("1.2.0", None).is_ok());
        assert_eq!(stale.take(), None);
    }

    #[test]
    fn a_quick_repair_fetches_recorded_files_from_the_manifest() {
        use crate::backend::downloads::manifest::Hash;
        let manifest = Manifest {
            version: "1.0".to_string(),
            entries: vec![Entry::new("Client/A.pak", 4, Hash::None, "https://cdn.example/Client/A.pak")],
            ..Manifest::default()
        };
        let recorded = |path: &str| Entry::new(path, 4, Hash::None, "");
        let found = listed_in(&manifest, &[recorded("client\\a.pak")]).unwrap();
        assert_eq!(found[0].url(), "https://cdn.example/Client/A.pak");
        let gone = listed_in(&manifest, &[recorded("client/a.pak"), recorded("old.pak")]).unwrap_err();
        assert!(gone.starts_with("1 file(s)"), "{gone}");
    }

    // ------------ Clean-up Job Tests ------------
    // A scripted publisher on a temp folder: dropped recorded files go, unrecorded ones stay and are counted, a locked
    // one waits in the ledger, and an offline or newer file list removes nothing.

    struct Scripted {
        listed: Mutex<Option<Result<Manifest, String>>>,
        installed: Option<String>,
    }

    impl Scripted {
        fn new(listed: Result<Manifest, String>, installed: &str) -> Arc<Self> {
            Arc::new(Self { listed: Mutex::new(Some(listed)), installed: Some(installed.to_string()) })
        }
    }

    impl Publisher for Scripted {
        fn manifest<'a>(&'a self, _cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
            let listed = self.listed.lock().take().unwrap_or_else(|| Err("asked twice".to_string()));
            Box::pin(async move { listed })
        }

        fn latest<'a>(&'a self, _profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
            Box::pin(async { Err("unused".to_string()) })
        }

        fn preview<'a>(&'a self, _profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
            Box::pin(async { Err("unused".to_string()) })
        }

        fn installed_version(&self, _dir: &Path) -> Option<String> {
            self.installed.clone()
        }
    }

    fn build(version: &str, files: &[(&str, u64)]) -> Manifest {
        let entries = files.iter().map(|(path, size)| Entry::new(*path, *size, Hash::None, "")).collect();
        Manifest { version: version.to_string(), entries, ..Manifest::default() }
    }

    fn installed(dir: &TempDir, version: &str, files: &[(&str, &[u8])]) {
        let entries: Vec<Entry> = files
            .iter()
            .map(|(path, data)| {
                dir.write(path, data);
                Entry::new(*path, data.len() as u64, Hash::None, "")
            })
            .collect();
        Record::of(dir.path(), version, &entries).save(dir.path()).unwrap();
    }

    fn job() -> Arc<JobCore> {
        JobCore::new(App::new(), JobKind::Cleanup, game_profiles::profile("zzz"))
    }

    #[tokio::test]
    async fn files_the_record_lists_that_the_file_list_dropped_go_and_unrecorded_ones_stay_counted() {
        let dir = TempDir::new("tidy-dropped");
        installed(&dir, "1.0", &[("Game/a.pak", b"data"), ("Game/old.pak", b"dropped")]);
        let stranger = dir.write("Game/mine.pak", b"stranger");
        let publisher = Scripted::new(Ok(build("1.0", &[("Game/a.pak", 4)])), "1.0");

        let cleaned = clean_files(&job(), &publisher, dir.path(), Pick::All).await.unwrap();

        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (1, 7));
        assert_eq!((cleaned.unknown_files, cleaned.unknown_bytes), (1, 8));
        assert!(!dir.path().join("Game/old.pak").exists());
        assert!(dir.path().join("Game/a.pak").is_file(), "a file of the current build was removed");
        assert!(stranger.is_file(), "a file the record does not list was removed");
        let record = Record::load(dir.path());
        assert_eq!(record.unknown().map(|unknown| (unknown.files, unknown.bytes)), Some((1, 8)));
        assert_eq!(cleaned.payload(), json!({ "freedBytes": 7, "freedFiles": 1, "unknownBytes": 8, "unknownFiles": 1 }));
    }

    #[tokio::test]
    async fn a_locked_dropped_file_is_kept_in_the_ledger_for_the_next_job() {
        let dir = TempDir::new("tidy-locked");
        installed(&dir, "1.0", &[("Game/a.pak", b"data"), ("Game/in-use.pak", b"locked")]);
        let locked = dir.path().join("Game/in-use.pak");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();
        let publisher = Scripted::new(Ok(build("1.0", &[("Game/a.pak", 4)])), "1.0");

        let cleaned = clean_files(&job(), &publisher, dir.path(), Pick::All).await.unwrap();
        drop(held);

        assert_eq!(cleaned.freed_files, 0);
        assert!(locked.is_file());
        let ledger: Vec<String> = Record::load(dir.path()).leftovers().iter().map(|file| file.path.clone()).collect();
        assert_eq!(ledger, ["Game/in-use.pak"]);
    }

    #[tokio::test]
    async fn an_offline_file_list_fails_and_removes_nothing() {
        let dir = TempDir::new("tidy-offline");
        installed(&dir, "1.0", &[("Game/a.pak", b"data"), ("Game/old.pak", b"dropped")]);
        let publisher = Scripted::new(Err("Request error: connection refused".to_string()), "1.0");

        let failed = clean_files(&job(), &publisher, dir.path(), Pick::All).await;

        assert_eq!(failed.map(|_| ()), Err(("Request error: connection refused".to_string(), None)));
        assert!(dir.path().join("Game/old.pak").is_file() && dir.path().join("Game/a.pak").is_file());
    }

    #[tokio::test]
    async fn a_file_list_for_another_version_removes_nothing() {
        let dir = TempDir::new("tidy-other-build");
        installed(&dir, "1.0", &[("Game/a.pak", b"data"), ("Game/old.pak", b"dropped")]);
        let newer = Scripted::new(Ok(build("1.1", &[("Game/a.pak", 4)])), "1.0");

        let refused = clean_files(&job(), &newer, dir.path(), Pick::All).await.map(|_| ());
        assert_eq!(refused, Err(("An update is available. Update the game first, then clean up.".to_string(), Some("repairNeedsUpdate"))));
        let older = Scripted::new(Ok(build("0.9", &[("Game/a.pak", 4)])), "1.0");
        assert!(clean_files(&job(), &older, dir.path(), Pick::All).await.is_err());
        assert!(dir.path().join("Game/old.pak").is_file());
        let same = Scripted::new(Ok(build("1.0.0", &[("Game/a.pak", 4)])), "1.0");
        assert_eq!(clean_files(&job(), &same, dir.path(), Pick::All).await.map(|cleaned| cleaned.freed_files), Ok(1));
    }
}

#[cfg(test)]
mod cleanup_tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    use crate::backend::downloads::manifest::Leftover;
    use crate::backend::downloads::validator::on_disk_stamp;
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Clean-up Tests ------------
    // What the clean-up removes and, above all, what it must leave alone: changed, linked, locked and unrecorded files,
    // anything outside the game folder or behind a link, saves, mods, launcher files, folders the game does not own.

    fn stamped(dir: &TempDir, path: &str) -> RecordEntry {
        let (size, mtime) = on_disk_stamp(dir.path(), path).unwrap();
        RecordEntry { path: path.to_string(), size, hash: String::new(), mtime: Some(mtime) }
    }

    fn sized(path: &str, size: u64) -> RecordEntry {
        RecordEntry { path: path.to_string(), size, hash: String::new(), mtime: None }
    }

    fn sweep(dir: &TempDir, installed: &[&str]) -> Sweep {
        Sweep {
            dir: dir.0.clone(),
            installed: installed.iter().map(|path| (*path).into()).collect(),
            ceiling: u64::MAX,
            parts: Vec::new(),
            recorded: Vec::new(),
            ledger: Vec::new(),
            previous: Vec::new(),
            hook: Leftovers::default(),
            spare_current: false,
            playing: true,
            pick: Pick::All,
        }
    }

    fn run(sweep: Sweep) -> Cleaned {
        sweep.run(&|| false, &|_| {})
    }

    fn junction(link: &Path, target: &Path) {
        let made =
            std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    }

    #[test]
    fn a_file_the_new_build_dropped_is_removed_with_the_folder_it_emptied() {
        let dir = TempDir::new("clean-dropped");
        let kept = dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
        let dropped = dir.write("Client/Content/Old/pakchunk73.pak", b"dropped");
        let recorded = vec![
            stamped(&dir, "Client/Content/Paks/pakchunk0.pak"),
            stamped(&dir, "Client/Content/Old/pakchunk73.pak"),
        ];

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/Content/Paks/pakchunk0.pak"]) });

        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (1, 7));
        assert!(!dropped.exists() && !dir.path().join("Client/Content/Old").exists(), "the emptied folder goes too");
        assert!(kept.is_file() && cleaned.leftovers.is_empty());
        assert_eq!(cleaned.payload()["freedBytes"], 7);
    }

    #[test]
    fn a_preview_lists_what_would_go_and_a_confirmed_list_removes_only_what_it_names() {
        let dir = TempDir::new("clean-preview");
        dir.write("Game/keep.pak", b"data");
        let first = dir.write("Game/old/a.pak", b"aa");
        let second = dir.write("Game/old/b.pak", b"bbb");
        let recorded =
            vec![stamped(&dir, "Game/keep.pak"), stamped(&dir, "Game/old/a.pak"), stamped(&dir, "Game/old/b.pak")];

        let preview = run(Sweep { recorded: recorded.clone(), pick: Pick::Preview, ..sweep(&dir, &["Game/keep.pak"]) });
        let mut planned = preview.planned.clone();
        planned.sort();
        assert_eq!(planned, [("Game/old/a.pak".to_string(), 2), ("Game/old/b.pak".to_string(), 3)]);
        assert_eq!((preview.freed_files, preview.freed_bytes), (2, 5));
        assert!(first.is_file() && second.is_file(), "a preview removed a file");

        let confirmed = Pick::Only(["game/old/a.pak".to_string()].into_iter().collect());
        let cleaned = run(Sweep { recorded, pick: confirmed, ..sweep(&dir, &["Game/keep.pak"]) });
        assert_eq!(cleaned.freed_files, 1);
        assert!(!first.exists() && second.is_file(), "a file outside the confirmed list was removed");
    }

    #[test]
    fn a_file_never_recorded_is_never_touched_and_only_counted_among_the_games_files() {
        let dir = TempDir::new("clean-unrecorded");
        dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
        let stranger = dir.write("Client/Content/Paks/pakchunk9_old.pak", b"stranger");
        let elsewhere = dir.write("ReShade/preset.ini", b"mine");
        let recorded = vec![stamped(&dir, "Client/Content/Paks/pakchunk0.pak")];

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/Content/Paks/pakchunk0.pak"]) });

        assert_eq!((cleaned.freed_files, cleaned.unknown_files, cleaned.unknown_bytes), (0, 1, 8));
        assert!(stranger.is_file() && elsewhere.is_file(), "an unrecorded file was deleted");
    }

    #[test]
    fn a_recorded_file_that_changed_since_it_was_installed_is_kept() {
        let dir = TempDir::new("clean-changed");
        dir.write("Game/keep.pak", b"data");
        let resized = dir.write("Game/resized.pak", b"data");
        let touched = dir.write("Game/touched.pak", b"data");
        let recorded = vec![stamped(&dir, "Game/resized.pak"), stamped(&dir, "Game/touched.pak")];
        std::fs::write(&resized, b"grown since install").unwrap();
        std::fs::write(&touched, b"DATA").unwrap();
        let later = std::fs::metadata(&touched).unwrap().modified().unwrap() + Duration::from_secs(5);
        std::fs::OpenOptions::new().write(true).open(&touched).unwrap().set_modified(later).unwrap();

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 0);
        assert!(resized.is_file(), "a file of another size was deleted");
        assert!(touched.is_file(), "a file of the same size but modified later was deleted");
        assert!(cleaned.leftovers.is_empty(), "a changed file is not tried again");
        assert_eq!(cleaned.unknown_files, 2, "what stays behind is reported");
    }

    #[test]
    fn an_unknown_file_list_prunes_nothing_and_keeps_the_leftovers_for_later() {
        let dir = TempDir::new("clean-no-list");
        let file = dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
        let waiting = dir.write("Client/old.pak", b"old");
        let recorded = vec![stamped(&dir, "Client/Content/Paks/pakchunk0.pak")];
        let ledger = vec![stamped(&dir, "Client/old.pak")];

        let cleaned =
            run(Sweep { recorded, ledger: ledger.clone(), parts: vec!["game.zip.001".into()], ..sweep(&dir, &[]) });

        assert!(file.is_file() && waiting.is_file(), "an empty file list must not wipe the install");
        assert_eq!((cleaned.freed_files, cleaned.unknown_files), (0, 0));
        assert_eq!(cleaned.leftovers, ledger);
    }

    #[test]
    fn a_file_renamed_only_by_case_or_spelling_is_kept() {
        let dir = TempDir::new("clean-case");
        let live = dir.write("Client/Content/Paks/Foo.pak", b"data");
        let dropped = dir.write("Client/Content/Paks/pakchunk73.pak", b"data");
        let recorded = vec![sized(r"Client\Content\Paks\Foo.pak", 4), sized("Client/Content/Paks/pakchunk73.pak", 4)];

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &[r"/client\Content/./Paks/FOO.pak"]) });

        assert_eq!(cleaned.freed_files, 1);
        assert!(live.is_file(), "a case only rename deleted the live file");
        assert!(!dropped.exists());
    }

    #[test]
    fn nothing_outside_the_game_folder_or_behind_a_link_is_removed() {
        let outside = TempDir::new("clean-outside");
        let stray = outside.write("stray.pak", b"data");
        let linked = outside.write("Linked/save.pak", b"data");
        let dir = TempDir::new("clean-inside");
        dir.write("Game/keep.pak", b"data");
        junction(&dir.path().join("Game").join("Junction"), &outside.path().join("Linked"));
        let escape = format!("../{}/stray.pak", outside.path().file_name().unwrap().to_string_lossy());
        let absolute = stray.to_string_lossy().into_owned();
        let recorded = vec![sized(&escape, 4), sized(&absolute, 4), sized("Game/Junction/save.pak", 4)];
        let hook = Leftovers {
            files: vec![
                Leftover::new(escape.clone()),
                Leftover::new(absolute.clone()),
                Leftover::sized("Game/Junction/save.pak", 4),
            ],
            dirs: vec!["Game/Junction".into(), "..".into(), escape.rsplit_once('/').unwrap().0.into()],
            ..Leftovers::default()
        };

        let cleaned = run(Sweep { recorded, hook, ..sweep(&dir, &["Game/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 0);
        assert!(stray.is_file(), "a file outside the game folder was deleted");
        assert!(linked.is_file(), "a file behind a junction was deleted");
        assert!(dir.path().join("Game/Junction").exists() && outside.path().join("Linked").is_dir());
        assert!(cleaned.leftovers.is_empty());

        let target = outside.write("Sym/save.pak", b"data");
        if std::os::windows::fs::symlink_dir(outside.path().join("Sym"), dir.path().join("Game").join("Sym")).is_ok() {
            let cleaned =
                run(Sweep { recorded: vec![sized("Game/Sym/save.pak", 4)], ..sweep(&dir, &["Game/keep.pak"]) });
            assert_eq!(cleaned.freed_files, 0);
            assert!(target.is_file(), "a file behind a symlink was deleted");
        }
        if std::os::windows::fs::symlink_file(&target, dir.path().join("Game").join("link.pak")).is_ok() {
            let cleaned = run(Sweep { recorded: vec![sized("Game/link.pak", 4)], ..sweep(&dir, &["Game/keep.pak"]) });
            assert_eq!(cleaned.freed_files, 0);
            assert!(target.is_file() && dir.path().join("Game/link.pak").exists(), "a link was removed");
        }
    }

    #[test]
    fn a_file_that_has_another_hard_link_is_kept() {
        let dir = TempDir::new("clean-hardlink");
        dir.write("Game/keep.pak", b"data");
        let dropped = dir.write("Game/dropped.pak", b"data");
        std::fs::hard_link(&dropped, dir.path().join("elsewhere.pak")).unwrap();
        let recorded = vec![stamped(&dir, "Game/dropped.pak")];

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 0);
        assert!(dropped.is_file() && cleaned.leftovers.is_empty());
    }

    #[test]
    fn a_locked_file_waits_in_the_leftovers_and_the_next_job_removes_it() {
        let dir = TempDir::new("clean-locked");
        dir.write("Game/keep.pak", b"data");
        let locked = dir.write("Game/in-use.pak", b"locked");
        let recorded = vec![stamped(&dir, "Game/in-use.pak")];
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();

        let first = run(Sweep { recorded: recorded.clone(), ..sweep(&dir, &["Game/keep.pak"]) });
        assert_eq!(first.freed_files, 0);
        assert!(locked.is_file());
        assert_eq!(first.leftovers, recorded, "a file that could not be removed is remembered");
        assert_eq!(first.unknown_files, 0, "a file waiting to be removed is not an unknown file");

        drop(held);
        let second = run(Sweep { ledger: first.leftovers, ..sweep(&dir, &["Game/keep.pak"]) });
        assert_eq!((second.freed_files, second.freed_bytes), (1, 6));
        assert!(!locked.exists() && second.leftovers.is_empty());
    }

    #[test]
    fn a_leftover_the_new_build_lists_again_is_forgotten_not_removed() {
        let dir = TempDir::new("clean-relisted");
        let back = dir.write("Game/back.pak", b"data");
        let ledger = vec![stamped(&dir, "Game/back.pak")];

        let cleaned = run(Sweep { ledger, ..sweep(&dir, &["Game/back.pak"]) });

        assert!(back.is_file() && cleaned.leftovers.is_empty());
        assert_eq!(cleaned.freed_files, 0);
    }

    #[test]
    fn a_read_only_file_is_removed_like_any_other() {
        let dir = TempDir::new("clean-readonly");
        dir.write("Game/keep.pak", b"data");
        let dropped = dir.write("Game/dropped.pak", b"data");
        let recorded = vec![stamped(&dir, "Game/dropped.pak")];
        let mut perms = std::fs::metadata(&dropped).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&dropped, perms).unwrap();

        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 1);
        assert!(!dropped.exists());
    }

    #[test]
    fn saves_settings_mods_and_launcher_files_are_never_removed() {
        let dir = TempDir::new("clean-protected");
        dir.write("Client/keep.pak", b"data");
        let kept = [
            dir.write("Client/Saved/SaveGames/slot.sav", b"save"),
            dir.write("Game_Data/Persistent/cache.bin", b"data"),
            dir.write("Client/Saved/LocalStorage/LocalStorage.db", b"data"),
            dir.write("Game_Data/LocalCache/bundle.ab", b"data"),
            dir.write("Client/Content/Paks/~mods/skin.pak", b"mod!"),
            dir.write("Mods/loader.dll", b"mod!"),
            dir.write("launcherDownloadConfig.json", b"{}"),
            dir.write("launcherDownloadConfig/common.json", b"{}"),
            dir.write("steam_appid.txt", b"1234"),
            dir.write("peebify-install.json", b"{}"),
            dir.write("GameVersion.json", b"{}"),
            dir.write("Client/Config/UserEngine.ini", b"[x]"),
        ];
        let rel = |path: &PathBuf| path.strip_prefix(dir.path()).unwrap().to_string_lossy().replace('\\', "/");
        let recorded: Vec<RecordEntry> = kept.iter().map(|path| sized(&rel(path), 4)).collect();
        let hook = Leftovers {
            files: kept.iter().map(|path| Leftover::new(rel(path))).collect(),
            dirs: vec![
                "Client/Saved".into(),
                "Client/Saved/SaveGames".into(),
                "Mods".into(),
                "launcherDownloadConfig".into(),
            ],
            ..Leftovers::default()
        };
        dir.write("Client/Saved/SaveGames/slot.sav.part", b"x");
        dir.write("Mods/loader.dll.peebify-new", b"x");

        let cleaned =
            run(Sweep { recorded: recorded.clone(), previous: recorded, hook, ..sweep(&dir, &["Client/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 0);
        for path in &kept {
            assert!(path.is_file(), "{} was deleted", path.display());
        }
        assert!(
            dir.path().join("Client/Saved/SaveGames/slot.sav.part").exists()
                && dir.path().join("Mods/loader.dll.peebify-new").exists()
        );
        assert_eq!(cleaned.unknown_files, 0, "saves and launcher files are not reported as unknown");

        let pack = dir.write("Client/Saved/Resources/3.8.0/pack.pak", b"pack");
        let recorded = vec![stamped(&dir, "Client/Saved/Resources/3.8.0/pack.pak"), stamped(&dir, "Mods/loader.dll")];
        let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/keep.pak"]) });
        assert_eq!(
            cleaned.freed_files, 1,
            "a file Peebify itself installed among the saves, untouched since, still goes"
        );
        assert!(!pack.exists() && kept[0].is_file() && kept[5].is_file(), "but nothing in a mods folder ever does");
    }

    #[test]
    fn another_spelling_of_a_kept_files_name_does_not_get_it_removed() {
        let dir = TempDir::new("clean-alias");
        let kept = dir.write("Game/a long name for one pak.pak", b"data");
        let tree = dir.write("Game/Saved/slot.sav", b"save");
        let mut aliases =
            vec!["Game/a long name for one pak.pak.".to_string(), "Game/a long name for one pak.pak ".to_string()];
        let mut folders = vec!["Game/Saved.".to_string()];
        let short = |path: &Path| {
            use std::os::windows::ffi::{OsStrExt, OsStringExt};
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let mut buffer = vec![0u16; 1024];
            let len = unsafe {
                windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), 1024)
            } as usize;
            let name = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len.min(1024)]));
            name.file_name().map(|name| name.to_string_lossy().into_owned()).filter(|name| !path.ends_with(name))
        };
        aliases.extend(short(&kept).map(|name| format!("Game/{name}")));
        folders.extend(short(&dir.path().join("Game").join("Saved")).map(|name| format!("Game/{name}")));
        let recorded: Vec<RecordEntry> = aliases.iter().map(|alias| sized(alias, 4)).collect();
        let hook = Leftovers {
            files: aliases.iter().map(|alias| Leftover::new(alias.clone())).collect(),
            dirs: folders.into_iter().map(Into::into).collect(),
            ..Leftovers::default()
        };

        let cleaned = run(Sweep { recorded, hook, ..sweep(&dir, &["Game/a long name for one pak.pak"]) });

        assert_eq!(cleaned.freed_files, 0);
        assert!(kept.is_file(), "a kept file was deleted through another spelling of its name");
        assert!(tree.is_file(), "a saves folder was deleted through another spelling of its name");
    }

    #[test]
    fn peebifys_own_artifacts_are_swept_only_where_the_game_lives() {
        let dir = TempDir::new("clean-artifacts");
        dir.write("Client/a.pak", b"data");
        dir.write("Client/big.bin", b"data");
        let swept = [
            dir.write("Client/a.pak.part", b"12"),
            dir.write("Client/a.pak.peebify-new", b"12"),
            dir.write("Client/a.pak.peebify-patch", b"12"),
            dir.write("Client/a.pak.peebify-pending", b""),
            dir.write("Client/a.pak.peebify-patch.part", b"12"),
            dir.write("Client/cef.dll.peebify-zip", b"12"),
            dir.write("Client/c.bin.3.peebify-part", b"12"),
            dir.write("Client/gone.bin.part", b"12"),
            dir.write("Client/gone.bin.part.id.json", b"{}"),
            dir.write("Client/old.pak.part.segments.json.tmp", b"{}"),
            dir.write("peebify-install.json.tmp", b"{}"),
            dir.write("game.zip.001.part", b"12"),
        ];
        let kept = [
            dir.write("Client/stranger.part", b"not ours"),
            dir.write("Client/notes.tmp", b"mine"),
            dir.write("ThirdParty/x.pak.part", b"mine"),
            dir.write("ThirdParty/y.pak.peebify-new", b"mine"),
            dir.write("settings.json.tmp", b"mine"),
        ];
        let parts = vec!["game.zip.001".into()];

        let spared = run(Sweep {
            parts: vec!["game.zip.001".into()],
            spare_current: true,
            ..sweep(&dir, &["Client/a.pak", "Client/big.bin"])
        });
        assert!(swept[..4].iter().all(|path| path.exists()), "a repair keeps what its own files may still need");
        assert!(swept[4..11].iter().all(|path| !path.exists()) && swept[11].exists());
        assert_eq!(spared.freed_files, 7);

        let cleaned = run(Sweep { parts, ..sweep(&dir, &["Client/a.pak", "Client/big.bin"]) });
        for path in &swept {
            assert!(!path.exists(), "{} was left behind", path.display());
        }
        for path in &kept {
            assert!(path.is_file(), "{} was deleted", path.display());
        }
        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (5, 8));
        assert_eq!(cleaned.unknown_files, 1, "only Client/notes.tmp sits unknown among the game's files");
        assert!(dir.path().join("Client/a.pak").is_file() && dir.path().join("Client/big.bin").is_file());
    }

    #[test]
    fn what_the_publisher_names_is_removed_unless_the_new_build_or_a_keep_rule_holds_it() {
        let dir = TempDir::new("clean-hook");
        let live = dir.write("Game/live.pak", b"data");
        let listed = dir.write("Game/listed.pak", b"data");
        let wrong_size = dir.write("Game/wrong-size.pak", b"other size");
        let ruled = dir.write("Game/Keep/own.bundle", b"data");
        let exact = dir.write("Game/exact.bundle", b"data");
        let staging = dir.write("Game/StreamingAssets/PersistentRoot/_tmp1/part.dat", b"staged");
        dir.write("Game/StreamingAssets/PersistentRoot/_tmp1/deep/more.dat", b"more");
        let holds_live = dir.write("Game/Mixed/stale.dat", b"data");
        let live_inside = dir.write("Game/Mixed/live.dat", b"data");
        let hook = Leftovers {
            files: vec![
                Leftover::new("Game/live.pak"),
                Leftover::new("Game/listed.pak"),
                Leftover::sized("Game/wrong-size.pak", 4),
                Leftover::new("Game/Keep/own.bundle"),
                Leftover::new("Game/exact.bundle"),
                Leftover::new("Game/absent.pak"),
                Leftover::new(""),
            ],
            dirs: vec![
                "Game/StreamingAssets/PersistentRoot/_tmp1".into(),
                "Game/Mixed".into(),
                "Game/Keep".into(),
                "".into(),
                "/".into(),
            ],
            keep: vec!["Game/Keep".into(), "game/EXACT.bundle".into()],
            owned: Vec::new(),
        };

        let cleaned = run(Sweep { hook, ..sweep(&dir, &["Game/live.pak", "Game/Mixed/live.dat"]) });

        assert!(!listed.exists() && !staging.exists() && !dir.path().join("Game/StreamingAssets").exists());
        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (3, 4 + 6 + 4));
        for path in [&live, &wrong_size, &ruled, &exact, &holds_live, &live_inside] {
            assert!(path.is_file(), "{} was deleted", path.display());
        }
        assert_eq!(cleaned.unknown_files, 2, "the wrong-size file and the stale one stay and are reported");
    }

    #[test]
    fn a_cancel_removes_nothing_and_remembers_what_was_dropped() {
        let dir = TempDir::new("clean-cancel");
        dir.write("Game/keep.pak", b"data");
        let dropped = dir.write("Game/dropped.pak", b"data");
        let part = dir.write("Game/keep.pak.part", b"x");
        let recorded = vec![stamped(&dir, "Game/dropped.pak")];
        let hook = Leftovers { files: vec![Leftover::new("Game/dropped.pak")], ..Leftovers::default() };

        let cleaned =
            Sweep { recorded: recorded.clone(), hook, ..sweep(&dir, &["Game/keep.pak"]) }.run(&|| true, &|_| {});

        assert!(dropped.is_file() && part.is_file());
        assert_eq!((cleaned.freed_files, cleaned.leftovers), (0, recorded));
    }

    #[test]
    fn an_install_nothing_recorded_is_pruned_from_the_previous_versions_list() {
        let dir = TempDir::new("clean-previous");
        dir.write("Game/keep.pak", b"data");
        let dropped = dir.write("Game/Old/dropped.pak", b"data");
        let modded = dir.write("Game/Old/modded.pak", b"another size");
        let previous =
            vec![sized("Game/keep.pak", 4), sized("Game/Old/dropped.pak", 4), sized("Game/Old/modded.pak", 4)];

        let cleaned = run(Sweep { previous, ..sweep(&dir, &["Game/keep.pak"]) });

        assert_eq!(cleaned.freed_files, 1);
        assert!(!dropped.exists() && modded.is_file() && dir.path().join("Game/keep.pak").is_file());
    }

    #[test]
    fn a_file_list_that_would_drop_more_than_the_new_build_holds_is_not_believed() {
        let dir = TempDir::new("clean-mass-drop");
        dir.write("Voice/en.pck", b"voice");
        let game = [dir.write("Game/a.pak", b"0123456789"), dir.write("Game/b.pak", b"0123456789")];
        let waiting = dir.write("Game/old.pak", b"old");
        let recorded = vec![stamped(&dir, "Voice/en.pck"), stamped(&dir, "Game/a.pak"), stamped(&dir, "Game/b.pak")];
        let ledger = vec![stamped(&dir, "Game/old.pak")];

        let cleaned = run(Sweep { recorded: recorded.clone(), ledger, ceiling: 5, ..sweep(&dir, &["Voice/en.pck"]) });
        assert!(game.iter().all(|path| path.is_file()), "a list that lost the game's own files wiped them");
        assert!(!waiting.exists(), "a leftover an earlier list already dropped still goes");
        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (1, 3));
        assert!(cleaned.leftovers.is_empty(), "what the list is not believed about is not queued for later either");

        let previous = recorded.iter().map(|file| sized(&file.path, file.size)).collect();
        let cleaned = run(Sweep { previous, ceiling: 5, ..sweep(&dir, &["Voice/en.pck"]) });
        assert_eq!(cleaned.freed_files, 0, "the same holds for the list of the version installed before");
        assert!(game.iter().all(|path| path.is_file()));

        let cleaned = run(Sweep { recorded, ceiling: 20, ..sweep(&dir, &["Voice/en.pck"]) });
        assert_eq!(cleaned.freed_files, 2, "a drop no larger than the new build is an update like any other");
    }

    #[test]
    fn a_publishers_own_folder_among_the_saves_gives_up_only_listed_files_at_their_listed_size() {
        let dir = TempDir::new("clean-owned");
        dir.write("Client/keep.pak", b"data");
        let old = dir.write("Client/Saved/Resources/3.7.0/Base/old.pak", b"old pack");
        let other = dir.write("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/hd.pak", b"hd pack");
        let kept = [
            dir.write("Client/Saved/Resources/3.7.0/Base/resized.pak", b"edited since"),
            dir.write("Client/Saved/Resources/3.7.0/Base/unsized.pak", b"data"),
            dir.write("Client/Saved/SaveGames/slot.sav", b"save"),
            dir.write("Client/Saved/Config/Engine.ini", b"[x]"),
            dir.write("Client/Saved/Resources/~mods/skin.pak", b"mod!"),
        ];
        let recorded = vec![
            sized("Client/Saved/Resources/3.7.0/Base/old.pak", 8),
            sized("Client/Saved/Resources/3.7.0/Base/resized.pak", 4),
            sized("Client/Saved/SaveGames/slot.sav", 4),
            sized("Client/Saved/Resources/~mods/skin.pak", 4),
        ];
        let files = vec![
            Leftover::sized("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/hd.pak", 7),
            Leftover::new("Client/Saved/Resources/3.7.0/Base/unsized.pak"),
            Leftover::sized("Client/Saved/Config/Engine.ini", 3),
        ];
        let job = |owned: &[&str]| {
            let hook = Leftovers {
                files: files.clone(),
                owned: owned.iter().map(|path| (*path).into()).collect(),
                ..Leftovers::default()
            };
            Sweep { recorded: recorded.clone(), hook, ..sweep(&dir, &["Client/keep.pak"]) }
        };

        for too_wide in [&[][..], &["Client/Saved"], &["Client"], &["Saved"], &[""], &["Client/Content"]] {
            assert_eq!(run(job(too_wide)).freed_files, 0, "{too_wide:?} gave up a file among the saves");
        }
        let cleaned = run(job(&["client/saved/RESOURCES"]));
        assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (2, 8 + 7));
        assert!(!old.exists() && !other.exists(), "a listed pack of the listed size stayed behind");
        for path in &kept {
            assert!(path.is_file(), "{} was deleted", path.display());
        }
    }

    #[test]
    fn a_spent_patch_base_is_removed_only_when_the_new_build_dropped_it() {
        let dir = TempDir::new("clean-base");
        dir.write("Asb/old.block", b"base");
        dir.write("Asb/still.block", b"base");
        let keep: HashSet<String> = HashSet::from([manifest_key("Asb/still.block")]);

        assert_eq!(remove_base(dir.path(), &stamped(&dir, "Asb/still.block"), &keep, true), Err(None));
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.path().join("Asb/old.block")).unwrap();
        let base = stamped(&dir, "Asb/old.block");
        assert_eq!(
            remove_base(dir.path(), &base, &keep, true),
            Err(Some(base.clone())),
            "a locked base is tried again later"
        );
        drop(held);
        assert_eq!(remove_base(dir.path(), &base, &keep, true), Ok(4));
        assert!(dir.path().join("Asb/still.block").is_file() && !dir.path().join("Asb/old.block").exists());
    }

    #[test]
    fn artifact_names_are_told_from_game_files() {
        for (name, stem) in [
            ("a.pak.part", "a.pak"),
            ("a.pak.part.segments.json", "a.pak"),
            ("a.pak.part.id.json.tmp", "a.pak"),
            ("a.pak.peebify-new", "a.pak"),
            ("a.pak.peebify-patch", "a.pak"),
            ("a.pak.peebify-pending", "a.pak"),
            ("b.bin.7.peebify-part", "b.bin.7"),
            ("peebify-install.json.tmp", "peebify-install.json"),
            ("LocalGameResources.json.tmp", "LocalGameResources.json"),
        ] {
            assert_eq!(artifact_stem(name), Some(stem), "{name}");
        }
        for name in ["a.pak", ".part", "a.tmp", "part", "a.partial", "settings.json.tmp"] {
            assert_eq!(artifact_stem(name), None, "{name}");
        }
        assert!(
            is_state("client/config/userengine.ini")
                && is_state("launcherdownloadconfig/hd.json")
                && !is_state("client/a.pak")
        );
        assert!(
            inside(USER_DIRS, "client/saved/x.sav", false)
                && !inside(USER_DIRS, "client/saved", false)
                && inside(USER_DIRS, "client/saved", true)
        );
        assert!(!inside(USER_DIRS, "game/persistentroot/_tmp1/a", false), "only whole folder names count");
        assert!(guarded("photoalbum/20261201.png"), "Petit Planet keeps its photos in the game folder");
        assert!(guarded("game/~mods/a.pak") && guarded("steam_appid.txt") && !guarded("game/content/a.pak"));
        assert_eq!(
            (folder_of(r"Client\Content/./a.pak"), folder_of("a.pak")),
            ("Client/Content".to_string(), String::new())
        );
    }
}
