// ------------ Repair ------------
// One game's repair: the manager that owns it, the manifest and package repairs, and the advice shown when a repair
// cannot fetch a file.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::http};
use super::cleanup::{self, Cleaned};
use super::install::write_bytes;
use super::super::extract::{self, remove_downloaded_packages};
use super::super::manifest::{self, Cx, Entry, Manifest, Publisher};
use super::super::queue::{Phase, Update};
use super::super::validator;
use super::{ensure_disk_space, status, FileProgress, JobCore, JobKind, MirrorSet, TransferJob, HEADROOM_REPAIR, SCAN_PHASE};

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
            crate::backend::library::game_file_ops::running_refusal(&self.app, self.profile()).await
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
            let before = cleanup::installed_before(&publisher, game_path).await;
            let job = self.transfer_job(game_path, None);
            let cx = Cx { app: &self.app, profile: self.profile(), dir: game_path, purpose: JobKind::Repair, job };
            cleaned = cleanup::finalize_cleanup(&self.core, publisher.as_ref(), &cx, fetched, before, Vec::new(), true).await;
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
            crate::backend::library::game_manager::local_game_version_for(self.profile(), &game_path.to_string_lossy());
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
