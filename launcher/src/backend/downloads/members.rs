// ------------ Zip Members ------------
// Files that stay inside zip archives on a server, read over HTTP range requests and inflated into the install.
// Endfield and the Girls' Frontline 2 client install and repair this way, and packs on disk are indexed the same.
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use peebify_transfer::control::RunGate;
use peebify_transfer::fsx::ContentHasher;
use peebify_transfer::progress::ProgressTracker;
use peebify_transfer::{JobHooks, Ledger};
use tokio::runtime::Handle;

use crate::backend::system::fs_util::safe_join;
use super::manifest::{Entry, Hash, MemberLoc, Pack, Source};

mod index;
mod packs;
pub(in crate::backend) use packs::{fetch_members, local_listing};
use index::{
    rd_u16, rd_u32, read_central_directory, CdEntry, CountingReader, LOCAL_HEADER_SIG, METHOD_DEFLATE, METHOD_DEFLATE64,
    METHOD_STORED,
};

const REMOTE_PROBE_CHUNK: u64 = 256 * 1024;
const RANGE_RETRIES: u32 = 3;
const RANGE_RETRY_DELAY_MS: u64 = 1500;
const IO_BUF: usize = 1024 * 1024;

// ------------ Reading Packs ------------
// A reader that makes the split packs look like one big file: it streams the same bytes over HTTP range requests, with
// retries and waiting out network outages, on the job's own pause, hold and cancel.
struct HttpRangeReader {
    reader: peebify_transfer::RangeReader,
    job: Arc<dyn JobHooks>,
    handle: Handle,
    packs: Arc<[Pack]>,
    starts: Vec<u64>,
    total: u64,
    pos: u64,
    buf: bytes::Bytes,
    buf_start: u64,
    stream: Option<RangeStream>,
    limit: Option<u64>,
}

pub(in crate::backend) struct Detached {
    gate: RunGate,
    tracker: ProgressTracker,
}

impl Detached {
    // Returns job hooks of its own, for reading a package index outside any running job.
    pub(in crate::backend) fn job() -> Arc<dyn JobHooks> {
        Arc::new(Self { gate: RunGate::new(), tracker: ProgressTracker::new() })
    }
}

impl JobHooks for Detached {
    // Returns the detached job's own run gate, which nothing pauses or cancels.
    fn gate(&self) -> &RunGate {
        &self.gate
    }

    // Returns the detached job's own progress tracker, which nothing shows.
    fn tracker(&self) -> &ProgressTracker {
        &self.tracker
    }

    // Returns an empty install folder, since a detached job writes nothing.
    fn install_dir(&self) -> &Path {
        Path::new("")
    }

    // Tells whether Peebify's own server can be reached, to tell an outage from a dead mirror.
    fn reaches_home(&self) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(crate::backend::system::http::reaches_home())
    }
}

const STREAM_BATCH: usize = 1024 * 1024;
const STREAM_AHEAD: usize = 8;
const CANCEL_POLL: Duration = Duration::from_millis(250);

type StreamItem = Result<bytes::Bytes, String>;

struct RangeStream {
    start: u64,
    next: u64,
    end: u64,
    rx: tokio::sync::mpsc::Receiver<StreamItem>,
    pump: tokio::task::JoinHandle<()>,
}

impl Drop for RangeStream {
    // Stops the background pump feeding the range stream.
    fn drop(&mut self) {
        self.pump.abort();
    }
}

enum RangeFailure {
    Fatal(io::Error),
    Gone(String),
    Retry(String),
}

trait BoundedRead: Read + Seek {
    // Ignores the read limit, for readers that hold all their bytes already.
    fn bound(&mut self, _end: Option<u64>) {}
}

impl BoundedRead for HttpRangeReader {
    // Sets how far ahead the range reader may fetch, so it never reads past the current member.
    fn bound(&mut self, end: Option<u64>) {
        self.limit = end;
    }
}

// Returns where the next range request ends, kept within the read limit and the archive.
fn range_end(pos: u64, chunk: u64, total: u64, limit: Option<u64>) -> u64 {
    let end = (pos + chunk).min(total);
    match limit {
        Some(limit) => end.min(limit).max(pos + 1).min(total),
        None => end,
    }
}

impl HttpRangeReader {
    // Opens a reader over the split packs as one file, failing when there are no pack URLs.
    fn open(packs: Arc<[Pack]>, job: Arc<dyn JobHooks>, handle: Handle) -> Result<Self, String> {
        if packs.is_empty() {
            return Err("no pack URLs to read from".to_string());
        }
        let mut starts = Vec::with_capacity(packs.len());
        let mut total = 0u64;
        for pack in packs.iter() {
            starts.push(total);
            total += pack.size;
        }
        Ok(Self {
            reader: peebify_transfer::RangeReader::new(crate::backend::system::http::shared_transfer()),
            job,
            handle,
            packs,
            starts,
            total,
            pos: 0,
            buf: bytes::Bytes::new(),
            buf_start: 0,
            stream: None,
            limit: None,
        })
    }

    // Returns which pack holds the given position in the joined archive.
    fn locate(&self, pos: u64) -> usize {
        match self.starts.binary_search(&pos) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    // Runs a range request up to three times with growing waits, stopping at once when cancelled or gone.
    fn with_retries<T>(
        &self,
        mut attempt_once: impl FnMut() -> Result<T, RangeFailure>,
    ) -> io::Result<T> {
        let mut last_err = String::new();
        for attempt in 1..=RANGE_RETRIES {
            if self.job.gate().is_cancelled() {
                return Err(io::Error::other("cancelled"));
            }
            match attempt_once() {
                Ok(value) => return Ok(value),
                Err(RangeFailure::Fatal(e)) => return Err(e),
                Err(RangeFailure::Gone(message)) => return Err(io::Error::other(message)),
                Err(RangeFailure::Retry(message)) => last_err = message,
            }
            if attempt < RANGE_RETRIES {
                std::thread::sleep(Duration::from_millis(RANGE_RETRY_DELAY_MS * u64::from(attempt)));
            }
        }
        Err(io::Error::other(last_err))
    }

    // Sorts a range error into cancelled or fatal, gone for good, or worth another try.
    fn failure(&self, error: String) -> RangeFailure {
        if self.job.gate().is_cancelled() {
            return RangeFailure::Fatal(io::Error::other("cancelled"));
        }
        if error == peebify_transfer::ranges::RANGE_IGNORED {
            return RangeFailure::Fatal(io::Error::other(error));
        }
        if crate::backend::system::http::permanent_client_status(&error).is_some() {
            return RangeFailure::Gone(error);
        }
        RangeFailure::Retry(error)
    }

    // Fetches a byte range from one pack, retrying what fails.
    fn fetch_range(&self, part: usize, offset: u64, len: u64) -> io::Result<bytes::Bytes> {
        let url = &self.packs[part].url;
        self.with_retries(|| {
            self.handle
                .block_on(self.reader.fetch(&*self.job, url, offset, offset + len))
                .map_err(|e| self.failure(e))
        })
    }

    // Opens a streaming range request on a pack, batched into large pieces by a background pump.
    fn open_stream(&self, part: usize, start: u64, end: u64) -> Result<RangeStream, RangeFailure> {
        let offset = start - self.starts[part];
        let mut body = self
            .handle
            .block_on(self.reader.open(&*self.job, &self.packs[part].url, offset, offset + (end - start)))
            .map_err(|e| self.failure(e))?;
        let (tx, rx) = tokio::sync::mpsc::channel::<StreamItem>(STREAM_AHEAD);
        let pump = self.handle.spawn(async move {
            let mut batch = bytes::BytesMut::new();
            loop {
                match body.next().await {
                    Ok(Some(chunk)) => {
                        let ready = if batch.is_empty() && chunk.len() >= STREAM_BATCH {
                            chunk
                        } else {
                            batch.extend_from_slice(&chunk);
                            if batch.len() < STREAM_BATCH {
                                continue;
                            }
                            batch.split().freeze()
                        };
                        if tx.send(Ok(ready)).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        if !batch.is_empty() {
                            let _ = tx.send(Ok(batch.split().freeze())).await;
                        }
                        return;
                    }
                    Err(e) => {
                        if !batch.is_empty() && tx.send(Ok(batch.split().freeze())).await.is_err() {
                            return;
                        }
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        });
        Ok(RangeStream {
            start,
            next: start,
            end,
            rx,
            pump,
        })
    }

    // Waits for the next batch of a range stream, checking for a cancel while it waits.
    fn next_batch(&self, stream: &mut RangeStream) -> Result<bytes::Bytes, RangeFailure> {
        let gate = self.job.gate();
        let rx = &mut stream.rx;
        let item = self.handle.block_on(async {
            loop {
                match tokio::time::timeout(CANCEL_POLL, rx.recv()).await {
                    Ok(item) => return Some(item),
                    Err(_) if gate.is_cancelled() => return None,
                    Err(_) => {}
                }
            }
        });
        match item {
            None => Err(RangeFailure::Fatal(io::Error::other("cancelled"))),
            Some(Some(Ok(bytes))) => Ok(bytes),
            Some(Some(Err(message))) => Err(self.failure(message)),
            Some(None) => Err(RangeFailure::Retry(format!(
                "short range response ({} of {} bytes)",
                stream.next - stream.start,
                stream.end - stream.start
            ))),
        }
    }

    // Refills the buffer from the open stream, opening a new one when the old stream cannot continue.
    fn stream_fill(&mut self, pos: u64) -> io::Result<()> {
        let idx = self.locate(pos);
        let part_end = self.starts[idx] + self.packs[idx].size;
        let end = range_end(pos, self.total - pos, self.total, self.limit).min(part_end);
        let mut stream = self
            .stream
            .take()
            .filter(|s| s.next == pos && s.next < s.end);
        let (mut live, bytes) = self.with_retries(|| {
            let mut live = match stream.take() {
                Some(live) => live,
                None => self.open_stream(idx, pos, end)?,
            };
            let bytes = self.next_batch(&mut live)?;
            Ok((live, bytes))
        })?;
        live.next += bytes.len() as u64;
        if live.next < live.end {
            self.stream = Some(live);
        }
        self.buf = bytes;
        self.buf_start = pos;
        Ok(())
    }

    // Refills the buffer at a position, streaming when reading on and fetching a small range after a seek.
    fn fill(&mut self, pos: u64) -> io::Result<()> {
        let sequential = !self.buf.is_empty() && pos == self.buf_start + self.buf.len() as u64;
        if sequential {
            return self.stream_fill(pos);
        }
        self.stream = None;
        let end = range_end(pos, REMOTE_PROBE_CHUNK, self.total, self.limit);
        let mut pieces: Vec<bytes::Bytes> = Vec::with_capacity(1);
        let mut cursor = pos;
        while cursor < end {
            let idx = self.locate(cursor);
            let part_end = self.starts[idx] + self.packs[idx].size;
            let want = end.min(part_end) - cursor;
            let local_off = cursor - self.starts[idx];
            let bytes = self.fetch_range(idx, local_off, want)?;
            cursor += bytes.len() as u64;
            pieces.push(bytes);
        }
        self.buf = match pieces.len() {
            1 => pieces.pop().unwrap_or_default(),
            _ => bytes::Bytes::from(pieces.concat()),
        };
        self.buf_start = pos;
        Ok(())
    }
}

impl Read for HttpRangeReader {
    // Reads bytes from the joined packs, fetching more over the network when the buffer runs out.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.total || out.is_empty() {
            return Ok(0);
        }
        let in_buffer =
            self.pos >= self.buf_start && self.pos < self.buf_start + self.buf.len() as u64;
        if !in_buffer {
            self.fill(self.pos)?;
        }
        let offset = (self.pos - self.buf_start) as usize;
        let n = out.len().min(self.buf.len() - offset);
        out[..n].copy_from_slice(&self.buf[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpRangeReader {
    // Moves the read position across the joined pieces on disk.
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = resolve_seek(self.pos, self.total, from)?;
        Ok(self.pos)
    }
}

// Works out a seek's new position, refusing one before the start.
fn resolve_seek(pos: u64, total: u64, from: SeekFrom) -> io::Result<u64> {
    let target: i128 = match from {
        SeekFrom::Start(offset) => offset as i128,
        SeekFrom::End(offset) => total as i128 + offset as i128,
        SeekFrom::Current(offset) => pos as i128 + offset as i128,
    };
    if target < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "seek before start",
        ));
    }
    Ok(target as u64)
}

// ------------ Extracting Files ------------
// Inflates one member of an archive into the install, checking its CRC32 as it goes, and the single file of a small zip.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Extracted {
    written: u64,
    downloaded: u64,
}

// Returns a decoder for one member's bytes and a counter of how many compressed bytes it read.
fn entry_reader<'r, R: BoundedRead>(
    reader: &'r mut R,
    entry: &CdEntry,
) -> Result<(Box<dyn Read + 'r>, std::rc::Rc<std::cell::Cell<u64>>), String> {
    if entry.flags & 0x1 != 0 {
        return Err(format!("'{}' is encrypted, which is unsupported", entry.path));
    }
    reader.bound(Some(
        entry
            .header_start
            .saturating_add(30 + 2 * 65_535)
            .saturating_add(entry.csize),
    ));
    reader
        .seek(SeekFrom::Start(entry.header_start))
        .map_err(|e| format!("seek to '{}': {e}", entry.path))?;
    let mut header = [0u8; 30];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("read local header of '{}': {e}", entry.path))?;
    if rd_u32(&header, 0) != Some(LOCAL_HEADER_SIG as u64) {
        return Err(format!("bad local header signature for '{}'", entry.path));
    }
    let name_len = rd_u16(&header, 26).expect("fixed-size header");
    let extra_len = rd_u16(&header, 28).expect("fixed-size header");
    reader.bound(Some(
        entry
            .header_start
            .saturating_add(30 + name_len + extra_len)
            .saturating_add(entry.csize),
    ));
    reader
        .seek(SeekFrom::Current((name_len + extra_len) as i64))
        .map_err(|e| format!("seek past header of '{}': {e}", entry.path))?;

    let consumed = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let bounded = CountingReader {
        inner: reader.by_ref().take(entry.csize),
        count: std::rc::Rc::clone(&consumed),
    };
    let decoder: Box<dyn Read + 'r> = match entry.method {
        METHOD_STORED => Box::new(bounded),
        METHOD_DEFLATE => Box::new(flate2::read::DeflateDecoder::new(bounded)),
        METHOD_DEFLATE64 => Box::new(deflate64::Deflate64Decoder::new(bounded)),
        other => {
            return Err(format!(
                "'{}' uses unsupported compression method {other}",
                entry.path
            ))
        }
    };
    Ok((decoder, consumed))
}

// Inflates one member into the install beside its final name, checking size and CRC32 before it lands.
fn extract_one<R: BoundedRead>(
    reader: &mut R,
    entry: &CdEntry,
    install_dir: &Path,
    gate: &RunGate,
    progress: &dyn Fn(u64),
    wrote: &dyn Fn(u64),
    ledger: Option<&Ledger>,
) -> Result<Extracted, String> {
    let final_path = safe_join(install_dir, &entry.path)?;
    if let Some(parent) = final_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            crate::backend::system::fs_util::fmt_io(&format!("Could not create {}", parent.display()), &e)
        })?;
    }
    let tmp_path = {
        let mut name = final_path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.peebify-part", entry.header_start));
        final_path.with_file_name(name)
    };
    let (mut decoder, consumed) = entry_reader(reader, entry)?;

    let result = (|| -> Result<(u64, std::fs::File), String> {
        let mut out = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;
        let expected = Hash::Crc32(entry.crc32).expected();
        let mut hasher = ContentHasher::for_expected(&expected);
        let mut buf = vec![0u8; IO_BUF];
        let mut written = 0u64;
        let mut reported = 0u64;
        loop {
            checkpoint(gate)?;
            let n = decoder
                .read(&mut buf)
                .map_err(|e| format!("stream error for '{}': {e}", entry.path))?;
            let now = consumed.get();
            if now > reported {
                progress(now - reported);
                reported = now;
            }
            if n == 0 {
                break;
            }
            if written.saturating_add(n as u64) > entry.size {
                return Err(format!(
                    "'{}' decompressed to more than the {} bytes it declares",
                    entry.path, entry.size
                ));
            }
            hasher.update(&buf[..n]);
            io::Write::write_all(&mut out, &buf[..n])
                .map_err(|e| format!("write error for '{}': {e}", entry.path))?;
            wrote(n as u64);
            written += n as u64;
        }
        io::Write::flush(&mut out).map_err(|e| e.to_string())?;
        if written != entry.size {
            return Err(format!(
                "'{}' decompressed to {written} bytes, expected {}",
                entry.path, entry.size
            ));
        }
        if hasher.finish() != expected {
            return Err(format!("checksum mismatch after fetching '{}'", entry.path));
        }
        Ok((written, out))
    })();

    let (written, out) = match result {
        Ok(done) => done,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
    };

    match ledger {
        Some(ledger) => ledger.complete_part(Some(Arc::new(out)), tmp_path, final_path, true, || {}),
        None => {
            drop(out);
            crate::backend::system::fs_util::finalize_replace(&tmp_path, &final_path)
                .map_err(|e| format!("failed to finalize {}: {e}", final_path.display()))?;
        }
    }
    Ok(Extracted {
        written,
        downloaded: consumed.get(),
    })
}

// Waits while the job is paused and returns the cancelled error once it is cancelled.
fn checkpoint(gate: &RunGate) -> Result<(), String> {
    while gate.is_stopped() && !gate.is_cancelled() {
        std::thread::sleep(Duration::from_millis(200));
    }
    match gate.is_cancelled() {
        true => Err(crate::backend::system::fs_util::CANCELLED_MSG.to_string()),
        false => Ok(()),
    }
}

impl BoundedRead for std::fs::File {}
impl BoundedRead for io::Cursor<Vec<u8>> {}

// Unpacks one named file from a zip held in memory, reading at most the given number of bytes.
pub(in crate::backend) fn read_member(archive: Vec<u8>, name: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut reader = io::Cursor::new(archive);
    let entry = read_central_directory(&mut reader)?
        .into_iter()
        .find(|e| e.path == name)
        .ok_or_else(|| format!("zip archive has no {name}"))?;
    let mut out = Vec::new();
    let (decoder, _) = entry_reader(&mut reader, &entry)?;
    decoder.take(max).read_to_end(&mut out).map_err(|e| format!("{name} could not be unpacked: {e}"))?;
    Ok(out)
}

// Unpacks the single file of a downloaded zip to its destination in the install.
pub(super) fn extract_member(
    zip: &Path,
    dest: &str,
    install_dir: &Path,
    gate: &RunGate,
    ledger: &Ledger,
) -> Result<(), String> {
    let mut file = std::fs::File::open(zip)
        .map_err(|e| crate::backend::system::fs_util::fmt_io(&format!("Could not read {}", zip.display()), &e))?;
    let mut members = read_central_directory(&mut file)?;
    let (Some(mut entry), 0) = (members.pop(), members.len()) else {
        return Err(format!("{} should hold exactly one file", zip.display()));
    };
    entry.path = dest.to_string();
    extract_one(&mut file, &entry, install_dir, gate, &|_| {}, &|_| {}, Some(ledger)).map(|_| ())
}

// ------------ Member Executor ------------
// Fetches manifest entries that are members of an archive on a server: each is located in the archive's index, then
// inflated by one of a few workers, with its checksum checked as it is written. A worker that fails an entry requeues it.

pub(super) const MAX_EXTRACT_WORKERS: usize = 8;

// Returns how many unpack workers to run, only two while a game is being played.
fn extract_workers() -> usize {
    if crate::backend::system::http::shared_transfer().is_playing() {
        return 2;
    }
    peebify_transfer::cores().clamp(2, MAX_EXTRACT_WORKERS)
}
const ENTRY_REQUEUES: u32 = 2;
const ENTRY_RETRY_BASE_MS: u64 = 2000;

// Tells whether a failed member is worth fetching again, given the error and the tries so far.
fn entry_retry_allowed(message: &str, attempt: u32) -> bool {
    use crate::backend::system::fs_util::FailureKind;

    if attempt >= ENTRY_REQUEUES {
        return false;
    }
    let msg = message.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| msg.contains(n));
    if has(&[
        "http 403",
        "http 404",
        "http error: 403",
        "http error: 404",
        "http error: 410",
        "ignored the range request",
        "bad local header signature",
        "unsupported compression",
        "is encrypted",
        "failed to finalize",
        "failed to create",
        "write error",
    ]) {
        return false;
    }
    let kind = crate::backend::system::fs_util::classify(message);
    if matches!(
        kind,
        FailureKind::Cancelled
            | FailureKind::DiskFull
            | FailureKind::Locked
            | FailureKind::AccessDenied
    ) {
        return false;
    }
    if has(&["checksum mismatch", "decompressed to"]) {
        return attempt == 0;
    }
    matches!(kind, FailureKind::Network)
        || has(&[
            "http 5",
            "http error: 5",
            "short range response",
            "range body error",
            "range request failed",
        ])
}

// Sleeps for the retry delay, waking early when the job is cancelled.
fn wait_before_retry(delay: Duration, gate: &RunGate) {
    let deadline = Instant::now() + delay;
    while !gate.is_cancelled() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep((deadline - now).min(Duration::from_millis(200)));
    }
}

// Tells whether an error means the packages are no longer hosted.
fn remote_is_gone(message: &str) -> bool {
    message.contains("no pack URLs")
        || [403u16, 404, 410].iter().any(|status| {
            message.contains(&format!("HTTP {status} for "))
                || message.contains(&format!("HTTP Error: {status} for "))
        })
}

// Tells whether an error means the download server could not be reached.
fn remote_unreachable(message: &str) -> bool {
    let error_status = message.match_indices("HTTP ").any(|(at, _)| {
        let rest = &message.as_bytes()[at + 5..];
        rest.len() >= 8
            && rest[..3].iter().all(u8::is_ascii_digit)
            && rest[3..].starts_with(b" for ")
    });
    error_status
        || message.contains("HTTP Error: ")
        || message.contains("Request error")
        || message.contains("Stream error")
        || message.contains("stalled")
        || message.contains("range request failed")
        || message.contains("range body error")
        || message.contains("cancelled")
}

// Turns a package index failure into the message to show, by whether it is gone or unreachable.
fn index_failure(error: &str) -> String {
    if remote_is_gone(error) {
        format!("The packages are no longer hosted ({error}). Update the game, then repair.")
    } else if remote_unreachable(error) {
        format!("The download server could not be reached ({error}). Check your connection and try again.")
    } else {
        format!("The download server returned an unusable package index ({error}). Try again later.")
    }
}

// Tells whether an error comes from the archive's structure, so retrying the same file cannot help.
pub(in crate::backend) fn is_structural_failure(message: &str) -> bool {
    let msg = message.to_lowercase();
    [
        "central directory parse failed",
        "no pack urls",
        "ignored the range request",
        "bad local header signature",
        "unsupported compression",
        "is encrypted",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

// Rewrites a disk full error into advice to free space in the install folder.
fn disk_full_advice(install_dir: &Path, message: String) -> String {
    if !crate::backend::system::fs_util::is_disk_full(&message) || message.starts_with("Not enough disk space") {
        return message;
    }
    format!(
        "Not enough disk space in {}. Free up space and try again. ({message})",
        install_dir.display()
    )
}

impl CdEntry {
    // Turns a central directory record into a manifest entry that already knows where it sits.
    fn member(self, packs: &Arc<[Pack]>) -> Entry {
        let at = MemberLoc { csize: self.csize, header_start: self.header_start, method: self.method, flags: self.flags };
        Entry {
            path: self.path.into(),
            size: self.size,
            hash: Hash::Crc32(self.crc32),
            source: Source::Member { packs: Arc::clone(packs), at: Some(at) },
            live: false,
        }
    }
}

// Reads the packs' index over the network and returns every file in them as a manifest entry.
pub(in crate::backend) async fn listing(packs: &Arc<[Pack]>, job: &Arc<dyn JobHooks>) -> Result<Vec<Entry>, String> {
    let (packs, job, handle) = (Arc::clone(packs), Arc::clone(job), Handle::current());
    crate::backend::system::host::spawn_blocking(move || {
        let mut reader = HttpRangeReader::open(Arc::clone(&packs), job, handle)?;
        Ok(read_central_directory(&mut reader)?.into_iter().map(|e| e.member(&packs)).collect())
    })
    .await
    .map_err(|e| format!("package index task panicked: {e}"))?
}

// ------------ Tests ------------
// The zip index and member readers, the range reader across split packs, retry rules, and fetching members by range.
#[cfg(test)]
mod tests;
