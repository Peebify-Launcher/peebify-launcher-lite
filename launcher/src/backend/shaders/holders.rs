// ------------ Which Files A Warm Holds ------------
// Windows says which processes hold a file open: while a warm compiles, a sampler checks which of the game's known or
// new cache files it holds, every half second, then every few seconds once one is found.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;

use crate::backend::system::host;
use super::cache::{created_ms, folder, Folder, SHARE_ALL};
use super::gpu::{self, Vendor};

const PROCESS_IDS_USING_FILE: u32 = 47;
const FIRST_HOLDERS: usize = 64;
const MAX_HOLDERS: usize = 65_536;
const SAMPLE_UNTIL_FOUND: Duration = Duration::from_millis(500);
const SAMPLE_AFTER_FOUND: Duration = Duration::from_secs(3);
const SAMPLE_STEP: Duration = Duration::from_millis(100);
const FULL_SAMPLE_EVERY: usize = 10;

#[link(name = "ntdll")]
extern "system" {
    // Asks Windows about an open file, used here for the ids of the processes holding it.
    fn NtQueryInformationFile(file: *mut c_void, io: *mut usize, info: *mut c_void, length: u32, class: u32) -> i32;
}

// Returns the ids of the processes holding a file open, or nothing when it cannot be opened or asked.
pub(super) fn holders(path: &Path) -> Option<Vec<usize>> {
    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).share_mode(SHARE_ALL).open(path).ok()?;
    let mut slots = FIRST_HOLDERS;
    loop {
        let mut list = vec![0usize; slots + 1];
        let mut io = [0usize; 2];
        let length = u32::try_from(list.len() * std::mem::size_of::<usize>()).ok()?;
        let status = unsafe {
            NtQueryInformationFile(file.as_raw_handle(), io.as_mut_ptr(), list.as_mut_ptr().cast(), length, PROCESS_IDS_USING_FILE)
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && slots < MAX_HOLDERS {
            slots = (slots * 4).min(MAX_HOLDERS);
            continue;
        }
        if status < 0 {
            return None;
        }
        let count = (list[0] as u32 as usize).min(slots);
        return Some(list[1..=count].to_vec());
    }
}

// Returns the cache keys the process holds open in the folder, checking only wanted or new files if given.
fn sample_keys(
    dir: &Path,
    folder: Folder,
    pid: u32,
    wanted: Option<&BTreeSet<String>>,
    since_ms: i64,
    stop: &AtomicBool,
) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return keys;
    };
    for entry in entries.flatten() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Some(key) = folder.key(&entry.file_name().to_string_lossy()).filter(|key| !keys.contains(key)) else {
            continue;
        };
        let new = entry.metadata().is_ok_and(|meta| created_ms(&meta) >= since_ms);
        if wanted.is_some_and(|wanted| !wanted.contains(&key) && !new) {
            continue;
        }
        if holders(&entry.path()).is_some_and(|ids| ids.contains(&(pid as usize))) {
            keys.insert(key);
        }
    }
    keys
}

// Samples which cache files the warm holds until told to stop, more slowly once it has found one.
fn sample_until(
    dir: &Path,
    folder: Folder,
    pid: u32,
    known: &BTreeSet<String>,
    since_ms: i64,
    stop: &AtomicBool,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut round = 0;
    while !stop.load(Ordering::Acquire) {
        let wanted: BTreeSet<String> = known.union(&found).cloned().collect();
        let full = wanted.is_empty() || (found.is_empty() && round % FULL_SAMPLE_EVERY == FULL_SAMPLE_EVERY - 1);
        found.extend(sample_keys(dir, folder, pid, (!full).then_some(&wanted), since_ms, stop));
        round += 1;
        let wait = if found.is_empty() { SAMPLE_UNTIL_FOUND } else { SAMPLE_AFTER_FOUND };
        let started = Instant::now();
        while started.elapsed() < wait && !stop.load(Ordering::Acquire) {
            std::thread::sleep(SAMPLE_STEP);
        }
    }
    found
}

pub(super) struct Sampler {
    stop: Arc<AtomicBool>,
    task: JoinHandle<BTreeSet<String>>,
}

impl Sampler {
    // Starts sampling which cache files a warm holds, or gives nothing when the vendor's files are not named.
    pub(super) fn start(
        vendor: Vendor,
        api: &str,
        pid: u32,
        known: &BTreeSet<String>,
        since_ms: i64,
    ) -> Option<Sampler> {
        let folder = folder(vendor, api).filter(|_| gpu::caps(vendor).cache_files_named)?;
        let dir = folder.path()?;
        let (stop, known) = (Arc::new(AtomicBool::new(false)), known.clone());
        let flag = Arc::clone(&stop);
        let task = host::spawn_blocking(move || sample_until(&dir, folder, pid, &known, since_ms, &flag));
        Some(Sampler { stop, task })
    }
}

// Stops the sampler and returns the cache keys it found, empty when there was none.
pub(super) async fn sampled(sampler: Option<Sampler>) -> BTreeSet<String> {
    let Some(sampler) = sampler else {
        return BTreeSet::new();
    };
    sampler.stop.store(true, Ordering::Release);
    sampler.task.await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-holders-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_file_this_process_holds_open_names_this_process() {
        let dir = temp_dir("holders");
        let path = dir.join("0f6da91d1a2b3c4d.nvph");
        let held = std::fs::File::create(&path).unwrap();
        let ids = holders(&path).expect("Windows lists who holds the file");
        assert!(ids.contains(&(std::process::id() as usize)), "{ids:?}");
        drop(held);
        assert!(holders(&dir.join("missing.nvph")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compile_learns_the_file_it_holds() {
        const I1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let dir = temp_dir("sample");
        std::fs::write(dir.join(I1), vec![0u8; 4_096]).unwrap();
        std::fs::write(dir.join("index.bin"), [0u8; 10]).unwrap();
        let held = std::fs::File::open(dir.join(I1)).unwrap();
        let stop = AtomicBool::new(false);
        let found = sample_keys(&dir, Folder::Intel, std::process::id(), None, 0, &stop);
        assert_eq!(found, BTreeSet::from([I1.to_string()]));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
