// ------------ Patch Update Tests ------------
// Reuse by hash and deltas against a scripted job and toy patchers: what is patched, what is fetched, every way a
// patch can fail without ever being taken for a success, and the one download stage its rounds report.
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::Sealed;

use crate::backend::downloads::manifest::{Base, Patch, Patcher, Source};
use crate::backend::downloads::validator::{Checked, FileCheck, FileValidator};
use crate::backend::system::fs_util::{md5_hex, TempDir};
use super::*;
use super::super::StageSpan;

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
    safe_join(dir, &file.path).is_ok_and(|path| FileValidator::check(&path, file.size, &file.hash.expected(), None, |_| {}) == Ok(FileCheck::Valid))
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

    fn check<'a>(&'a self, dir: &'a Path, files: Vec<Entry>, _status: &'a str, _after_fetch: bool) -> BoxFuture<'a, Result<Checked, String>> {
        self.checked.lock().push(paths(&files));
        let mut checked = Checked { invalid: Vec::new(), hashed: Hashed::default() };
        for file in files {
            let (path, stamp) = (safe_join(dir, &file.path).unwrap(), on_disk_stamp(dir, &file.path));
            let (check, actual) = FileValidator::hashed(&path, file.size, &file.hash.expected(), None, |_| {}).unwrap();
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
                (Source::Range { offset, .. }, Some(object)) => object[*offset as usize..(*offset + file.size) as usize].to_vec(),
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
    let planned = plan(fake, dir.path(), manifest, record, &fetch, &reuse_targets(&reuse, false), &Hashed::default()).await?;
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
    let planned = plan(&fake, dir.path(), &manifest, &record, &fetch, &HashSet::new(), &Hashed::default()).await.unwrap();
    assert_eq!(patched_outputs(&planned), HashSet::from([manifest_key("Game/a.pak")]));
    assert_eq!(patch_room(dir.path(), &planned).await, 5 + 5 + 11, "the patch, the growth and the old copy beside the new");
    let patched = run(&fake, dir.path(), &manifest, Vec::new(), planned, fetch, &Hashed::default()).await.unwrap();

    assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
    assert!(patched.fetch.is_empty(), "nothing is left for the download");
    assert_eq!(*fake.fetched.lock(), [vec!["Game/a.pak.peebify-patch".to_string()]]);
    assert!(fake.checked.lock().is_empty(), "a base the record vouches for is not hashed");
    assert_eq!(patched.written, [dir.path().join("Game").join("a.pak")]);
    assert_eq!((fake.patch_total.load(Ordering::SeqCst), fake.patch_done.load(Ordering::SeqCst)), (32, 32), "written, then checked");
    assert_eq!((patched.freed_files, leftovers(&dir)), (0, Vec::<String>::new()), "the base is the output, so it stays");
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
    let later = std::fs::metadata(dir.path().join("Game/a.pak")).unwrap().modified().unwrap() + Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(dir.path().join("Game/a.pak")).unwrap().set_modified(later).unwrap();
    let patched = update(&fake, &dir, &manifest, &record).await.unwrap();
    assert_eq!(paths(&patched.fetch), ["Game/a.pak", "Game/same.bin"], "a file changed since it was recorded is hashed, not trusted");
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

        assert_eq!(paths(&patched.fetch), ["Game/a.pak", "Game/same.bin"], "{name}: the file still goes to the download");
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
    assert!(!dir.path().join("Game/x.pak.peebify-new").exists() && !dir.path().join("Game/x.sig.peebify-new").exists());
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
    let old = [entry("Client/Content/Paks/p45.pak", pak), entry("Client/Content/Paks/p45.sig", sig), entry("Client/shared.bin", shared)];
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
    assert_eq!(patch.entry("x").source, Source::Range { url: "https://cdn.example/diffs/blob_1".into(), offset: 4 });
    let delta = Delta::single(patch, base("Asb/0a1b.block", old), "Asb/9f8e.block", script(join_files));
    let manifest = game(vec![entry("Asb/9f8e.block", &new)], vec![delta]);
    let fake = Fake::serving(&[("https://cdn.example/diffs/blob_1", &blob)]);

    let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();

    assert_eq!(*fake.checked.lock(), [vec!["Asb/0a1b.block".to_string()]]);
    assert_eq!(*fake.fetched.lock(), [vec!["Asb/9f8e.block.peebify-patch".to_string()]]);
    assert_eq!(std::fs::read(dir.path().join("Asb/9f8e.block")).unwrap(), new);
    assert!(!dir.path().join("Asb/0a1b.block").exists(), "the old name, proven to be the old build's file, is removed");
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

    let planned = plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &Hashed::default()).await.unwrap();
    assert!(planned.is_empty());

    let twice = vec![
        Delta::single(whole(DIFF_URL, DIFF), base("Game/a.pak", OLD), "Game/a.pak", script(join_files)),
        Delta::single(whole(DIFF_URL, DIFF), base("Game/b.pak", OLD), "game\\A.pak", never()),
    ];
    let manifest = game(vec![entry("Game/a.pak", &new)], twice);
    let planned = plan(&fake, dir.path(), &manifest, &Record::default(), &fetch[..1], &HashSet::new(), &Hashed::default()).await.unwrap();
    assert_eq!(planned.len(), 1, "a file is written by one patch only");
    let spoken = HashSet::from([manifest_key("Game/a.pak")]);
    assert!(plan(&fake, dir.path(), &manifest, &Record::default(), &fetch[..1], &spoken, &Hashed::default()).await.unwrap().is_empty());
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
    for (path, bytes) in [("new/a.bin", a), ("keep/b.bin", b), ("copy/b.bin", b), ("new/c1.bin", c), ("new/c2.bin", c)] {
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

    assert_eq!(plan_reuse(dir.path(), &manifest, &record, &fetch).await.len(), 1, "the weakly hashed file is downloaded");
    assert!(plan_reuse(dir.path(), &manifest, &Record::default(), &fetch).await.is_empty(), "nothing recorded, nothing reused");
    Record::of(dir.path(), "1.0", &[entry("old/a.bin", bytes)]).save(dir.path()).unwrap();
    Record::hold(dir.path(), "2.0");
    assert!(plan_reuse(dir.path(), &manifest, &Record::load(dir.path()), &fetch).await.is_empty(), "a held record vouches for nothing");

    let based = Delta::single(whole(DIFF_URL, DIFF), base("old/a.bin", bytes), "new/other.bin", script(join_files));
    let with_delta = game(vec![entry("new/a.bin", bytes)], vec![based]);
    let reuse = plan_reuse(dir.path(), &with_delta, &record, &fetch[..1]).await;
    assert!(reuse_targets(&reuse, true).is_empty() && reuse_targets(&reuse, false).len() == 1, "a patch base is copied, not moved");

    std::fs::write(dir.path().join("old/a.bin"), b"SAME BYTES").unwrap();
    let later = std::fs::metadata(dir.path().join("old/a.bin")).unwrap().modified().unwrap() + Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(dir.path().join("old/a.bin")).unwrap().set_modified(later).unwrap();
    assert!(plan_reuse(dir.path(), &manifest, &record, &fetch).await.is_empty(), "a file changed since it was recorded is not trusted");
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
    let manifest = game(vec![entry("Game/new.pak", &new)], vec![Delta::single(whole(DIFF_URL, DIFF), unproven, "Game/new.pak", script(join_files))]);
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
// A patched update fetches patches, patches, then downloads what is left. The percent those rounds report is one bar.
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
    let manifest = game(vec![entry("Game/a.pak", &new_a), entry("Game/b.pak", &new_b), entry("Game/c.bin", &whole_c)], deltas);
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
    assert_eq!((seen.first().map(|first| first.1), seen.last().map(|last| last.1)), (Some(0.0), Some(100.0)), "{seen:?}");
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
    let (patches, outputs) = ((DIFF.len() + B_DIFF.len()) as f64, (manifest.entries[0].size + manifest.entries[1].size) as f64);
    let total = patches + outputs + 60.0;
    let first = seen.iter().position(|(phase, _)| *phase == "patching").unwrap();
    let last = seen.iter().rposition(|(phase, _)| *phase == "patching").unwrap();
    let near = |shown: f64, share: f64| (shown - share / total * 100.0).abs() < 1e-9;
    assert!(seen[..first].iter().all(|(phase, _)| *phase == "downloading") && near(seen[first].1, patches), "{seen:?}");
    assert!(near(seen[last].1, patches + outputs), "the patching ends at the share of the patches and what they write: {seen:?}");
    assert!(near(seen[last + 1].1, patches + outputs), "a report before the last round begins stays where the patching ended");
    assert!(seen[last + 1..].iter().all(|(phase, _)| *phase == "downloading"));
    assert!(manifest.entries.iter().all(|file| valid(dir.path(), file)));
}

#[tokio::test]
async fn a_patch_that_falls_back_leaves_the_stage_climbing_to_the_end() {
    let dir = TempDir::new("stage-fallback");
    let (manifest, fake) = three_rounds(&dir, script(|_| Err("the patch does not apply".to_string())));

    let patched = update(&fake, &dir, &manifest, &Record::default()).await.unwrap();
    assert_eq!(paths(&patched.fetch), ["Game/b.pak", "Game/c.bin"], "the file whose patch failed joins the download");
    let before = fake.reports.seen.lock().last().map(|last| last.1).unwrap();
    download_the_rest(&fake, &dir, &patched).await;

    let seen = never_steps_back(&fake);
    assert!(before < 100.0 && seen.iter().filter(|(_, percent)| *percent > before).count() >= 2, "the larger download fills what is left: {seen:?}");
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
    let planned = plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed).await.unwrap();
    let patched = run(&fake, dir.path(), &manifest, Vec::new(), planned, fetch, &hashed).await.unwrap();

    assert_eq!(fake.checked.lock().len(), 1, "only the up-front check read the files");
    assert!(fake.fetched.lock().is_empty() && patched.fetch.is_empty());
    assert_eq!(std::fs::read(dir.path().join("Game/a.pak")).unwrap(), new);
    assert_eq!(fake.disk.load(Ordering::SeqCst), new.len() as u64, "what the patcher wrote is fed to the disk rate");
    assert!(up_front(dir.path(), &game(Vec::new(), Vec::new()), &Record::default(), &Triage::default()).await.is_empty());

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
    let later = std::fs::metadata(dir.path().join("Old/a.pak")).unwrap().modified().unwrap() + Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(dir.path().join("Old/a.pak")).unwrap().set_modified(later).unwrap();
    let fetch = needed(&dir, &manifest);
    let planned = plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed).await.unwrap();
    assert!(planned.is_empty() && fake.checked.lock().len() == 2, "a file changed since it was hashed is hashed again");

    let hashed = fake.check(dir.path(), vec![Entry::new("Old/a.pak", OLD.len() as u64, md5(OLD), "")], "", false).await.unwrap().hashed;
    let planned = plan(&fake, dir.path(), &manifest, &Record::default(), &fetch, &HashSet::new(), &hashed).await.unwrap();
    assert!(planned.is_empty() && fake.checked.lock().len() == 3, "a file hashed wrong is refused without a second read");
}
