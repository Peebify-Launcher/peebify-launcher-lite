// ------------ The Transfer ------------
// One download_files run: the queue of opens, ranges and splits its connections take, each file opened, fetched,
// written and checked, and the mirror moves, pauses and restarts along the way.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use parking_lot::Mutex;

use crate::control::RunGate;
use crate::fsx::{self, FailureKind};
use crate::ledger::{InProgress, Ledger};
use crate::net;
use crate::part::{self, PartIdentity};
use crate::retry::{is_protocol_error, pushes_back, NetWait};
use crate::runtime::{Slot, TransferRuntime};
use super::{
    accepts_ranges, content_range_starts, is_host_outage, plan_file, FileRun, JobHooks, Plan, Seg, Unit, WriteBehind,
    CANCELLED, IDLE_RECHECK, LOGGED_READ_BACK, MAX_VALIDATION_REFETCHES, MIRROR_MOVED, MIRROR_MOVE_MIN_LEFT, PAUSED,
    PROGRESS_RESETS_RETRIES_BYTES, RESTARTING, SPLIT_ALIGN,
};

pub(super) struct Transfer {
    pub(super) rt: Arc<TransferRuntime>,
    pub(super) hooks: Arc<dyn JobHooks>,
    pub(super) ledger: Arc<Ledger>,
    pub(super) queue: Mutex<VecDeque<Unit>>,
    pub(super) in_flight: Mutex<Vec<Arc<FileRun>>>,
    pub(super) active: AtomicUsize,
    pub(super) work: tokio::sync::Notify,
    pub(super) abort: AtomicBool,
    pub(super) failure: Mutex<Option<String>>,
    pub(super) net_wait: NetWait,
    pub(super) splits: AtomicU64,
    pub(super) read_back: Arc<AtomicU64>,
    pub(super) bytes: AtomicU64,
}

enum Opened {
    Done,
    Ranges(Vec<Arc<Seg>>),
}

impl Transfer {
    // Returns the run gate the transfer obeys.
    fn gate(&self) -> &RunGate {
        self.hooks.gate()
    }

    // Tells whether the job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.gate().is_cancelled()
    }

    // Records the first failure, stops the other workers and wakes the idle ones.
    fn fail(&self, error: String) {
        self.failure.lock().get_or_insert(error);
        self.abort.store(true, Ordering::SeqCst);
        self.work.notify_waiters();
    }

    // Puts a unit of work at the front of the queue and wakes a worker.
    fn push_front(&self, unit: Unit) {
        self.queue.lock().push_front(unit);
        self.work.notify_waiters();
    }

    // Puts a unit of work at the back of the queue and wakes a worker.
    fn push_back(&self, unit: Unit) {
        self.queue.lock().push_back(unit);
        self.work.notify_waiters();
    }

    // Takes units from the queue, or splits a busy file when it is empty, until every file is done.
    pub(super) async fn worker(self: Arc<Self>) -> Result<(), String> {
        loop {
            if self.abort.load(Ordering::SeqCst) {
                return Ok(());
            }
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if self.gate().is_stopped() {
                self.gate().wait_while_stopped().await;
                continue;
            }
            let notified = self.work.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let unit = self.queue.lock().pop_front().or_else(|| self.split_candidate());
            let Some(unit) = unit else {
                if self.active.load(Ordering::SeqCst) == 0 && self.queue.lock().is_empty() {
                    self.work.notify_waiters();
                    return Ok(());
                }
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(IDLE_RECHECK) => {}
                }
                continue;
            };
            self.active.fetch_add(1, Ordering::SeqCst);
            let outcome = self.run_unit(unit).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            self.work.notify_waiters();
            if let Err(e) = outcome {
                if e != CANCELLED {
                    self.fail(e.clone());
                }
                return Err(e);
            }
        }
    }

    // Runs one unit of work: opening a file, downloading a range, or taking over half of one.
    async fn run_unit(self: &Arc<Self>, unit: Unit) -> Result<(), String> {
        match unit {
            Unit::Open(file) => {
                match self.open(&file).await? {
                    Opened::Done => Ok(()),
                    Opened::Ranges(mut segs) => {
                        self.in_flight.lock().push(Arc::clone(&file));
                        let first = segs.remove(0);
                        for seg in segs {
                            self.push_back(Unit::Range(Arc::clone(&file), seg));
                        }
                        self.run_range(&file, &first, None).await
                    }
                }
            }
            Unit::Range(file, seg) => self.run_range(&file, &seg, None).await,
            Unit::Split {
                file,
                parent,
                at,
                end,
            } => self.run_split(&file, &parent, at, end).await,
        }
    }

    // Plans a file from what is on disk and either finishes it or returns the ranges still to fetch.
    async fn open(self: &Arc<Self>, file: &Arc<FileRun>) -> Result<Opened, String> {
        let url = self.hooks.route(&file.spec.url);
        let wanted = PartIdentity::expected(&url, file.spec.size, &file.spec.md5);
        let preallocate_min = self.rt.config.preallocate_min;
        let (me, hooks) = (Arc::clone(file), Arc::clone(&self.hooks));
        let plan = tokio::task::spawn_blocking(move || plan_file(&me, wanted, preallocate_min, hooks.as_ref()))
            .await
            .map_err(|e| format!("open task panicked: {e}"))??;
        match plan {
            Plan::Verified => {
                log::info!("{}: a complete verified download is already on disk, finishing it.", file.spec.id);
                file.count(self.hooks.tracker(), file.spec.size);
                self.finish(file, true).await;
                Ok(Opened::Done)
            }
            Plan::Ranges { segs, prior, handle } => {
                let done: u64 = prior.iter().map(|s| s.end - s.start).sum();
                if done > 0 {
                    log::info!(
                        "{}: resuming with {done} of {} bytes already on disk.",
                        file.spec.id,
                        file.spec.size
                    );
                    self.hooks.tracker().reset_speed_baseline();
                }
                file.count(self.hooks.tracker(), done);
                file.verifier.on_disk(&handle, &prior);
                file.segs_left.store(segs.len(), Ordering::SeqCst);
                {
                    let mut inner = file.inner.lock();
                    inner.segs = segs.clone();
                    inner.prior = prior;
                }
                if file.tracked {
                    let token = self.ledger.track(Arc::clone(file) as Arc<dyn InProgress>);
                    file.inner.lock().token = Some(token);
                }
                if segs.is_empty() {
                    file.segs_left.store(1, Ordering::SeqCst);
                    self.range_ended(file).await?;
                    return Ok(Opened::Done);
                }
                Ok(Opened::Ranges(segs))
            }
        }
    }

    // Downloads one range to the end, handling retries, mirrors, pauses, disk errors and lost network.
    async fn run_range(
        self: &Arc<Self>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
        mut opened: Option<(reqwest::Response, String, Slot, Slot)>,
    ) -> Result<(), String> {
        let mut attempt = 0u32;
        let mut share_failures = 0u32;
        loop {
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if self.abort.load(Ordering::SeqCst) || file.restart.load(Ordering::SeqCst) {
                break;
            }
            if opened.is_none() && self.gate().is_stopped() {
                self.gate().wait_while_stopped().await;
                continue;
            }
            let (from, end) = {
                let mut st = seg.state.lock();
                st.pos = st.written;
                (st.written, st.end)
            };
            if from >= end {
                break;
            }
            let epoch = self.gate().transfer_epoch();
            let url = match &opened {
                Some((_, url, _, _)) => url.clone(),
                None => self.hooks.route(&file.spec.url),
            };
            let outcome = self.fetch(file, seg, &url, opened.take()).await;
            let advanced = seg.state.lock().written.saturating_sub(from);
            let e = match outcome {
                Ok(()) => {
                    self.net_wait.clear(&url);
                    self.rt.host_ok(&net::url_host(&url));
                    continue;
                }
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if e == RESTARTING {
                break;
            }
            if e == MIRROR_MOVED {
                log::info!("{} continues on {}.", file.spec.id, net::url_host(&self.hooks.route(&file.spec.url)));
                continue;
            }
            if advanced >= PROGRESS_RESETS_RETRIES_BYTES {
                self.net_wait.clear(&url);
            }
            if net::permanent_client_status(&e).is_some() {
                if self.hooks.on_refused(&url) {
                    log::warn!("{} refused {} ({e}), trying another mirror.", net::url_host(&url), file.spec.id);
                    continue;
                }
                log::warn!("Download of {} refused by the server, not retrying: {e}", file.spec.id);
                return Err(e);
            }
            if is_host_outage(&e) {
                if self.hooks.on_outage(&url) {
                    self.hooks.tracker().reset_speed_baseline();
                    continue;
                }
                return Err(e);
            }
            let kind = fsx::classify(&e);
            if kind == FailureKind::DiskFull {
                if let Some(hint) = fsx::fat_limit_message(&file.spec.path, file.spec.size) {
                    return Err(format!("{hint} ({e})"));
                }
                return Err(format!(
                    "Not enough disk space while downloading {}. Free up space and try again. ({e})",
                    file.spec.id
                ));
            }
            if kind == FailureKind::AccessDenied {
                return Err(format!("{} ({e})", fsx::not_writable_message(self.hooks.install_dir())));
            }
            if kind == FailureKind::ShareLost {
                share_failures += 1;
                if share_failures < fsx::SHARE_LOST_ATTEMPTS {
                    log::warn!(
                        "The drive holding {} stopped responding ({share_failures}/{}), trying again: {e}",
                        file.spec.id,
                        fsx::SHARE_LOST_ATTEMPTS
                    );
                    tokio::time::sleep(net::retry_delay(share_failures, self.rt.config.retry_base_ms)).await;
                    continue;
                }
            }
            if let Some(message) =
                fsx::drive_failure_message(kind, self.hooks.install_dir(), &file.spec.path, file.spec.size)
            {
                return Err(format!("{message} ({e})"));
            }
            if self.gate().is_stopped() {
                self.gate().wait_while_stopped().await;
                continue;
            }
            if self.gate().transfer_epoch() != epoch || e == PAUSED {
                log::info!("Download of {} was interrupted by a pause, retrying without counting it: {e}", file.spec.id);
                continue;
            }
            if pushes_back(&e) {
                self.rt.host_overloaded(&net::url_host(&url));
            }
            if is_protocol_error(&e) {
                self.rt.prefer_multiplexed(&net::url_host(&url));
            }
            if kind == FailureKind::Network && !self.hooks.can_reach(&url).await {
                if let Err(waited) = self.net_wait.wait(&self.rt, self.hooks.as_ref(), &url).await {
                    if is_host_outage(&waited) && self.hooks.on_outage(&url) {
                        self.hooks.tracker().reset_speed_baseline();
                        continue;
                    }
                    return Err(waited);
                }
                self.hooks.tracker().reset_speed_baseline();
                continue;
            }
            if advanced >= PROGRESS_RESETS_RETRIES_BYTES && attempt > 0 {
                log::info!(
                    "{} advanced {advanced} bytes before failing, so its retry count starts over.",
                    file.spec.id
                );
                attempt = 0;
            }
            attempt += 1;
            if attempt >= self.rt.config.max_retries {
                return Err(e);
            }
            log::warn!("Download attempt {attempt} for {} failed: {e}. Retrying...", file.spec.id);
            tokio::time::sleep(net::retry_delay(attempt, self.rt.config.retry_base_ms)).await;
        }
        self.range_ended(file).await
    }

    // Takes over the second half of a busy range, giving up quietly when the server will not allow it.
    async fn run_split(
        self: &Arc<Self>,
        file: &Arc<FileRun>,
        parent: &Arc<Seg>,
        at: u64,
        end: u64,
    ) -> Result<(), String> {
        let url = self.hooks.route(&file.spec.url);
        let host = net::url_host(&url);
        let Some((host_slot, slot)) = self.slots(&host).await else {
            return Ok(());
        };
        let request = self.request(file, &url, at, end, true);
        let Ok(response) = request.send().await else {
            return Ok(());
        };
        if response.status().as_u16() != 206
            || !content_range_starts(&response, file.spec.source_offset + at)
        {
            if response.status().as_u16() == 200 {
                file.ranges_ok.store(false, Ordering::SeqCst);
            }
            return Ok(());
        }
        {
            let mut st = parent.state.lock();
            if st.end != end || st.pos > at || file.restart.load(Ordering::SeqCst) {
                return Ok(());
            }
            st.end = at;
            file.segs_left.fetch_add(1, Ordering::SeqCst);
        }
        let child = Seg::new(at, end);
        file.inner.lock().segs.push(Arc::clone(&child));
        self.splits.fetch_add(1, Ordering::Relaxed);
        log::debug!("{}: a free connection took bytes {at}..{end}.", file.spec.id);
        self.run_range(file, &child, Some((response, url, host_slot, slot))).await
    }

    // Picks the range with the most bytes left and its aligned midpoint, or nothing when none is big enough.
    #[allow(clippy::type_complexity)]
    fn split_candidate(&self) -> Option<Unit> {
        let min_left = self.rt.config.split_min_left;
        let files = self.in_flight.lock().clone();
        let mut best: Option<(u64, Arc<FileRun>, Arc<Seg>, u64, u64)> = None;
        for file in files {
            if !file.splittable() {
                continue;
            }
            let segs = file.inner.lock().segs.clone();
            for seg in segs {
                let (pos, end) = {
                    let st = seg.state.lock();
                    (st.pos, st.end)
                };
                let left = end.saturating_sub(pos);
                if left > min_left && best.as_ref().is_none_or(|b| left > b.0) {
                    let mid = (pos + left / 2).div_ceil(SPLIT_ALIGN) * SPLIT_ALIGN;
                    if mid > pos && mid < end {
                        best = Some((left, Arc::clone(&file), seg, mid, end));
                    }
                }
            }
        }
        best.map(|(_, file, parent, at, end)| Unit::Split { file, parent, at, end })
    }

    // Waits for a connection slot to the host, giving up when the job is cancelled or aborted.
    async fn slots(&self, host: &str) -> Option<(Slot, Slot)> {
        let wait = self.rt.connection(host);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                slots = &mut wait => return Some(slots),
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if self.is_cancelled() || self.abort.load(Ordering::SeqCst) {
                        return None;
                    }
                }
            }
        }
    }

    // Builds the request for a file, with a range header and, without a checksum, a changed-file guard.
    fn request(&self, file: &FileRun, url: &str, from: u64, end: u64, ranged: bool) -> reqwest::RequestBuilder {
        let host = net::url_host(url);
        let mut request = self.rt.client_for(&host).get(url);
        if ranged {
            let offset = file.spec.source_offset;
            request = request.header(
                reqwest::header::RANGE,
                format!("bytes={}-{}", offset + from, offset + end - 1),
            );
            if file.spec.md5.is_empty() {
                let wanted = PartIdentity::expected(url, file.spec.size, "");
                if let Some(validator) = file
                    .identity()
                    .filter(|r| r.same_host(&wanted))
                    .as_ref()
                    .and_then(PartIdentity::if_range)
                {
                    request = request.header(reqwest::header::IF_RANGE, validator);
                }
            }
        }
        request
    }

    // Sends the request for a range, checks the server answered with the right part, and streams it to disk.
    async fn fetch(
        self: &Arc<Self>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
        url: &str,
        opened: Option<(reqwest::Response, String, Slot, Slot)>,
    ) -> Result<(), String> {
        let (from, end) = {
            let st = seg.state.lock();
            (st.pos, st.end)
        };
        let (response, slots) = match opened {
            Some((response, _, host_slot, slot)) => (response, (host_slot, slot)),
            None => {
                let host = net::url_host(url);
                let Some(slots) = self.slots(&host).await else {
                    return Err(CANCELLED.to_string());
                };
                let whole = from == 0
                    && end == file.spec.size
                    && file.spec.source_offset == 0
                    && file.shared().is_none()
                    && !file.inner.lock().resumed
                    && file.segs_left.load(Ordering::SeqCst) == 1;
                let offset = file.spec.source_offset;
                let response = self
                    .request(file, url, from, end, !whole)
                    .send()
                    .await
                    .map_err(|e| format!("Request error: {}", net::describe(&e)))?;
                let status = response.status().as_u16();
                net::note_protocol(url, response.version());
                match status {
                    200 if whole => {}
                    206 if !whole && content_range_starts(&response, offset + from) => {}
                    206 if !whole => {
                        self.restart_file(file, "the server sent an unexpected Content-Range");
                        return Err(format!("Server sent an unexpected Content-Range for {}", file.spec.id));
                    }
                    200 if file.shared().is_some() || offset > 0 => {
                        if !(offset == 0 && from == 0 && response.content_length() == Some(end)) {
                            return Err(format!(
                                "The download server sent the whole file instead of the requested part of {} ({url}).",
                                file.spec.id
                            ));
                        }
                    }
                    200 => {
                        file.ranges_ok.store(false, Ordering::SeqCst);
                        log::info!("Server ignored Range for {}, restarting the file.", file.spec.id);
                        self.restart_file(file, "the server ignored the range");
                        return Err(RESTARTING.to_string());
                    }
                    416 => {
                        self.restart_file(file, "the server could not continue it");
                        return Err(format!(
                            "The server could not continue {} from where it stopped, so it starts over.",
                            file.spec.id
                        ));
                    }
                    _ => return Err(format!("HTTP Error: {status} for URL {url}")),
                }
                if status == 206 || accepts_ranges(&response) {
                    file.ranges_ok.store(true, Ordering::SeqCst);
                    self.work.notify_waiters();
                }
                if from == 0 || file.identity().is_none() {
                    let identity = PartIdentity::expected(url, file.spec.size, &file.spec.md5)
                        .with_validators(response.headers());
                    let mut inner = file.inner.lock();
                    if inner.identity.is_none() || from == 0 {
                        inner.identity = Some(identity);
                    }
                }
                (response, slots)
            }
        };
        self.pump(file, seg, url, response, slots, end).await
    }

    // Streams a response into the file through the write-behind buffer, stopping on pause, stall or move.
    async fn pump(
        self: &Arc<Self>,
        file: &Arc<FileRun>,
        seg: &Arc<Seg>,
        url: &str,
        response: reqwest::Response,
        slots: (Slot, Slot),
        requested_end: u64,
    ) -> Result<(), String> {
        let handle = file.handle().ok_or("Write error: the part file is not open")?;
        let mut writer = WriteBehind::new(Arc::clone(&handle), seg.state.lock().pos);
        let mut stream = response.bytes_stream();
        let mut epoch = self.hooks.route_epoch();
        let stall = self.rt.config.stall_timeout;
        let mut failure: Option<String> = None;
        loop {
            if self.is_cancelled() {
                failure = Some(CANCELLED.to_string());
                break;
            }
            if file.restart.load(Ordering::SeqCst) {
                failure = Some(RESTARTING.to_string());
                break;
            }
            if self.gate().is_stopped() {
                failure = Some(PAUSED.to_string());
                break;
            }
            let chunk = match tokio::time::timeout(stall, stream.next()).await {
                Err(_) => {
                    if self.gate().is_stopped() {
                        continue;
                    }
                    log::warn!(
                        "Stream for {} stalled for {}ms, tearing down to retry.",
                        file.spec.id,
                        stall.as_millis()
                    );
                    failure = Some("Download stalled. The connection went idle.".to_string());
                    break;
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    failure = Some(format!("Stream error: {}", net::describe(&e)));
                    break;
                }
                Ok(Some(Ok(chunk))) => chunk,
            };
            self.rt.limiter.consume(chunk.len() as u64).await;
            self.hooks.tracker().add_network(chunk.len() as u64);
            let (take, cut) = {
                let mut st = seg.state.lock();
                let room = st.end.saturating_sub(st.pos);
                let len = chunk.len() as u64;
                if len > room && st.end >= requested_end {
                    failure = Some(format!(
                        "Server sent more bytes than requested for {}",
                        file.spec.id
                    ));
                    (0, true)
                } else {
                    let take = len.min(room);
                    st.pos += take;
                    (take as usize, take < len || st.pos >= st.end)
                }
            };
            if take > 0 {
                if let Err(e) = writer.push(&chunk[..take], self, file, seg).await {
                    failure = Some(e);
                    break;
                }
            }
            if cut {
                break;
            }
            let route_epoch = self.hooks.route_epoch();
            if route_epoch != epoch {
                epoch = route_epoch;
                let left = {
                    let st = seg.state.lock();
                    st.end.saturating_sub(st.pos)
                };
                if left > MIRROR_MOVE_MIN_LEFT && self.hooks.route(&file.spec.url) != url {
                    failure = Some(MIRROR_MOVED.to_string());
                    break;
                }
            }
        }
        drop(stream);
        drop(slots);
        let flushed = writer.finish(self, file, seg).await;
        if let Some(e) = failure {
            return Err(e);
        }
        flushed?;
        let st = seg.state.lock();
        if st.written < st.end {
            return Err(format!(
                "Stream error: the connection closed early ({} of {} bytes of {})",
                st.written - seg.start,
                st.end - seg.start,
                file.spec.id
            ));
        }
        Ok(())
    }

    // Counts one range as ended and, after the last, finishes the file or starts it over.
    async fn range_ended(self: &Arc<Self>, file: &Arc<FileRun>) -> Result<(), String> {
        if file.segs_left.fetch_sub(1, Ordering::SeqCst) != 1 {
            return Ok(());
        }
        if self.abort.load(Ordering::SeqCst) || self.is_cancelled() {
            return Ok(());
        }
        if file.restart.load(Ordering::SeqCst) {
            self.reset_file(file).await;
            return Ok(());
        }
        self.finish(file, false).await;
        Ok(())
    }

    // Checks the finished file by checksum or size and hands it to the ledger, or fetches it again.
    async fn finish(self: &Arc<Self>, file: &Arc<FileRun>, already_verified: bool) {
        self.in_flight.lock().retain(|f| !Arc::ptr_eq(f, file));
        let size = file.spec.size;
        let handle = file.handle();
        let hashed = if already_verified {
            true
        } else if file.verifier.enabled() {
            let left = file.verifier.left();
            let started = std::time::Instant::now();
            if left >= LOGGED_READ_BACK {
                log::info!(
                    "{}: every byte is in, {:.2} GB that came out of order is read back to finish its checksum.",
                    file.spec.id,
                    left as f64 / f64::from(1u32 << 30)
                );
            }
            let got = file.verifier.finish(handle.clone(), size).await;
            if self.is_cancelled() {
                log::info!("{}: the checksum was stopped by a cancel, the part stays for a resume.", file.spec.id);
                return;
            }
            if left >= LOGGED_READ_BACK {
                log::info!("{}: read back and checked in {:.1}s.", file.spec.id, started.elapsed().as_secs_f64());
            }
            match got {
                Some(got) if fsx::checksum_matches(&file.spec.md5, &got) => true,
                got => {
                    let got = got.unwrap_or_else(|| "an incomplete hash".to_string());
                    log::warn!(
                        "{} failed its checksum: expected {}, got {got}, {size} bytes from {}.",
                        file.spec.id,
                        file.spec.md5,
                        net::url_host(&self.hooks.route(&file.spec.url))
                    );
                    self.validation_failed(file).await;
                    return;
                }
            }
        } else if file.shared().is_some() {
            false
        } else {
            let len = handle
                .as_ref()
                .and_then(|h| h.metadata().ok())
                .map_or(0, |m| m.len());
            if len != size {
                log::warn!("{} is {len} bytes after download, expected {size}.", file.spec.id);
                self.validation_failed(file).await;
                return;
            }
            false
        };
        if let Some(shared) = file.shared() {
            file.inner.lock().handle = None;
            shared.range_done(&self.ledger, self.hooks.tracker());
            self.bytes.fetch_add(size, Ordering::Relaxed);
            return;
        }
        let (handle, token) = {
            let mut inner = file.inner.lock();
            if inner.sparse {
                if let Some(h) = inner.handle.as_ref() {
                    part::set_sparse(h, false);
                }
            }
            (inner.handle.take(), inner.token.take())
        };
        drop(token);
        let path = file.spec.path.clone();
        self.ledger.complete_part(
            handle,
            file.part.clone(),
            file.spec.path.clone(),
            file.spec.live,
            move || {
                part::remove_sidecar(&path);
                part::remove_identity(&path);
            },
        );
        if hashed {
            self.hooks.verified(&file.spec.id);
        }
        self.hooks.tracker().file_done(&file.spec.id);
        self.bytes.fetch_add(size, Ordering::Relaxed);
    }

    // Downloads a file again after a failed check, failing the job once it has failed too often.
    async fn validation_failed(self: &Arc<Self>, file: &Arc<FileRun>) {
        let failures = file.validation_failures.fetch_add(1, Ordering::SeqCst) + 1;
        if failures > MAX_VALIDATION_REFETCHES {
            self.fail(format!(
                "The server sent a copy of {} that does not match its checksum. Try again later.",
                file.spec.id
            ));
            return;
        }
        log::warn!(
            "{} failed validation ({failures}/{MAX_VALIDATION_REFETCHES}), downloading it again.",
            file.spec.id
        );
        file.restart.store(true, Ordering::SeqCst);
        tokio::time::sleep(net::retry_delay(1, self.rt.config.retry_base_ms)).await;
        self.reset_file(file).await;
    }

    // Marks a file to start over, logging the reason the first time.
    fn restart_file(&self, file: &FileRun, why: &str) {
        if !file.restart.swap(true, Ordering::SeqCst) {
            log::info!("{}: starting the file over because {why}.", file.spec.id);
        }
    }

    // Throws away a file's progress and part and puts it back at the front of the queue.
    async fn reset_file(self: &Arc<Self>, file: &Arc<FileRun>) {
        self.in_flight.lock().retain(|f| !Arc::ptr_eq(f, file));
        let (handle, token) = {
            let mut inner = file.inner.lock();
            inner.segs.clear();
            inner.prior.clear();
            inner.identity = None;
            inner.resumed = false;
            inner.sparse = false;
            inner.preallocated = false;
            (inner.handle.take(), inner.token.take())
        };
        drop(token);
        drop(handle);
        let _ = file.verifier.finish(None, 0).await;
        file.verifier.reset();
        if file.shared().is_none() {
            let path = file.spec.path.clone();
            let _ = tokio::task::spawn_blocking(move || part::discard_part(&path)).await;
        }
        file.count(self.hooks.tracker(), 0);
        file.restart.store(false, Ordering::SeqCst);
        self.push_front(Unit::Open(Arc::clone(file)));
    }

}
