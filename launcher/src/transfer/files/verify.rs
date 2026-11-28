// ------------ Verifying As It Lands ------------
// Hashes each file's bytes in order as its segments write them, keeps the ranges that landed ahead of the hash and
// reads them back from the part file when the hash catches up.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::fsx::{self, ContentHasher};
use crate::part::Span;
use super::{may_go_on, JobHooks};

#[derive(Default)]
struct VerifierState {
    hasher: Option<ContentHasher>,
    busy: bool,
    watermark: u64,
    ahead: BTreeMap<u64, u64>,
}

pub(super) struct Verifier {
    expected: String,
    base: u64,
    state: Mutex<VerifierState>,
    catch_ups: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub(super) read_back: Arc<AtomicU64>,
    queued: AtomicU64,
    hooks: Arc<dyn JobHooks>,
}

impl Verifier {
    // Creates the checksum verifier for a file, disabled when the file has no expected checksum.
    pub(super) fn new(expected: &str, base: u64, read_back: Arc<AtomicU64>, hooks: Arc<dyn JobHooks>) -> Arc<Self> {
        let v = Arc::new(Self {
            expected: expected.to_string(),
            base,
            state: Mutex::new(VerifierState::default()),
            catch_ups: Mutex::new(Vec::new()),
            read_back,
            queued: AtomicU64::new(0),
            hooks,
        });
        v.reset();
        v
    }

    // Tells whether the file has a checksum to verify.
    pub(super) fn enabled(&self) -> bool {
        !self.expected.is_empty()
    }

    // Starts the checksum over and takes the queued read-back bytes off the progress.
    pub(super) fn reset(&self) {
        let mut s = self.state.lock();
        *s = VerifierState::default();
        if self.enabled() {
            s.hasher = Some(ContentHasher::for_expected(&self.expected));
        }
        let queued = self.queued.swap(0, Ordering::SeqCst);
        self.hooks.tracker().queue_read_back(-(queued as i64));
    }

    // Queues a byte range to read back for the checksum and adds it to the read-back progress.
    fn queue(&self, s: &mut VerifierState, start: u64, end: u64) {
        let added = insert_ahead(&mut s.ahead, start, end);
        self.queued.fetch_add(added, Ordering::SeqCst);
        self.hooks.tracker().queue_read_back(added as i64);
    }

    // Counts bytes read back for the checksum in the totals and the progress.
    fn hashed_back(&self, bytes: u64) {
        self.queued.fetch_sub(bytes, Ordering::SeqCst);
        self.read_back.fetch_add(bytes, Ordering::Relaxed);
        self.hooks.tracker().read_back(bytes);
    }

    // Returns how many bytes are still waiting to be read back for the checksum.
    pub(super) fn left(&self) -> u64 {
        self.queued.load(Ordering::SeqCst)
    }

    // Queues the ranges already on disk from an earlier run for the checksum.
    pub(super) fn on_disk(self: &Arc<Self>, file: &Arc<std::fs::File>, spans: &[Span]) {
        if !self.enabled() {
            return;
        }
        let mut s = self.state.lock();
        for span in spans {
            self.queue(&mut s, span.start, span.end);
        }
        self.maybe_catch_up(s, file);
    }

    // Hashes freshly written bytes when they continue the hashed run, else queues them to read back later.
    pub(super) fn wrote(self: &Arc<Self>, file: &Arc<std::fs::File>, offset: u64, data: &[u8]) {
        if !self.enabled() || data.is_empty() {
            return;
        }
        let end = offset + data.len() as u64;
        let mut s = self.state.lock();
        if !s.busy && offset == s.watermark {
            if let Some(h) = s.hasher.as_mut() {
                h.update(data);
            }
            s.watermark = end;
        } else if end > s.watermark {
            let start = offset.max(s.watermark);
            self.queue(&mut s, start, end);
        }
        self.maybe_catch_up(s, file);
    }

    // Starts a background read-back when the next queued range continues the hashed run.
    fn maybe_catch_up(
        self: &Arc<Self>,
        mut s: parking_lot::MutexGuard<'_, VerifierState>,
        file: &Arc<std::fs::File>,
    ) {
        if s.busy || s.ahead.first_key_value().map(|(k, _)| *k) != Some(s.watermark) {
            return;
        }
        s.busy = true;
        drop(s);
        let me = Arc::clone(self);
        let file = Arc::clone(file);
        let handle = tokio::task::spawn_blocking(move || me.catch_up(&file));
        self.catch_ups.lock().push(handle);
    }

    // Reads back queued ranges in order and hashes them, stopping on cancel and dropping the hash on error.
    fn catch_up(&self, file: &std::fs::File) {
        let mut hasher = self.state.lock().hasher.take();
        loop {
            let next = {
                let mut s = self.state.lock();
                let watermark = s.watermark;
                match s.ahead.first_key_value().map(|(k, v)| (*k, *v)) {
                    Some((start, end)) if start == watermark => {
                        s.ahead.remove(&start);
                        Some((start, end))
                    }
                    _ => {
                        s.hasher = hasher.take();
                        s.busy = false;
                        None
                    }
                }
            };
            let Some((start, end)) = next else {
                return;
            };
            let (at, read) = fsx::with_hash_buf(|buf| {
                let mut at = start;
                while at < end {
                    if !may_go_on(self.hooks.gate()) {
                        return (at, Ok(false));
                    }
                    let n = ((end - at) as usize).min(buf.len());
                    if let Err(e) = fsx::read_exact_at(file, &mut buf[..n], self.base + at) {
                        return (at, Err(e));
                    }
                    if let Some(h) = hasher.as_mut() {
                        h.update(&buf[..n]);
                    }
                    at += n as u64;
                    self.hashed_back(n as u64);
                }
                (at, Ok(true))
            });
            let mut s = self.state.lock();
            match read {
                Ok(true) => s.watermark = end,
                Ok(false) => {
                    s.watermark = at;
                    insert_ahead(&mut s.ahead, at, end);
                    s.hasher = hasher.take();
                    s.busy = false;
                    return;
                }
                Err(e) => {
                    log::warn!("Could not read back bytes to verify them: {e}");
                    s.hasher = None;
                    s.busy = false;
                    return;
                }
            }
        }
    }

    // Waits for every read-back and returns the file's checksum, or nothing when some bytes were never hashed.
    pub(super) async fn finish(self: &Arc<Self>, file: Option<Arc<std::fs::File>>, size: u64) -> Option<String> {
        loop {
            let pending: Vec<_> = std::mem::take(&mut *self.catch_ups.lock());
            if pending.is_empty() {
                break;
            }
            for handle in pending {
                let _ = handle.await;
            }
        }
        if let Some(file) = file {
            let me = Arc::clone(self);
            let _ = tokio::task::spawn_blocking(move || {
                let busy = {
                    let mut s = me.state.lock();
                    let ready = !s.busy
                        && s.ahead.first_key_value().map(|(k, _)| *k) == Some(s.watermark);
                    if ready {
                        s.busy = true;
                    }
                    ready
                };
                if busy {
                    me.catch_up(&file);
                }
            })
            .await;
        }
        let mut s = self.state.lock();
        if s.watermark != size || !s.ahead.is_empty() {
            return None;
        }
        s.hasher.take().map(ContentHasher::finish)
    }
}

// Adds a range to the read-back queue, merging neighbours, and returns how many new bytes it added.
pub(super) fn insert_ahead(ahead: &mut BTreeMap<u64, u64>, mut start: u64, mut end: u64) -> u64 {
    let mut merged = 0;
    if let Some((&prev_start, &prev_end)) = ahead.range(..=start).next_back() {
        if prev_end >= start {
            start = prev_start;
            end = end.max(prev_end);
            merged += prev_end - prev_start;
            ahead.remove(&prev_start);
        }
    }
    while let Some((&next_start, &next_end)) = ahead.range(start..).next() {
        if next_start > end {
            break;
        }
        end = end.max(next_end);
        merged += next_end - next_start;
        ahead.remove(&next_start);
    }
    ahead.insert(start, end);
    (end - start).saturating_sub(merged)
}
