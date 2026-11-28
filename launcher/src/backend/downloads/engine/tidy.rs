// ------------ Clean-up Job ------------
// Runs the Finalizing clean-up as a job of its own, from the publisher's file list and the earlier install record.
// A file list for another version than the one installed is refused, so nothing the installed build uses is taken.
use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::fs_util::{is_version_newer, same_version};
use super::cleanup::{self, Cleaned};
use super::super::manifest::{self, Before, Cx, Publisher};
use super::super::queue::{Phase, Update};
use super::super::validator;
use super::{status, JobCore, JobKind, TransferJob};

pub(in crate::backend) const CLEANUP_KIND: &str = "cleanup";

type Refusal = (String, Option<&'static str>);

// Returns a queue update in the given phase, marked as a clean-up.
fn cleanup_update(phase: Phase) -> Update {
    Update::new(phase).kind(CLEANUP_KIND)
}

// Runs the clean-up job for the game folder and reports what it freed, refusing if one already runs.
pub(in crate::backend) async fn clean_up(job: &Arc<JobCore>, game_path: &Path) -> Value {
    let Some(_power) = job.begin() else {
        let error = "A clean-up is already running.";
        job.publish(cleanup_update(Phase::Error), json!({ "status": status::ERROR, "error": error }));
        return crate::backend::err_response(error);
    };
    let publisher = manifest::publisher(job.profile());
    let reply = match clean_files(job, &publisher, game_path).await {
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

// Fetches the file list, refuses a different version, then sweeps the folder and saves what is left.
pub(super) async fn clean_files<P: Publisher + ?Sized + 'static>(
    job: &Arc<JobCore>,
    publisher: &Arc<P>,
    dir: &Path,
) -> Result<Cleaned, Refusal> {
    job.publish(cleanup_update(Phase::Downloading), json!({ "status": status::FETCHING_REPAIR_CONFIG, "percentage": 0 }));
    let cx = Cx { app: &job.app, profile: job.profile(), dir, purpose: JobKind::Repair, job: TransferJob::new(job, dir, None).shared() };
    let fetched = job.cancellable(publisher.manifest(&cx)).await.map_err(|e| (e, None))?;
    let before = cleanup::installed_before(publisher, dir).await;
    if let Some(refused) = other_build(&fetched.version, &before) {
        log::info!("{}: clean-up refused: {}", job.profile_id(), refused.0);
        return Err(refused);
    }
    if job.is_cancelled() {
        return Err(("Clean-up aborted".to_string(), None));
    }
    job.publish(cleanup_update(Phase::Finalizing), json!({ "status": status::CLEANING_UP, "percentage": 0 }));
    let cleaned = cleanup::finalize_cleanup(job, publisher.as_ref(), &cx, &fetched, before, Vec::new(), true).await;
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
// A scripted publisher on a temp folder: dropped recorded files go, unrecorded ones stay and are counted, a locked one
// waits in the ledger, and an offline or newer file list removes nothing.
#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use futures::future::BoxFuture;
    use parking_lot::Mutex;

    use crate::backend::library::game_profiles;
    use crate::backend::system::fs_util::TempDir;
    use crate::backend::system::host::App;
    use super::*;
    use super::super::Preview;
    use super::super::super::manifest::{Entry, Hash, Manifest};
    use super::super::super::validator::Record;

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

        let cleaned = clean_files(&job(), &publisher, dir.path()).await.unwrap();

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

        let cleaned = clean_files(&job(), &publisher, dir.path()).await.unwrap();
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

        let failed = clean_files(&job(), &publisher, dir.path()).await;

        assert_eq!(failed.map(|_| ()), Err(("Request error: connection refused".to_string(), None)));
        assert!(dir.path().join("Game/old.pak").is_file() && dir.path().join("Game/a.pak").is_file());
    }

    #[tokio::test]
    async fn a_file_list_for_another_version_removes_nothing() {
        let dir = TempDir::new("tidy-other-build");
        installed(&dir, "1.0", &[("Game/a.pak", b"data"), ("Game/old.pak", b"dropped")]);
        let newer = Scripted::new(Ok(build("1.1", &[("Game/a.pak", 4)])), "1.0");

        let refused = clean_files(&job(), &newer, dir.path()).await.map(|_| ());
        assert_eq!(refused, Err(("An update is available. Update the game first, then clean up.".to_string(), Some("repairNeedsUpdate"))));
        let older = Scripted::new(Ok(build("0.9", &[("Game/a.pak", 4)])), "1.0");
        assert!(clean_files(&job(), &older, dir.path()).await.is_err());
        assert!(dir.path().join("Game/old.pak").is_file());
        let same = Scripted::new(Ok(build("1.0.0", &[("Game/a.pak", 4)])), "1.0");
        assert_eq!(clean_files(&job(), &same, dir.path()).await.map(|cleaned| cleaned.freed_files), Ok(1));
    }
}
