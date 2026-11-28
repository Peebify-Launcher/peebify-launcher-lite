// ------------ Install Tests ------------
// The room an update needs, the first write of an in-place update, and planning, fetching and checking a download
// against a scripted job.
use super::*;
use std::time::Duration;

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

    fn check<'a>(&'a self, _dir: &'a Path, files: Vec<Entry>, status: &'a str, after_fetch: bool) -> BoxFuture<'a, Result<Checked, String>> {
        self.checked.lock().push((paths(&files), status.to_string(), after_fetch));
        let bad = self.invalid.lock().pop_front().unwrap_or_default();
        let mut hashed = Hashed::default();
        files.iter().for_each(|f| {
            hashed.note(crate::backend::system::fs_util::manifest_key(&f.path), (f.size, 1), f.hash.expected())
        });
        Box::pin(async move { Ok(Checked { invalid: files.into_iter().filter(|f| bad.contains(&&*f.path)).collect(), hashed }) })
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
    let files: Vec<Entry> = ["a.pak", "b.pak", "c.pak", "d.pak"].iter().map(|p| Entry::new(*p, 4, Hash::Crc32(0), "")).collect();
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
    let (fetch, hashed) = plan(&steps, "game", Triage::default(), &files, extras, "2.1", Path::new("unused")).await.unwrap();
    assert_eq!(paths(&fetch), ["a.pak"], "a flagged old file is not a download");
    let checked: Vec<(Vec<String>, String)> = steps.checked.lock().iter().map(|(files, status, _)| (files.clone(), status.clone())).collect();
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
    assert_eq!(hashed.knows(&key, Some((12, 1)), Hash::Crc32(7)), Some(true), "what the second part hashed is handed on");
    assert_eq!(hashed.knows(&key, Some((12, 2)), Hash::Crc32(7)), None, "but only while the file is unchanged");
}

#[tokio::test]
async fn files_hashed_while_streaming_are_not_read_again() {
    let dir = crate::backend::system::fs_util::TempDir::new("verify-streamed");
    let files = vec![on_disk(&dir, "a.pak", 4, 4), on_disk(&dir, "b.pak", 4, 4), on_disk(&dir, "c.pak", 4, 4).member_of(&[].into())];
    let zipped = Entry { source: Source::Zip { url: "".into(), size: 4, hash: Hash::None }, ..on_disk(&dir, "d.pak", 4, 4) };
    let with_zip = [files.clone(), vec![zipped]].concat();
    let steps = Scripted::new(&[&[]]);
    let sealed =
        verify_fetched(&steps, &streamed(&["a.pak", "c.pak", "d.pak"]), &with_zip, with_zip.clone(), Sealed::nothing_written(), dir.path())
            .await;
    assert_eq!(sealed.map(|_| ()), Ok(()));
    assert_eq!(
        *steps.checked.lock(),
        [(vec!["b.pak".to_string(), "d.pak".to_string()], "Verifying integrity...".to_string(), true)],
        "a file from another source is hashed again even when listed as verified"
    );
    assert_eq!(steps.finalized.load(Ordering::SeqCst), 0);

    let steps = Scripted::default();
    let sealed = verify_fetched(&steps, &streamed(&["a.pak", "b.pak", "c.pak"]), &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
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
    let sealed = verify_fetched(&steps, &verified, &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
    assert_eq!(sealed.map(|_| ()), Ok(()));
    assert_eq!(steps.finalized.load(Ordering::SeqCst), 1);
    assert_eq!(*steps.rounds.lock(), [(vec!["b.pak".to_string()], Some("Re-fetching 1 incomplete package...".to_string()))]);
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
    let sealed = verify_fetched(&steps, &streamed(&[]), &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
    assert_eq!(
        sealed.map(|_| ()),
        Err(format!("Validation failed: 1 file(s) are still corrupt after {MAX_PACKAGE_REFETCH_ROUNDS} re-fetch attempts."))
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
    let sealed = verify_fetched(&steps, &streamed(&[]), &files, files.clone(), Sealed::nothing_written(), dir.path()).await;
    assert_eq!(sealed.map(|_| ()), Err("Download aborted by user.".to_string()));
    assert_eq!(steps.fetched.lock().len(), 1);
    assert_eq!(steps.checked.lock().len(), 1);
}

// ------------ One Check, Then the Download ------------
// A patched update on the real job: the card's Check fills once and hands over to the Download stage.
// The patching reads as Patch with what it writes on the disk graph, and the overall percent never steps back.
struct Joined;

impl super::super::super::manifest::Patcher for Joined {
    fn apply<'a>(&'a self, job: &'a super::super::super::manifest::PatchJob) -> BoxFuture<'a, Result<super::super::super::manifest::Patched, String>> {
        Box::pin(async move {
            let mut bytes = std::fs::read(&job.bases[0].path).map_err(|e| e.to_string())?;
            bytes.extend(std::fs::read(&job.patch).map_err(|e| e.to_string())?);
            std::thread::sleep(Duration::from_millis(250));
            std::fs::write(&job.outputs[0].path, &bytes).map_err(|e| e.to_string())?;
            job.wrote(bytes.len() as u64);
            Ok(super::super::super::manifest::Patched::unchecked())
        })
    }
}

#[tokio::test]
async fn a_patched_update_checks_once_patches_on_the_download_stage_and_never_steps_back() {
    use super::super::super::manifest::{Base, Delta, Patch};
    use crate::views::lib::download::{overall_percent, stage_index_for, stage_label, stages_for};
    use crate::views::lib::ipc_games::QueueJob;
    let md5 = |bytes: &[u8]| Hash::parse(&crate::backend::system::fs_util::md5_hex(bytes));
    let dir = crate::backend::system::fs_util::TempDir::new("update-events");
    let (old, diff, rest) = (b"the old pak".as_slice(), b"+diff".as_slice(), b"a whole new file".as_slice());
    dir.write("Old/a.pak", old);
    dir.write("Game/a.pak.peebify-patch", diff);
    let new = [old, diff].concat();
    let delta = Delta::single(Patch::whole("https://cdn.example/a.diff", diff.len() as u64, md5(diff)), Base::new("Old/a.pak", old.len() as u64, md5(old)), "Game/a.pak", Arc::new(Joined));
    let entries = vec![Entry::new("Game/a.pak", new.len() as u64, md5(&new), "https://cdn.example/a.pak"), Entry::new("Game/c.bin", rest.len() as u64, md5(rest), "https://cdn.example/c.bin")];
    let manifest = Manifest { version: "2.0".to_string(), entries, deltas: vec![delta], ..Manifest::default() };

    let app = App::new();
    let seen = Arc::new(Mutex::new(Vec::<QueueJob>::new()));
    let log = Arc::clone(&seen);
    app.subscribe(move |event| {
        if let Some(job) = event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hi3")) {
            log.lock().push(serde_json::from_value(job.clone()).unwrap());
        }
    });
    let mgr = GameDownloadManager::new(app.clone(), crate::backend::library::game_profiles::profile("hi3"));
    let (dir, record) = (dir.path(), validator::Record::default());
    mgr.core.stage_round(None);
    mgr.send_progress(Phase::Scanning, super::super::status::FETCHING_CONFIG, json!({}));
    let extras = delta::up_front(dir, &manifest, &record, &Triage::default()).await;
    let files: Vec<Entry> = manifest.files().cloned().collect();
    let (fetch, hashed) = plan(&mgr, "hi3", Triage::default(), &files, extras, &manifest.version, dir).await.unwrap();
    let patches = delta::plan(&mgr, dir, &manifest, &record, &fetch, &HashSet::new(), &hashed).await.unwrap();
    let patched = delta::run(&mgr, dir, &manifest, Vec::new(), patches, fetch, &hashed).await.unwrap();
    assert_eq!(paths(&patched.fetch), ["Game/c.bin"]);
    Steps::begin_round(&mgr, &patched.fetch, None);
    mgr.tracker.set_phase("downloading");
    mgr.report_transfer();
    mgr.publish(Phase::Cancelled, json!({ "status": super::super::status::CANCELLED }));

    let jobs: Vec<QueueJob> = seen.lock().iter().filter(|job| job.phase != "cancelled").cloned().collect();
    let stages = stages_for("update");
    let at: Vec<(isize, f64)> = jobs.iter().map(|job| (stage_index_for(job, stages), overall_percent(job, "update"))).collect();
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
        if let Some(job) = event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "endfield")) {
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
    let verify = || mgr.send_progress(Update::new(Phase::Verifying).kind("verify"), "Verifying integrity...", json!({}));
    verify();
    assert_eq!(last().1, READ_BACK_SHARE / 2.0, "the check after the read-back starts where it stood");
    tracker.update_validation_progress(50.0);
    verify();
    assert_eq!(last().1, READ_BACK_SHARE * 0.75);
    mgr.gate.pause();
    mgr.send_progress(Phase::Downloading, super::super::status::PAUSED, json!({}));
    assert_eq!(last(), ("verifying".to_string(), READ_BACK_SHARE * 0.75), "a pause leaves the bar where it stood");
    mgr.gate.resume();
    tracker.update_validation_progress(50.0);
    verify();
    assert_eq!(last().1, READ_BACK_SHARE);
    mgr.report_finalizing(READ_BACK_SHARE);
    assert_eq!(last(), ("finalizing".to_string(), READ_BACK_SHARE));
    mgr.publish(Phase::Cancelled, json!({ "status": super::super::status::CANCELLED }));
}
