// ------------ Packs on Disk ------------
// Packs downloaded whole are read as the one zip they make, each piece at its download size, to name the files they hold.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use peebify_transfer::{JobHooks, Ledger, Sealed};
use tokio::runtime::Handle;

use crate::backend::system::fs_util::manifest_key;
use super::super::engine::BeforeWrite;
use super::super::manifest::{Entry, Hash, Pack, Source};
use super::{
    checkpoint, disk_full_advice, entry_retry_allowed, extract_one, extract_workers, index_failure, resolve_seek,
    wait_before_retry, HttpRangeReader, ENTRY_REQUEUES, ENTRY_RETRY_BASE_MS,
};
use super::index::{read_central_directory, CdEntry};

struct Joined {
    parts: Vec<(std::fs::File, u64)>,
    total: u64,
    pos: u64,
}

impl Read for Joined {
    // Reads from the piece that holds the current position, across the joined files on disk.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut start = 0u64;
        for (file, size) in &mut self.parts {
            if self.pos < start + *size {
                let offset = self.pos - start;
                let want = out.len().min((*size - offset) as usize);
                file.seek(SeekFrom::Start(offset))?;
                let read = file.read(&mut out[..want])?;
                self.pos += read as u64;
                return Ok(read);
            }
            start += *size;
        }
        Ok(0)
    }
}

impl Seek for Joined {
    // Moves the read position across the joined pieces on disk.
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = resolve_seek(self.pos, self.total, from)?;
        Ok(self.pos)
    }
}

// Lists the files in split packs on disk, refusing any piece not at its download size.
pub(in crate::backend) fn local_listing(pieces: &[(PathBuf, u64)]) -> Result<Vec<String>, String> {
    let mut parts = Vec::with_capacity(pieces.len());
    for (path, size) in pieces {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if file.metadata().map_err(|e| e.to_string())?.len() != *size {
            return Err(format!("{} is not at its download size", path.display()));
        }
        parts.push((file, *size));
    }
    let mut joined = Joined { total: pieces.iter().map(|(_, size)| size).sum(), parts, pos: 0 };
    Ok(read_central_directory(&mut joined)?.into_iter().map(|entry| entry.path).collect())
}

// Finds each wanted file in the packs, reading the index only when an entry does not know its place.
fn locate(files: &[Entry], packs: &Arc<[Pack]>, job: &Arc<dyn JobHooks>, handle: &Handle) -> Result<Vec<CdEntry>, String> {
    let mut index: Option<HashMap<String, CdEntry>> = None;
    let mut wanted = Vec::with_capacity(files.len());
    for file in files {
        if let (Source::Member { at: Some(at), .. }, Hash::Crc32(crc32)) = (&file.source, file.hash) {
            wanted.push(CdEntry {
                path: file.path.to_string(),
                size: file.size,
                csize: at.csize,
                crc32,
                method: at.method,
                flags: at.flags,
                header_start: at.header_start,
            });
            continue;
        }
        if index.is_none() {
            let mut reader = HttpRangeReader::open(Arc::clone(packs), Arc::clone(job), handle.clone())?;
            let listed = read_central_directory(&mut reader).map_err(|e| index_failure(&e))?;
            index = Some(listed.into_iter().map(|e| (manifest_key(&e.path), e)).collect());
        }
        let mut found = index
            .as_ref()
            .and_then(|index| index.get(&manifest_key(&file.path)))
            .cloned()
            .ok_or_else(|| format!("{} is not in the hosted packages. Update the game, then repair.", file.path))?;
        found.path = file.path.to_string();
        wanted.push(found);
    }
    Ok(wanted)
}

// Fetches archive member entries into the install and seals what was written.
pub(in crate::backend) async fn fetch_members(
    install_dir: &Path,
    files: &[Entry],
    job: Arc<dyn JobHooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, String> {
    let Some(Source::Member { packs, .. }) = files.first().map(|f| &f.source) else {
        return Ok(Sealed::nothing_written());
    };
    let (packs, files, dir, handle) = (Arc::clone(packs), files.to_vec(), install_dir.to_path_buf(), Handle::current());
    let target = dir.clone();
    crate::backend::system::host::spawn_blocking(move || {
        let wanted = locate(&files, &packs, &job, &handle)?;
        extract_entries_parallel(&packs, wanted, &dir, &job, before_write, &handle)
    })
    .await
    .map_err(|e| format!("unpack task panicked: {e}"))?
    .map_err(|e| disk_full_advice(&target, e))
}

// Inflates the wanted members with a few workers that retry failures, and seals the result.
fn extract_entries_parallel(
    packs: &Arc<[Pack]>,
    mut wanted: Vec<CdEntry>,
    install_dir: &Path,
    job: &Arc<dyn JobHooks>,
    before_write: BeforeWrite,
    handle: &Handle,
) -> Result<Sealed, String> {
    wanted.sort_by_key(|e| e.header_start);
    let (gate, tracker) = (job.gate(), job.tracker());
    let workers = extract_workers().min(wanted.len()).max(1);
    let queue: parking_lot::Mutex<std::collections::VecDeque<(CdEntry, u32)>> =
        parking_lot::Mutex::new(wanted.into_iter().map(|entry| (entry, 0)).collect());
    let written = AtomicU64::new(0);
    let downloaded = AtomicU64::new(0);
    let first_error: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let ledger = Ledger::new(before_write);
    let checkpoints = handle.spawn(
        Arc::clone(&ledger).run(crate::backend::system::http::shared_transfer().config.checkpoint_interval),
    );

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let open = || HttpRangeReader::open(Arc::clone(packs), Arc::clone(job), handle.clone());
                let fail = |e: String| {
                    stop.store(true, Ordering::SeqCst);
                    let mut slot = first_error.lock();
                    if slot.is_none() {
                        *slot = Some(e);
                    }
                };
                let mut reader = match open() {
                    Ok(reader) => reader,
                    Err(e) => return fail(e),
                };
                loop {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Some((entry, attempt)) = queue.lock().pop_front() else {
                        return;
                    };
                    let progress = |delta: u64| {
                        tracker.update_file_progress(&entry.path, delta as f64, false);
                        tracker.add_network(delta);
                    };
                    let wrote = |delta: u64| tracker.add_disk(delta);
                    let outcome = checkpoint(gate).and_then(|()| {
                        extract_one(&mut reader, &entry, install_dir, gate, &progress, &wrote, Some(&ledger))
                    });
                    match outcome {
                        Ok(extracted) => {
                            written.fetch_add(extracted.written, Ordering::SeqCst);
                            downloaded.fetch_add(extracted.downloaded, Ordering::SeqCst);
                            tracker.file_done(&entry.path);
                            job.verified(&entry.path);
                        }
                        Err(e) if !gate.is_cancelled() && entry_retry_allowed(&e, attempt) => {
                            log::warn!(
                                "Fetching '{}' failed ({e}), retry {}/{ENTRY_REQUEUES}",
                                entry.path,
                                attempt + 1
                            );
                            wait_before_retry(
                                crate::backend::system::http::retry_delay(attempt + 1, ENTRY_RETRY_BASE_MS),
                                gate,
                            );
                            reader = match open() {
                                Ok(reader) => reader,
                                Err(e) => return fail(e),
                            };
                            queue.lock().push_back((entry, attempt + 1));
                        }
                        Err(e) => return fail(e),
                    }
                }
            });
        }
    });

    checkpoints.abort();
    let sealed = handle.block_on(ledger.seal());
    if let Some(e) = first_error.into_inner() {
        return Err(e);
    }
    log::info!(
        "Unpacked {:.2} GB from {:.2} GB read.",
        peebify_transfer::progress::gib(written.into_inner() as f64),
        peebify_transfer::progress::gib(downloaded.into_inner() as f64)
    );
    sealed.map_err(|e| format!("failed to finalize the extracted files: {e}"))
}
