// ------------ File Transfers ------------
// Downloads a list of files into parts, splits the biggest one for idle connections, verifies every byte as it lands and hands finished files to the ledger.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use parking_lot::Mutex;

use crate::control::RunGate;
use crate::fsx::{self, FailureKind};
use crate::ledger::{InProgress, Ledger, ProgressToken};
use crate::net;
use crate::part::{self, PartIdentity, Sidecar, Span};
use crate::progress::{FileCounter, ProgressTracker};
use crate::retry::NetWait;
use crate::runtime::TransferRuntime;
use verify::Verifier;
use transfer::Transfer;

mod transfer;
mod verify;

pub const MIRROR_MOVED: &str = "The download moved to a faster mirror.";
pub const CANCELLED: &str = "Download aborted by user.";
pub const HOST_UNREACHABLE: &str = "Could not reach the download server";
const PAUSED: &str = "The download was paused.";
const RESTARTING: &str = "The file starts over.";
const MIRROR_MOVE_MIN_LEFT: u64 = 32 << 20;
const MAX_VALIDATION_REFETCHES: u32 = 2;
const PROGRESS_RESETS_RETRIES_BYTES: u64 = 1 << 20;
const WRITE_BATCH: usize = 1 << 20;
const SPLIT_ALIGN: u64 = 1 << 20;
const IDLE_RECHECK: Duration = Duration::from_millis(500);
const PAUSE_RECHECK: Duration = Duration::from_millis(100);
const LOGGED_READ_BACK: u64 = 256 << 20;

#[derive(Default)]
pub struct FileSpec {
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
    pub md5: String,
    pub url: String,
    pub live: bool,
    pub source_offset: u64,
    pub target: Target,
}

#[derive(Default)]
pub enum Target {
    #[default]
    Part,
    InPlace(Arc<SharedFile>, u64),
}

pub struct SharedFile {
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
    marker: Option<PathBuf>,
    before_open: Option<Arc<dyn Fn() + Send + Sync>>,
    handle: Mutex<Option<Arc<std::fs::File>>>,
    ranges_left: AtomicUsize,
}

impl SharedFile {
    // Describes a file that several ranges write into in place, closed only after the last range is done.
    pub fn new(
        id: String,
        path: PathBuf,
        size: u64,
        ranges: usize,
        marker: Option<PathBuf>,
        before_open: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            path,
            size,
            marker,
            before_open,
            handle: Mutex::new(None),
            ranges_left: AtomicUsize::new(ranges),
        })
    }

    // Opens the shared file once at full size, creating its marker first, and reuses that handle after.
    fn open(&self) -> Result<Arc<std::fs::File>, String> {
        let mut handle = self.handle.lock();
        if let Some(file) = handle.as_ref() {
            return Ok(Arc::clone(file));
        }
        if let Some(note) = &self.before_open {
            note();
        }
        if let Some(marker) = &self.marker {
            std::fs::File::create(marker)
                .map_err(|e| fsx::fmt_io(&format!("Could not create {}", marker.display()), &e))?;
        }
        let file = fsx::retry_while_locked(|| {
            std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&self.path)
        })
        .map_err(|e| fsx::fmt_io(&format!("Could not open {}", self.path.display()), &e))?;
        file.set_len(self.size).map_err(|e| {
            fsx::explain_disk_full(
                &self.path,
                self.size,
                fsx::fmt_io(&format!("Could not size {}", self.path.display()), &e),
            )
        })?;
        let file = Arc::new(file);
        *handle = Some(Arc::clone(&file));
        Ok(file)
    }

    // Counts one range as done and, after the last one, hands the file to the ledger and clears its marker.
    fn range_done(&self, ledger: &Ledger, tracker: &ProgressTracker) {
        if self.ranges_left.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        if let Some(file) = self.handle.lock().take() {
            ledger.complete_in_place(file, self.path.clone());
        }
        if let Some(marker) = &self.marker {
            ledger.clear_marker(marker.clone());
        }
        tracker.file_done(&self.id);
    }
}

pub trait JobHooks: Send + Sync {
    // Returns the run gate whose pause, cancel and hold the job obeys.
    fn gate(&self) -> &RunGate;
    // Returns the progress tracker the job reports to.
    fn tracker(&self) -> &ProgressTracker;
    // Returns the folder the game installs into, used in disk and permission messages.
    fn install_dir(&self) -> &Path;
    // Returns the address to fetch a file from, the original one unless a mirror is chosen.
    fn route(&self, url: &str) -> String {
        url.to_string()
    }
    // Returns a number that changes whenever the chosen mirror changes, zero when there are none.
    fn route_epoch(&self) -> u64 {
        0
    }
    // Tells whether to retry after a server refused a file, answering no unless another mirror is tried.
    fn on_refused(&self, _url: &str) -> bool {
        false
    }
    // Tells whether to retry after a host is down, answering no unless another source is tried.
    fn on_outage(&self, _url: &str) -> bool {
        false
    }
    // Tells whether the publisher's own home server can be reached, which every job must provide.
    fn reaches_home(&self) -> BoxFuture<'static, bool>;
    // Tells whether the host of an address accepts a connection, else whether home can be reached.
    fn can_reach(&self, url: &str) -> BoxFuture<'static, bool> {
        let target = net::host_and_port(url);
        let home = self.reaches_home();
        Box::pin(async move {
            match target {
                Some((host, port)) => net::connects(&host, port).await,
                None => home.await,
            }
        })
    }
    // Hears when the job starts or stops waiting for the network, ignored by default.
    fn network_waiting(&self, _waiting: bool) {}
    // Hears that a file passed its checksum, ignored by default.
    fn verified(&self, _id: &str) {}
    // Turns a file-is-locked error into the message the user sees, unchanged by default.
    fn locked_message(&self, error: &str) -> String {
        error.to_string()
    }
}

#[derive(Debug, Default, Clone)]
pub struct TransferReport {
    pub files: usize,
    pub bytes: u64,
    pub splits: u64,
    pub read_back: u64,
}

struct Seg {
    start: u64,
    state: Mutex<SegState>,
}

struct SegState {
    pos: u64,
    written: u64,
    end: u64,
}

impl Seg {
    // Creates a byte range to download, with nothing fetched or written yet.
    fn new(start: u64, end: u64) -> Arc<Self> {
        Arc::new(Self {
            start,
            state: Mutex::new(SegState {
                pos: start,
                written: start,
                end,
            }),
        })
    }
}

// Blocks while the job is paused and tells whether it may go on, answering no once cancelled.
fn may_go_on(gate: &RunGate) -> bool {
    while gate.is_paused() && !gate.is_cancelled() {
        std::thread::sleep(PAUSE_RECHECK);
    }
    !gate.is_cancelled()
}

struct FileInner {
    segs: Vec<Arc<Seg>>,
    prior: Vec<Span>,
    identity: Option<PartIdentity>,
    handle: Option<Arc<std::fs::File>>,
    token: Option<ProgressToken>,
    sparse: bool,
    preallocated: bool,
    resumed: bool,
}

struct FileRun {
    spec: FileSpec,
    part: PathBuf,
    counter: FileCounter,
    inner: Mutex<FileInner>,
    verifier: Arc<Verifier>,
    segs_left: AtomicUsize,
    restart: AtomicBool,
    ranges_ok: AtomicBool,
    validation_failures: AtomicU32,
    tracked: bool,
    counted: AtomicU64,
}

impl FileRun {
    // Returns the open handle of the file being written, if any.
    fn handle(&self) -> Option<Arc<std::fs::File>> {
        self.inner.lock().handle.clone()
    }

    // Returns the shared file this run writes into in place, or nothing for a part file.
    fn shared(&self) -> Option<&Arc<SharedFile>> {
        match &self.spec.target {
            Target::InPlace(file, _) => Some(file),
            Target::Part => None,
        }
    }

    // Returns where this run's bytes start inside the file it writes to.
    fn base(&self) -> u64 {
        match &self.spec.target {
            Target::InPlace(_, offset) => *offset,
            Target::Part => 0,
        }
    }

    // Sets how many of the file's bytes count as done and moves the progress by the difference.
    fn count(&self, tracker: &ProgressTracker, bytes: u64) {
        let before = self.counted.swap(bytes, Ordering::SeqCst);
        tracker.add_to(&self.counter, bytes as i64 - before as i64);
    }

    // Adds freshly written bytes to the file's done count and the progress.
    fn count_more(&self, tracker: &ProgressTracker, bytes: u64) {
        self.counted.fetch_add(bytes, Ordering::SeqCst);
        tracker.add_to(&self.counter, bytes as i64);
    }

    // Returns the identity the server gave the file, used to resume and to split safely.
    fn identity(&self) -> Option<PartIdentity> {
        self.inner.lock().identity.clone()
    }

    // Tells whether the file may be split for an idle connection, which needs ranges and a checksum or tag.
    fn splittable(&self) -> bool {
        if !self.ranges_ok.load(Ordering::SeqCst) || self.restart.load(Ordering::SeqCst) {
            return false;
        }
        let inner = self.inner.lock();
        inner.preallocated
            && (!self.spec.md5.is_empty()
                || inner.identity.as_ref().is_some_and(|i| i.etag.is_some()))
    }
}

impl InProgress for FileRun {
    // Returns the path of the part file being written.
    fn path(&self) -> &Path {
        &self.part
    }

    // Returns the open handle of the part file, for the ledger's checkpoints.
    fn handle(&self) -> Option<Arc<std::fs::File>> {
        FileRun::handle(self)
    }

    // Captures which bytes are written so the ledger can save them in the sidecar, or nothing when untracked.
    fn snapshot(&self) -> Option<Box<dyn FnOnce() + Send>> {
        if !self.tracked || self.restart.load(Ordering::SeqCst) {
            return None;
        }
        let inner = self.inner.lock();
        let mut spans = inner.prior.clone();
        for seg in &inner.segs {
            let written = seg.state.lock().written;
            spans.push(Span {
                start: seg.start,
                end: written,
            });
        }
        let sidecar = Sidecar {
            size: self.spec.size,
            durable: part::normalize(spans),
            identity: inner.identity.clone(),
        };
        let path = self.spec.path.clone();
        Some(Box::new(move || part::persist_sidecar(&path, &sidecar)))
    }
}

enum Unit {
    Open(Arc<FileRun>),
    Range(Arc<FileRun>, Arc<Seg>),
    Split {
        file: Arc<FileRun>,
        parent: Arc<Seg>,
        at: u64,
        end: u64,
    },
}

// Downloads every file, biggest first, over the job's connections and returns what was fetched.
pub async fn download_files(
    rt: &Arc<TransferRuntime>,
    hooks: Arc<dyn JobHooks>,
    ledger: &Arc<Ledger>,
    mut files: Vec<FileSpec>,
) -> Result<TransferReport, String> {
    let count = files.len();
    create_parent_dirs(&files).await?;
    files.sort_by_key(|f| std::cmp::Reverse(f.size));
    let read_back = Arc::new(AtomicU64::new(0));
    let runs: VecDeque<Unit> = files
        .into_iter()
        .map(|spec| Unit::Open(new_run(spec, &hooks, &read_back)))
        .collect();
    let me = Arc::new(Transfer {
        rt: Arc::clone(rt),
        hooks,
        ledger: Arc::clone(ledger),
        queue: Mutex::new(runs),
        in_flight: Mutex::new(Vec::new()),
        active: AtomicUsize::new(0),
        work: tokio::sync::Notify::new(),
        abort: AtomicBool::new(false),
        failure: Mutex::new(None),
        net_wait: NetWait::default(),
        splits: AtomicU64::new(0),
        read_back,
        bytes: AtomicU64::new(0),
    });

    let checkpoints = tokio::spawn(Arc::clone(ledger).run(rt.config.checkpoint_interval));
    let workers: Vec<_> = (0..rt.connections().max(1))
        .map(|_| {
            let me = Arc::clone(&me);
            tokio::spawn(async move { me.worker().await })
        })
        .collect();
    let mut first_error: Option<String> = None;
    for worker in workers {
        match worker.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                first_error.get_or_insert(e);
            }
            Err(e) => {
                first_error.get_or_insert(format!("download worker panicked: {e}"));
            }
        }
    }
    checkpoints.abort();
    let first_error = me.failure.lock().clone().or(first_error);

    if rt.config.skip_final_checkpoint {
        return Err(first_error.unwrap_or_else(|| "stopped before the final checkpoint".to_string()));
    }

    let sealed = ledger.checkpoint().await.and_then(|()| match ledger.failure() {
        Some(e) => Err(e),
        None => Ok(()),
    });
    if let Some(e) = first_error {
        return Err(e);
    }
    if let Err(e) = sealed {
        return Err(if fsx::classify(&e) == FailureKind::Locked {
            me.hooks.locked_message(&e)
        } else {
            e
        });
    }
    Ok(TransferReport {
        files: count,
        bytes: me.bytes.load(Ordering::Relaxed),
        splits: me.splits.load(Ordering::Relaxed),
        read_back: me.read_back.load(Ordering::Relaxed),
    })
}

// Creates the run for one file, with its part path, progress counter and verifier.
fn new_run(spec: FileSpec, hooks: &Arc<dyn JobHooks>, read_back: &Arc<AtomicU64>) -> Arc<FileRun> {
    let (tracked, part, base) = match &spec.target {
        Target::Part => (
            part::records_identity(spec.size, &spec.md5),
            part::part_path_for(&spec.path),
            0,
        ),
        Target::InPlace(file, offset) => (false, file.path.clone(), *offset),
    };
    Arc::new(FileRun {
        part,
        counter: hooks.tracker().counter(&spec.id),
        verifier: Verifier::new(&spec.md5, base, Arc::clone(read_back), Arc::clone(hooks)),
        inner: Mutex::new(FileInner {
            segs: Vec::new(),
            prior: Vec::new(),
            identity: None,
            handle: None,
            token: None,
            sparse: false,
            preallocated: false,
            resumed: false,
        }),
        segs_left: AtomicUsize::new(0),
        restart: AtomicBool::new(false),
        ranges_ok: AtomicBool::new(false),
        validation_failures: AtomicU32::new(0),
        tracked,
        counted: AtomicU64::new(0),
        spec,
    })
}

// Creates every folder the files go into before the download starts.
async fn create_parent_dirs(files: &[FileSpec]) -> Result<(), String> {
    let mut dirs: Vec<PathBuf> = files
        .iter()
        .filter_map(|f| f.path.parent().map(Path::to_path_buf))
        .collect();
    dirs.sort();
    dirs.dedup();
    tokio::task::spawn_blocking(move || {
        for dir in dirs {
            std::fs::create_dir_all(&dir).map_err(|e| {
                fsx::fmt_io(
                    &format!("Write error: could not create {}", dir.display()),
                    &e,
                )
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("folder task panicked: {e}"))?
}

enum Plan {
    Verified,
    Ranges {
        segs: Vec<Arc<Seg>>,
        prior: Vec<Span>,
        handle: Arc<std::fs::File>,
    },
}

// Checks a complete part left from an earlier run against its checksum and tells whether it is good.
fn check_whole_part(file: &FileRun, hooks: &dyn JobHooks) -> Result<bool, String> {
    let (tracker, size) = (hooks.tracker(), file.spec.size);
    file.count(tracker, size);
    tracker.queue_read_back(size as i64);
    let mut read = 0u64;
    let got = fsx::checksum_file(&file.part, &file.spec.md5, &mut || !may_go_on(hooks.gate()), &mut |n| {
        read += n;
        file.verifier.read_back.fetch_add(n, Ordering::Relaxed);
        tracker.read_back(n);
    });
    tracker.queue_read_back(-(size.saturating_sub(read) as i64));
    let verified = match got {
        Err(e) if e == fsx::CANCELLED_MSG => return Err(CANCELLED.to_string()),
        got => got.is_ok_and(|got| fsx::checksum_matches(&file.spec.md5, &got)),
    };
    if !verified {
        file.count(tracker, 0);
    }
    Ok(verified)
}

// Opens the part file, keeps what an earlier run of the same version left, and lists the missing ranges.
fn plan_file(file: &FileRun, wanted: PartIdentity, preallocate_min: u64, hooks: &dyn JobHooks) -> Result<Plan, String> {
    if let Some(shared) = file.shared() {
        let handle = shared.open()?;
        let mut inner = file.inner.lock();
        inner.handle = Some(Arc::clone(&handle));
        inner.preallocated = true;
        let segs = if file.spec.size > 0 {
            vec![Seg::new(0, file.spec.size)]
        } else {
            Vec::new()
        };
        return Ok(Plan::Ranges {
            segs,
            prior: Vec::new(),
            handle,
        });
    }
    let size = file.spec.size;
    let md5 = file.spec.md5.as_str();
    let path = &file.spec.path;
    let part_len = std::fs::metadata(&file.part).ok().map(|m| m.len());
    let sidecar = part_len.and_then(|_| part::load_sidecar(path, size));
    let mut prior: Vec<Span> = Vec::new();
    let mut identity: Option<PartIdentity> = None;

    match (part_len, sidecar) {
        (Some(len), Some(s))
            if s.durable.iter().all(|span| span.end <= len)
                && s.identity.as_ref().is_none_or(|r| r.matches(&wanted)) =>
        {
            prior = s.durable;
            identity = s.identity;
        }
        (Some(_), Some(_)) => {
            log::info!("{}: the part on disk belongs to another version, starting over.", file.spec.id);
            part::discard_part(path);
        }
        (Some(len), None) if size > 0 && len < size && !md5.is_empty() => {
            let recorded = part::load_identity(path);
            if recorded.as_ref().is_none_or(|r| r.matches(&wanted)) {
                prior.push(Span { start: 0, end: len });
                identity = recorded;
            } else {
                log::info!("{}: the part on disk belongs to another version, starting over.", file.spec.id);
                part::discard_part(path);
            }
        }
        (Some(len), None) if size > 0 && len == size && !md5.is_empty() => {
            if check_whole_part(file, hooks)? {
                return Ok(Plan::Verified);
            }
            part::discard_part(path);
        }
        (Some(_), None) => part::discard_part(path),
        (None, _) => part::remove_sidecar(path),
    }
    prior.retain(|s| s.end > s.start);
    let resumed = !prior.is_empty();

    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(!resumed)
        .open(&file.part)
        .map_err(|e| fsx::fmt_io("Write error", &e))?;
    let mut sparse = false;
    let preallocated = size >= preallocate_min;
    if preallocated {
        let len = handle.metadata().map(|m| m.len()).unwrap_or(0);
        if len < size {
            sparse = part::set_sparse(&handle, true);
            handle
                .set_len(size)
                .map_err(|e| fsx::fmt_io("Write error", &e))?;
        }
    }
    let probe = Sidecar {
        size,
        durable: prior.clone(),
        identity: None,
    };
    let segs: Vec<Arc<Seg>> = probe
        .missing()
        .into_iter()
        .map(|span| Seg::new(span.start, span.end))
        .collect();
    let mut inner = file.inner.lock();
    inner.identity = identity;
    inner.handle = Some(Arc::new(handle));
    inner.sparse = sparse || (preallocated && resumed);
    inner.preallocated = preallocated;
    inner.resumed = resumed;
    Ok(Plan::Ranges {
        segs,
        prior,
        handle: Arc::clone(inner.handle.as_ref().expect("just opened")),
    })
}

struct WriteBehind {
    handle: Arc<std::fs::File>,
    buf: Vec<u8>,
    spare: Option<Vec<u8>>,
    offset: u64,
    pending: Option<tokio::task::JoinHandle<Result<Vec<u8>, String>>>,
}

impl WriteBehind {
    // Creates a write-behind buffer that writes from the given offset.
    fn new(handle: Arc<std::fs::File>, offset: u64) -> Self {
        Self {
            handle,
            buf: Vec::with_capacity(WRITE_BATCH),
            spare: None,
            offset,
            pending: None,
        }
    }

    // Adds received bytes to the buffer and writes it out once a batch is full.
    async fn push(
        &mut self,
        bytes: &[u8],
        transfer: &Arc<Transfer>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
    ) -> Result<(), String> {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() >= WRITE_BATCH {
            self.submit(transfer, file, seg).await?;
        }
        Ok(())
    }

    // Waits for the write in progress to finish and keeps its buffer for reuse.
    async fn wait(&mut self) -> Result<(), String> {
        if let Some(pending) = self.pending.take() {
            let spare = pending
                .await
                .map_err(|e| format!("Write task panicked: {e}"))??;
            self.spare = Some(spare);
        }
        Ok(())
    }

    // Writes the buffered batch on a blocking thread, then records it as written, verified and counted.
    async fn submit(
        &mut self,
        transfer: &Arc<Transfer>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
    ) -> Result<(), String> {
        if self.buf.is_empty() {
            return Ok(());
        }
        self.wait().await?;
        let next = self
            .spare
            .take()
            .map(|mut v| {
                v.clear();
                v
            })
            .unwrap_or_else(|| Vec::with_capacity(WRITE_BATCH));
        let data = std::mem::replace(&mut self.buf, next);
        let offset = self.offset;
        self.offset += data.len() as u64;
        let handle = Arc::clone(&self.handle);
        let file = Arc::clone(file);
        let seg = Arc::clone(seg);
        let transfer = Arc::clone(transfer);
        self.pending = Some(tokio::task::spawn_blocking(move || {
            fsx::write_all_at(&handle, &data, file.base() + offset)
                .map_err(|e| fsx::fmt_io("Write error", &e))?;
            file.verifier.wrote(&handle, offset, &data);
            let len = data.len() as u64;
            seg.state.lock().written = offset + len;
            file.count_more(transfer.hooks.tracker(), len);
            transfer.hooks.tracker().add_disk(len);
            transfer.ledger.note_written(len);
            Ok(data)
        }));
        Ok(())
    }

    // Writes whatever is left in the buffer and waits for every write to land.
    async fn finish(
        mut self,
        transfer: &Arc<Transfer>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
    ) -> Result<(), String> {
        self.submit(transfer, file, seg).await?;
        self.wait().await
    }
}

// Tells whether the response's content range starts at the requested byte.
fn content_range_starts(response: &reqwest::Response, from: u64) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with(&format!("bytes {from}-")))
}

// Tells whether the server says it accepts byte ranges.
fn accepts_ranges(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("bytes"))
}

// Builds the message for a download server that cannot be reached while the internet works.
pub fn host_unreachable_message(host: &str) -> String {
    format!(
        "{HOST_UNREACHABLE} {host}. Your internet connection works, so the server may be down or blocked. Try again later."
    )
}

// Tells whether an error message is the download server unreachable message.
pub fn is_host_outage(message: &str) -> bool {
    message.starts_with(HOST_UNREACHABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::verify::insert_ahead;
    use std::collections::BTreeMap;

    #[test]
    fn ahead_ranges_merge_with_their_neighbours() {
        let mut ahead = BTreeMap::new();
        assert_eq!(insert_ahead(&mut ahead, 10, 20), 10);
        assert_eq!(insert_ahead(&mut ahead, 30, 40), 10);
        assert_eq!(insert_ahead(&mut ahead, 20, 30), 10);
        assert_eq!(ahead.into_iter().collect::<Vec<_>>(), vec![(10, 40)]);
        let mut ahead = BTreeMap::new();
        insert_ahead(&mut ahead, 50, 60);
        insert_ahead(&mut ahead, 10, 20);
        assert_eq!(insert_ahead(&mut ahead, 15, 55), 30, "only the gap between them is new");
        assert_eq!(ahead.into_iter().collect::<Vec<_>>(), vec![(10, 60)]);
    }

    #[test]
    fn a_host_outage_names_the_host_and_is_not_read_as_a_network_blip() {
        let message = host_unreachable_message("cdn.example.com");
        assert!(is_host_outage(&message));
        assert!(message.contains("cdn.example.com"), "{message}");
        assert_eq!(fsx::classify(&message), FailureKind::Other);
    }
}
