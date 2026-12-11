// ------------ Chunk, Package And Range Fetches ------------
// The fetches that are not a file list: small whole bodies such as Sophon chunks handed to a sink, one package of
// unknown size written to a file, and byte ranges of a remote archive read on demand.

use std::collections::VecDeque;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use crate::files::{is_host_outage, JobHooks, CANCELLED};
use crate::fsx::{self, FailureKind};
use crate::ledger::{Ledger, Sealed};
use crate::net;
use crate::net::{is_protocol_error, next_attempt, pushes_back, NetWait};
use crate::part::PartIdentity;
use crate::runtime::{Slot, TransferRuntime};

// ------------ Chunk Transfers ------------
// Fetches small whole bodies such as Sophon chunks and hands each one to a sink that decodes and writes it, off the connection.

const MEMORY_BUDGET_MIB: u32 = 256;
const MAX_REFETCHES: u32 = 3;
const IDLE_RECHECK: Duration = Duration::from_millis(200);

pub struct ChunkSpec {
    pub id: Arc<str>,
    pub url: String,
    pub size_hint: u64,
}

#[derive(Debug)]
pub enum ChunkError {
    Corrupt(String),
    Fatal(String),
}

pub trait ChunkSink: Send + Sync + 'static {
    // Decodes and writes one fetched chunk body, saying whether it was damaged and worth fetching again.
    fn accept(&self, index: usize, body: bytes::Bytes) -> Result<(), ChunkError>;
}

#[derive(Debug, Default, Clone)]
pub struct ChunkReport {
    pub chunks: usize,
    pub bytes: u64,
    pub refetched: u64,
}

struct Retry {
    index: usize,
    corrupt: u32,
}

struct Chunks {
    rt: Arc<TransferRuntime>,
    hooks: Arc<dyn JobHooks>,
    specs: Vec<ChunkSpec>,
    sink: Arc<dyn ChunkSink>,
    next: AtomicUsize,
    retries: Mutex<VecDeque<Retry>>,
    pending: AtomicUsize,
    settled: tokio::sync::Notify,
    memory: Arc<Semaphore>,
    cpu: Arc<Semaphore>,
    abort: AtomicBool,
    failure: Mutex<Option<String>>,
    net_wait: NetWait,
    bytes: AtomicU64,
    refetched: AtomicU64,
    max_bytes: u64,
}

// Fetches every chunk over the job's connections, hands each to the sink, then seals the ledger.
pub async fn fetch_chunks(
    rt: &Arc<TransferRuntime>,
    hooks: Arc<dyn JobHooks>,
    ledger: &Arc<Ledger>,
    specs: Vec<ChunkSpec>,
    sink: Arc<dyn ChunkSink>,
    max_bytes: u64,
) -> Result<(ChunkReport, Sealed), String> {
    let count = specs.len();
    let cpu = crate::runtime::cores().clamp(2, 8);
    let me = Arc::new(Chunks {
        rt: Arc::clone(rt),
        hooks,
        specs,
        sink,
        next: AtomicUsize::new(0),
        retries: Mutex::new(VecDeque::new()),
        pending: AtomicUsize::new(0),
        settled: tokio::sync::Notify::new(),
        memory: Arc::new(Semaphore::new(MEMORY_BUDGET_MIB as usize)),
        cpu: Arc::new(Semaphore::new(cpu)),
        abort: AtomicBool::new(false),
        failure: Mutex::new(None),
        net_wait: NetWait::default(),
        bytes: AtomicU64::new(0),
        refetched: AtomicU64::new(0),
        max_bytes,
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
                first_error.get_or_insert(format!("chunk worker panicked: {e}"));
            }
        }
    }
    me.drain().await;
    checkpoints.abort();
    let first_error = me.failure.lock().clone().or(first_error);
    if rt.config.skip_final_checkpoint {
        return Err(first_error.unwrap_or_else(|| "stopped before the final checkpoint".to_string()));
    }
    let sealed = ledger.seal().await;
    if let Some(e) = first_error {
        return Err(e);
    }
    let sealed = sealed?;
    Ok((
        ChunkReport {
            chunks: count,
            bytes: me.bytes.load(Ordering::Relaxed),
            refetched: me.refetched.load(Ordering::Relaxed),
        },
        sealed,
    ))
}

impl Chunks {
    // Tells whether the job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.hooks.gate().is_cancelled()
    }

    // Records the first failure, stops the other workers and wakes anyone waiting for decodes to settle.
    fn fail(&self, error: String) {
        self.failure.lock().get_or_insert(error);
        self.abort.store(true, Ordering::SeqCst);
        self.settled.notify_waiters();
    }

    // Hands out the next chunk to fetch, preferring damaged ones queued for another try.
    fn take(&self) -> Option<Retry> {
        if let Some(retry) = self.retries.lock().pop_front() {
            return Some(retry);
        }
        let index = self.next.fetch_add(1, Ordering::SeqCst);
        (index < self.specs.len()).then_some(Retry { index, corrupt: 0 })
    }

    // Waits until every chunk handed to the sink has finished decoding.
    async fn drain(&self) {
        loop {
            let settled = self.settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            if self.pending.load(Ordering::SeqCst) == 0 {
                return;
            }
            settled.await;
        }
    }

    // Fetches chunks one after another within the memory budget and decodes each off the connection.
    async fn worker(self: Arc<Self>) -> Result<(), String> {
        loop {
            if self.abort.load(Ordering::SeqCst) {
                return Ok(());
            }
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if self.hooks.gate().is_stopped() {
                self.hooks.gate().wait_while_stopped().await;
                continue;
            }
            let Some(job) = self.take() else {
                if self.pending.load(Ordering::SeqCst) == 0 {
                    return Ok(());
                }
                let settled = self.settled.notified();
                tokio::select! {
                    _ = settled => {}
                    _ = tokio::time::sleep(IDLE_RECHECK) => {}
                }
                continue;
            };
            let spec = &self.specs[job.index];
            let mib = (spec.size_hint.div_ceil(1 << 20)).clamp(1, u64::from(MEMORY_BUDGET_MIB)) as u32;
            let Ok(memory) = Arc::clone(&self.memory).acquire_many_owned(mib).await else {
                return Ok(());
            };
            let body = match self.fetch(job.index).await {
                Ok(body) => body,
                Err(e) => {
                    if e != CANCELLED {
                        self.fail(e.clone());
                    }
                    return Err(e);
                }
            };
            self.bytes.fetch_add(body.len() as u64, Ordering::Relaxed);
            self.pending.fetch_add(1, Ordering::SeqCst);
            let me = Arc::clone(&self);
            tokio::spawn(async move {
                let outcome = me.decode(job.index, body).await;
                drop(memory);
                match outcome {
                    Ok(()) => {}
                    Err(ChunkError::Corrupt(why)) if job.corrupt < MAX_REFETCHES => {
                        log::warn!(
                            "Chunk {} was damaged ({why}), fetching it again ({}/{MAX_REFETCHES}).",
                            me.specs[job.index].id,
                            job.corrupt + 1
                        );
                        me.refetched.fetch_add(1, Ordering::Relaxed);
                        me.retries.lock().push_back(Retry {
                            index: job.index,
                            corrupt: job.corrupt + 1,
                        });
                    }
                    Err(ChunkError::Corrupt(why) | ChunkError::Fatal(why)) => me.fail(why),
                }
                me.pending.fetch_sub(1, Ordering::SeqCst);
                me.settled.notify_waiters();
            });
        }
    }

    // Runs the sink on one chunk on a blocking thread, limited to a few at a time by the CPU permits.
    async fn decode(&self, index: usize, body: bytes::Bytes) -> Result<(), ChunkError> {
        let _cpu = Arc::clone(&self.cpu)
            .acquire_owned()
            .await
            .map_err(|e| ChunkError::Fatal(e.to_string()))?;
        let sink = Arc::clone(&self.sink);
        tokio::task::spawn_blocking(move || sink.accept(index, body))
            .await
            .map_err(|e| ChunkError::Fatal(format!("chunk task panicked: {e}")))?
    }

    // Fetches one chunk with retries, leaving a refusing mirror and waiting out pauses and lost network.
    async fn fetch(&self, index: usize) -> Result<bytes::Bytes, String> {
        let spec = &self.specs[index];
        let mut direct = false;
        let mut attempt = 0u32;
        loop {
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if self.hooks.gate().is_stopped() {
                self.hooks.gate().wait_while_stopped().await;
                continue;
            }
            let url = if direct {
                spec.url.clone()
            } else {
                self.hooks.route(&spec.url)
            };
            let epoch = self.hooks.gate().transfer_epoch();
            let e = match self.fetch_once(&url, spec).await {
                Ok(body) => {
                    self.net_wait.clear(&url);
                    self.rt.host_ok(&net::url_host(&url));
                    return Ok(body);
                }
                Err(e) => e,
            };
            if self.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            if net::permanent_client_status(&e).is_some() {
                if url != spec.url {
                    log::warn!("Chunk {}: the mirror refused it ({e}), using the publisher's own server.", spec.id);
                    direct = true;
                    continue;
                }
                if self.hooks.on_refused(&url) {
                    continue;
                }
                return Err(e);
            }
            if is_host_outage(&e) {
                if self.hooks.on_outage(&url) {
                    continue;
                }
                return Err(e);
            }
            if self.hooks.gate().is_stopped() {
                self.hooks.gate().wait_while_stopped().await;
                continue;
            }
            if self.hooks.gate().transfer_epoch() != epoch {
                continue;
            }
            if pushes_back(&e) {
                self.rt.host_overloaded(&net::url_host(&url));
            }
            if is_protocol_error(&e) {
                self.rt.prefer_multiplexed(&net::url_host(&url));
            }
            if fsx::classify(&e) == FailureKind::Network && !self.hooks.can_reach(&url).await {
                if let Err(waited) = self.net_wait.wait(&self.rt, self.hooks.as_ref(), &url).await {
                    if is_host_outage(&waited) && self.hooks.on_outage(&url) {
                        continue;
                    }
                    return Err(waited);
                }
                continue;
            }
            attempt += 1;
            if attempt >= self.rt.config.max_retries {
                return Err(e);
            }
            log::warn!("Chunk {} failed (attempt {attempt}/{}): {e}, retrying.", spec.id, self.rt.config.max_retries);
            tokio::time::sleep(net::retry_delay(attempt, self.rt.config.retry_base_ms)).await;
        }
    }

    // Downloads one chunk body in a single request, refusing bodies over the size limit and stalled streams.
    async fn fetch_once(&self, url: &str, spec: &ChunkSpec) -> Result<bytes::Bytes, String> {
        let host = net::url_host(url);
        let slots = loop {
            tokio::select! {
                slots = self.rt.connection(&host) => break slots,
                _ = tokio::time::sleep(IDLE_RECHECK) => {
                    if self.is_cancelled() || self.abort.load(Ordering::SeqCst) {
                        return Err(CANCELLED.to_string());
                    }
                }
            }
        };
        let response = self
            .rt
            .client_for(&host)
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Request error: {}", net::describe(&e)))?;
        let status = response.status().as_u16();
        net::note_protocol(url, response.version());
        if status != 200 {
            return Err(format!("HTTP Error: {status} for URL {url}"));
        }
        if let Some(len) = response.content_length() {
            if len > self.max_bytes {
                return Err(format!("Refusing {url}: it declares {len} bytes, over the {}-byte limit.", self.max_bytes));
            }
        }
        let capacity = response.content_length().unwrap_or(spec.size_hint).min(self.max_bytes);
        let mut body = bytes::BytesMut::with_capacity(capacity as usize);
        let mut stream = response.bytes_stream();
        let stall = self.rt.config.stall_timeout;
        loop {
            if self.hooks.gate().is_stopped() {
                return Err("The download was paused.".to_string());
            }
            let chunk = match tokio::time::timeout(stall, stream.next()).await {
                Err(_) => return Err("Download stalled. The connection went idle.".to_string()),
                Ok(None) => break,
                Ok(Some(Err(e))) => return Err(format!("Stream error: {}", net::describe(&e))),
                Ok(Some(Ok(chunk))) => chunk,
            };
            self.rt.limiter.consume(chunk.len() as u64).await;
            self.hooks.tracker().add_network(chunk.len() as u64);
            if body.len() as u64 + chunk.len() as u64 > self.max_bytes {
                return Err(format!("Refusing {url}: the response exceeded the {}-byte limit.", self.max_bytes));
            }
            body.extend_from_slice(&chunk);
        }
        drop(slots);
        Ok(body.freeze())
    }
}

// ------------ Package Downloads ------------
// One body of unknown size written to a file, for mods and mod tools, on the shared connections, speed limit and retry rules.

const POLL: Duration = Duration::from_millis(250);
const WRITE_BUFFER: usize = 1 << 20;

pub type Refusal<'a> = &'a (dyn Fn(u64, u64) -> Option<String> + Sync);

// Downloads one body to a file with retries and resume, returning the bytes written.
pub async fn download_stream<F: FnMut(u64, u64)>(
    rt: &Arc<TransferRuntime>,
    hooks: &dyn JobHooks,
    url: &str,
    dest: &Path,
    refusal: Refusal<'_>,
    on_progress: &mut F,
) -> Result<u64, String> {
    download_from(rt, hooks, url, dest, refusal, None, on_progress).await
}

// Downloads one body to a file after the bytes it already holds; the caller must check the whole file's hash after.
pub async fn download_stream_resuming<F: FnMut(u64, u64)>(
    rt: &Arc<TransferRuntime>,
    hooks: &dyn JobHooks,
    url: &str,
    dest: &Path,
    refusal: Refusal<'_>,
    on_progress: &mut F,
) -> Result<u64, String> {
    let kept = tokio::fs::metadata(dest).await.map_or(0, |meta| meta.len());
    let start = (kept > 0).then(|| (kept, String::new()));
    download_from(rt, hooks, url, dest, refusal, start, on_progress).await
}

// Downloads one body with retries, starting from the given point and validator when there is one.
async fn download_from<F: FnMut(u64, u64)>(
    rt: &Arc<TransferRuntime>,
    hooks: &dyn JobHooks,
    url: &str,
    dest: &Path,
    refusal: Refusal<'_>,
    start: Option<(u64, String)>,
    on_progress: &mut F,
) -> Result<u64, String> {
    let net_wait = NetWait::default();
    let mut attempt = 0u32;
    let mut resume = start;
    loop {
        let epoch = hooks.gate().transfer_epoch();
        match fetch_once(rt, hooks, url, dest, refusal, &mut resume, on_progress).await {
            Ok(written) => return Ok(written),
            Err(Failure::Final(e)) => return Err(e),
            Err(Failure::Again(e)) => next_attempt(rt, hooks, &net_wait, url, e, epoch, &mut attempt).await?,
        }
    }
}

enum Failure {
    Final(String),
    Again(String),
}

// Makes one attempt at the body, resuming where the last one stopped when the server allows it.
async fn fetch_once<F: FnMut(u64, u64)>(
    rt: &Arc<TransferRuntime>,
    hooks: &dyn JobHooks,
    url: &str,
    dest: &Path,
    refusal: Refusal<'_>,
    resume: &mut Option<(u64, String)>,
    on_progress: &mut F,
) -> Result<u64, Failure> {
    let again = Failure::Again;
    let host = net::url_host(url);
    let slots = loop {
        tokio::select! {
            slots = rt.connection(&host) => break slots,
            _ = tokio::time::sleep(POLL) => {
                if hooks.gate().is_cancelled() {
                    return Err(Failure::Final(CANCELLED.to_string()));
                }
            }
        }
    };
    let mut request = rt.client_for(&host).get(url);
    if let Some((from, validator)) = resume.as_ref() {
        request = request.header(reqwest::header::RANGE, format!("bytes={from}-"));
        if !validator.is_empty() {
            request = request.header(reqwest::header::IF_RANGE, validator.as_str());
        }
    }
    let response = request
        .send()
        .await
        .map_err(|e| again(format!("Request error: {}", net::describe(&e))))?;
    net::note_protocol(url, response.version());
    let status = response.status().as_u16();
    let from = match (status, resume.as_ref()) {
        (206, Some((from, _))) => {
            let starts = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim_start().starts_with(&format!("bytes {from}-")));
            if !starts {
                *resume = None;
                return Err(again(format!("Stream error: unexpected Content-Range for {url}")));
            }
            *from
        }
        (200, _) => 0,
        (416, Some(_)) => {
            *resume = None;
            return Err(again(format!("Stream error: the kept part does not fit {url}, starting over")));
        }
        _ => return Err(again(format!("HTTP Error: {status} for URL {url}"))),
    };
    let announced = response.content_length().map_or(0, |len| from + len);
    if let Some(refused) = refusal(0, announced) {
        return Err(Failure::Final(refused));
    }
    let validator = PartIdentity::default()
        .with_validators(response.headers())
        .if_range()
        .map(str::to_string);

    let file = if from > 0 {
        tokio::fs::OpenOptions::new().append(true).open(dest).await
    } else {
        tokio::fs::File::create(dest).await
    }
    .map_err(|e| Failure::Final(fsx::fmt_io(&format!("Could not create {}", dest.display()), &e)))?;
    let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUFFER, file);
    let mut written = from;
    let mut stream = response.bytes_stream();
    let stall = rt.config.stall_timeout;
    let mut idle = Duration::ZERO;
    let outcome: Result<(), Failure> = loop {
        if hooks.gate().is_cancelled() {
            break Err(Failure::Final(CANCELLED.to_string()));
        }
        let wait = POLL.min(stall.saturating_sub(idle)).max(Duration::from_millis(1));
        let chunk = match tokio::time::timeout(wait, stream.next()).await {
            Err(_) => {
                idle += wait;
                if idle >= stall {
                    break Err(again("Download stalled. The connection went idle.".to_string()));
                }
                continue;
            }
            Ok(None) => break Ok(()),
            Ok(Some(Err(e))) => break Err(again(format!("Stream error: {}", net::describe(&e)))),
            Ok(Some(Ok(chunk))) => chunk,
        };
        idle = Duration::ZERO;
        if let Some(refused) = refusal(written + chunk.len() as u64, announced) {
            break Err(Failure::Final(refused));
        }
        rt.limiter.consume(chunk.len() as u64).await;
        if let Err(e) = file.write_all(&chunk).await {
            break Err(Failure::Final(fsx::fmt_io("Write error", &e)));
        }
        written += chunk.len() as u64;
        on_progress(written, announced);
    };
    drop(stream);
    drop(slots);
    let flushed = file.flush().await;
    match outcome {
        Ok(()) => {
            flushed.map_err(|e| Failure::Final(fsx::fmt_io("Write error", &e)))?;
            if announced > 0 && written < announced {
                *resume = validator.map(|v| (written, v));
                return Err(again(format!(
                    "Stream error: the connection closed after {written} of {announced} bytes"
                )));
            }
            Ok(written)
        }
        Err(Failure::Again(e)) => {
            *resume = match (flushed, validator) {
                (Ok(()), Some(v)) if written > 0 => Some((written, v)),
                _ => None,
            };
            Err(Failure::Again(e))
        }
        Err(final_error) => Err(final_error),
    }
}

// ------------ Remote Ranges ------------
// Byte ranges of a remote archive fetched on demand, for readers that seek through it on the server, on the shared connections and speed limit.

pub const RANGE_IGNORED: &str = "CDN ignored the Range request (returned 200)";

pub struct RangeReader {
    rt: Arc<TransferRuntime>,
    net_wait: NetWait,
}

pub struct RangeBody {
    stream: Pin<Box<dyn Stream<Item = reqwest::Result<bytes::Bytes>> + Send>>,
    _slots: (Slot, Slot),
    rt: Arc<TransferRuntime>,
    cancelled: Arc<AtomicBool>,
    left: u64,
}

impl RangeBody {
    // Returns how many bytes of the range have not arrived yet.
    pub fn left(&self) -> u64 {
        self.left
    }

    // Returns the next piece of the range under the speed limit, or none at the end, failing on a stall.
    pub async fn next(&mut self) -> Result<Option<bytes::Bytes>, String> {
        if self.left == 0 {
            return Ok(None);
        }
        let stall = self.rt.config.stall_timeout;
        let mut idle = Duration::ZERO;
        loop {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(CANCELLED.to_string());
            }
            let wait = POLL.min(stall.saturating_sub(idle)).max(Duration::from_millis(1));
            match tokio::time::timeout(wait, self.stream.next()).await {
                Err(_) => {
                    idle += wait;
                    if idle >= stall {
                        return Err("Download stalled. The connection went idle.".to_string());
                    }
                }
                Ok(None) => {
                    return Err(format!(
                        "Stream error: the connection closed with {} bytes of the range left",
                        self.left
                    ))
                }
                Ok(Some(Err(e))) => return Err(format!("Stream error: {}", net::describe(&e))),
                Ok(Some(Ok(chunk))) => {
                    if chunk.len() as u64 > self.left {
                        return Err("Stream error: the server sent more than the range".to_string());
                    }
                    self.rt.limiter.consume(chunk.len() as u64).await;
                    self.left -= chunk.len() as u64;
                    return Ok(Some(chunk));
                }
            }
        }
    }
}

impl RangeReader {
    // Creates a range reader on the shared runtime with its own outage tracking.
    pub fn new(rt: Arc<TransferRuntime>) -> Self {
        Self {
            rt,
            net_wait: NetWait::default(),
        }
    }

    // Opens a range as a stream, retrying failures but giving up at once when the server ignores ranges.
    pub async fn open(&self, hooks: &dyn JobHooks, url: &str, start: u64, end: u64) -> Result<RangeBody, String> {
        let mut attempt = 0u32;
        loop {
            let epoch = hooks.gate().transfer_epoch();
            match self.open_once(hooks, url, start, end).await {
                Ok(body) => {
                    self.net_wait.clear(url);
                    return Ok(body);
                }
                Err(e) if e == RANGE_IGNORED => return Err(e),
                Err(e) => next_attempt(&self.rt, hooks, &self.net_wait, url, e, epoch, &mut attempt).await?,
            }
        }
    }

    // Fetches a whole range into memory, retrying failures but not a server that ignores ranges.
    pub async fn fetch(&self, hooks: &dyn JobHooks, url: &str, start: u64, end: u64) -> Result<bytes::Bytes, String> {
        let mut attempt = 0u32;
        loop {
            let epoch = hooks.gate().transfer_epoch();
            let read = async {
                let mut body = self.open_once(hooks, url, start, end).await?;
                let mut out = bytes::BytesMut::with_capacity((end - start) as usize);
                while let Some(piece) = body.next().await? {
                    out.extend_from_slice(&piece);
                }
                Ok::<_, String>(out.freeze())
            };
            match read.await {
                Ok(bytes) => {
                    self.net_wait.clear(url);
                    return Ok(bytes);
                }
                Err(e) if e == RANGE_IGNORED => return Err(e),
                Err(e) => next_attempt(&self.rt, hooks, &self.net_wait, url, e, epoch, &mut attempt).await?,
            }
        }
    }

    // Takes a connection slot and sends one range request, checking the server answered with that range.
    async fn open_once(&self, hooks: &dyn JobHooks, url: &str, start: u64, end: u64) -> Result<RangeBody, String> {
        let host = net::url_host(url);
        let slots = loop {
            tokio::select! {
                slots = self.rt.connection(&host) => break slots,
                _ = tokio::time::sleep(POLL) => {
                    if hooks.gate().is_cancelled() {
                        return Err(CANCELLED.to_string());
                    }
                }
            }
        };
        let response = self
            .rt
            .client_for(&host)
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={start}-{}", end - 1))
            .send()
            .await
            .map_err(|e| format!("Request error: {}", net::describe(&e)))?;
        net::note_protocol(url, response.version());
        match response.status().as_u16() {
            206 => {}
            200 => return Err(RANGE_IGNORED.to_string()),
            status => return Err(format!("HTTP Error: {status} for URL {url}")),
        }
        let starts_right = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v.trim_start().starts_with(&format!("bytes {start}-")));
        if !starts_right {
            return Err(format!("Stream error: unexpected Content-Range for {url}"));
        }
        Ok(RangeBody {
            stream: Box::pin(response.bytes_stream()),
            _slots: slots,
            rt: Arc::clone(&self.rt),
            cancelled: Arc::clone(hooks.gate().flag()),
            left: end - start,
        })
    }
}
