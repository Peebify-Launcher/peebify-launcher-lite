// ------------ Recording Writer ------------
// Appends each new shader, root signature and pipeline the hooks hand over to the recording from its own thread, keyed
// by SHA-1 and never twice, until Peebify's stop; notes first create times while the launcher leaves creates.bin.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peebify_helpers::common::process::{open_unlinked, rename_unlinked};
use peebify_helpers::shaders::dxbc::Container;
use peebify_helpers::shaders::helper_log::{
    LineLog, DLL_LOG_KEPT, DLL_LOG_NAME, DLL_LOG_OLDER, EARLY_ROOTS_LINE, LIMIT_REACHED_LINE, LOG_LIMIT,
};
use peebify_helpers::shaders::pack::{self, sha1_of, Key, Record, Scan};
use peebify_helpers::shaders::session::{
    create_record, session_mark, COMMAND_STOP, CREATES_LIMIT, CREATES_NAME, CREATE_RECORD, RECORDING_ASIDE_SUFFIX,
};

const MIN_SHADER: usize = 32;
const MAX_SHADER: usize = 16 << 20;
const MAX_BLOB: usize = 1 << 20;
const MAX_QUEUE: usize = 256 << 20;
const BLOB_HEADROOM: usize = 16 << 20;
const CLAIM_CHUNK: usize = 256;
const DRAIN_EVERY: Duration = Duration::from_secs(1);
const SETTLE: Duration = Duration::from_millis(100);
const PROGRESS_EVERY: Duration = Duration::from_secs(5);
const KIND_SHADER: u8 = 0;
const KIND_BLOB: u8 = 1;
const KIND_ITEM: u8 = 2;
const KIND_CHECKSUM: u8 = 0x80;
const BLOB_HEAD: u64 = 25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    Invalid,
    Full,
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct SeenKey {
    hash: u128,
    len: u32,
    kind: u8,
}

enum Entry {
    Blob(Key, Vec<u8>),
    Item(Key, Vec<u8>, Option<u32>),
    Time(Key, u32),
}

impl Entry {
    // Returns how many queue bytes the entry takes.
    fn len(&self) -> usize {
        match self {
            Entry::Blob(_, bytes) | Entry::Item(_, bytes, _) => bytes.len(),
            Entry::Time(..) => CREATE_RECORD,
        }
    }

    // Returns the key the entry is saved under.
    fn key(&self) -> Key {
        match self {
            Entry::Blob(key, _) | Entry::Item(key, ..) | Entry::Time(key, _) => *key,
        }
    }

    // Returns how many bytes the entry adds to the recording, zero for a create time alone.
    fn on_disk(&self) -> u64 {
        match self {
            Entry::Blob(_, bytes) => BLOB_HEAD + bytes.len() as u64,
            Entry::Item(_, encoded, _) => encoded.len() as u64,
            Entry::Time(..) => 0,
        }
    }

    // Returns the create time record for the entry, or nothing when it has no time.
    fn create_time(&self) -> Option<[u8; CREATE_RECORD]> {
        match self {
            Entry::Item(key, _, Some(micros)) | Entry::Time(key, micros) => Some(create_record(key, *micros)),
            Entry::Item(_, _, None) | Entry::Blob(..) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wrote {
    Nothing,
    Shader,
    Item,
}

struct Queue {
    items: VecDeque<Entry>,
    bytes: usize,
    dropped: u64,
}

impl Queue {
    // Queues the entry when it fits the room, telling whether the queue was empty before.
    fn add(&mut self, entry: Entry, room: usize) -> Result<bool, Refused> {
        if self.bytes + entry.len() > room {
            self.dropped += 1;
            return Err(Refused::Full);
        }
        let was_empty = self.items.is_empty();
        self.bytes += entry.len();
        self.items.push_back(entry);
        Ok(was_empty)
    }
}

#[derive(Default)]
struct Seen {
    blobs: HashMap<SeenKey, Key>,
    items: HashSet<SeenKey>,
    file: HashSet<Key>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    items: VecDeque::new(),
    bytes: 0,
    dropped: 0,
});
static WAKE: Condvar = Condvar::new();
static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
static LOG: OnceLock<Mutex<LineLog<File>>> = OnceLock::new();
static DEAD: AtomicBool = AtomicBool::new(false);
static FULL: AtomicBool = AtomicBool::new(false);
static HALTED: AtomicBool = AtomicBool::new(false);
static TIMES: AtomicBool = AtomicBool::new(false);
static COMMAND: AtomicPtr<AtomicU32> = AtomicPtr::new(core::ptr::null_mut());

// Tells whether Peebify asked the recording to stop, remembering the answer once it did.
pub fn halted() -> bool {
    if HALTED.load(Ordering::Acquire) {
        return true;
    }
    let command = COMMAND.load(Ordering::Acquire);
    let asked = !command.is_null() && unsafe { &*command }.load(Ordering::Acquire) == COMMAND_STOP;
    if asked {
        HALTED.store(true, Ordering::Release);
    }
    asked
}

// Tells whether the recording failed and stopped for good.
pub fn failed() -> bool {
    DEAD.load(Ordering::Acquire)
}

// Tells whether no more entries are taken, because of a failure, the size limit or a stop.
pub fn stopped() -> bool {
    DEAD.load(Ordering::Acquire) || FULL.load(Ordering::Acquire) || halted()
}

// Locks the mutex, carrying on even when another thread panicked holding it.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Returns the set of entries already seen this session.
fn seen() -> &'static Mutex<Seen> {
    SEEN.get_or_init(Default::default)
}

// ------------ The Recorder's Log ------------
// recorder.log beside the recording, refused when it or its folder is a link; past the launcher's size it becomes
// recorder.old.log. Every part of the DLL writes through the shared line writer, which stamps, masks and caps.

// Opens the recorder log at its end, moving it aside first when it has grown past its size.
fn reset_if_large(path: &Path) -> std::io::Result<(File, u64)> {
    let mut file = open_unlinked(path)?;
    let mut length = file.metadata()?.len();
    if length > DLL_LOG_KEPT {
        drop(file);
        let kept = rename_unlinked(path, OsStr::new(DLL_LOG_OLDER)).is_ok();
        file = open_unlinked(path)?;
        if !kept {
            file.set_len(0)?;
        }
        length = file.metadata()?.len();
    }
    file.seek(SeekFrom::End(0))?;
    Ok((file, length))
}

// Opens the recorder log in the folder once, leaving logging off when it cannot be opened.
pub fn open_log(dir: &Path) {
    if LOG.get().is_some() {
        return;
    }
    if let Ok((file, used)) = reset_if_large(&dir.join(DLL_LOG_NAME)) {
        let _ = LOG.set(Mutex::new(LineLog::new(file, used as usize, LOG_LIMIT)));
    }
}

// Writes a line to the recorder log, doing nothing when no log is open.
pub fn log(line: &str) {
    if let Some(log) = LOG.get() {
        locked(log).write(line);
    }
}

// ------------ Taking Entries On The Game's Threads ------------
// A shader is cut to its DXBC container's size, keyed like one read from the game's files, and known again by a fast
// hash, so SHA-1 runs once a session per shader. The seen set and the queue are never locked together.

// Returns the bytes cut to the DXBC container's own size, or all of them when it is not one.
fn trimmed(bytes: &[u8]) -> &[u8] {
    Container::parse(bytes).map_or(bytes, |container| container.bytes())
}

// Returns the DXBC checksum of a shader, or nothing when it is missing or looks made up.
fn checksum(bytes: &[u8]) -> Option<u128> {
    let sum: [u8; 16] = bytes.get(4..20)?.try_into().ok()?;
    let degenerate = sum.iter().all(|b| *b == sum[0]);
    (bytes.starts_with(b"DXBC") && !degenerate).then(|| u128::from_le_bytes(sum))
}

// Mixes one word into a running fast hash.
fn mix(hash: u64, word: u64, k: u64) -> u64 {
    let x = (hash ^ word).wrapping_mul(k);
    x ^ (x >> 31)
}

// Returns a fast 128-bit hash of the bytes, for knowing an entry again without SHA-1.
fn word_hash(bytes: &[u8]) -> u128 {
    const K1: u64 = 0x9e37_79b9_7f4a_7c15;
    const K2: u64 = 0xc2b2_ae3d_27d4_eb4f;
    let length = bytes.len() as u64;
    let (mut a, mut b) = (K1 ^ length, K2 ^ length.rotate_left(32));
    let words = bytes.chunks_exact(8);
    let tail = words.remainder();
    for word in words {
        let word = u64::from_le_bytes(word.try_into().unwrap_or([0; 8]));
        a = mix(a, word, K1);
        b = mix(b, word.rotate_left(29), K2);
    }
    let mut last = [0u8; 8];
    last[..tail.len()].copy_from_slice(tail);
    let last = u64::from_le_bytes(last) ^ ((tail.len() as u64) << 59);
    a = mix(mix(a, last, K1), length, K2);
    b = mix(mix(b, last.rotate_left(29), K2), length, K1);
    (u128::from(a) << 64) | u128::from(b)
}

// Returns the quick lookup key for the bytes, from the DXBC checksum when it has one.
fn seen_key(bytes: &[u8], kind: u8) -> SeenKey {
    let len = bytes.len() as u32;
    match checksum(bytes) {
        Some(hash) => SeenKey { hash, len, kind: kind | KIND_CHECKSUM },
        None => SeenKey { hash: word_hash(bytes), len, kind },
    }
}

// Returns the SHA-1 key of a shader or blob, queueing it only when the session and file lack it.
fn blob_in(
    seen: &Mutex<Seen>,
    bytes: &[u8],
    kind: u8,
    push: impl FnOnce(Entry) -> Result<(), Refused>,
) -> Result<Key, Refused> {
    let seen_key = seen_key(bytes, kind);
    if let Some(key) = locked(seen).blobs.get(&seen_key) {
        return Ok(*key);
    }
    let key = sha1_of(bytes);
    {
        let mut held = locked(seen);
        if held.file.contains(&key) {
            held.blobs.insert(seen_key, key);
            return Ok(key);
        }
    }
    push(Entry::Blob(key, bytes.to_vec()))?;
    locked(seen).blobs.insert(seen_key, key);
    Ok(key)
}

// Queues a record once per session, or just its create time when the recording already holds it.
fn item_in(
    seen: &Mutex<Seen>,
    encoded: Vec<u8>,
    micros: Option<u32>,
    timed: bool,
    push: impl FnOnce(Entry) -> Result<(), Refused>,
) -> Result<(), Refused> {
    let seen_key = seen_key(&encoded, KIND_ITEM);
    if locked(seen).items.contains(&seen_key) {
        return Ok(());
    }
    if pack::decode_framed(&encoded).is_none() {
        return Err(Refused::Invalid);
    }
    let key = sha1_of(&encoded);
    let held = locked(seen).file.contains(&key);
    if !held {
        push(Entry::Item(key, encoded, micros))?;
    } else if let Some(micros) = micros.filter(|_| timed) {
        let _ = push(Entry::Time(key, micros));
    }
    locked(seen).items.insert(seen_key);
    Ok(())
}

// Puts an entry on the queue and wakes the writer, refusing when stopped or full.
fn push(entry: Entry, room: usize) -> Result<(), Refused> {
    let mut queue = locked(&QUEUE);
    if stopped() {
        return Err(Refused::Stopped);
    }
    if queue.add(entry, room)? {
        WAKE.notify_one();
    }
    Ok(())
}

// Takes a shader's bytecode for the recording and returns its key, refusing what is not DXBC.
pub fn submit(bytes: &[u8]) -> Result<Key, Refused> {
    if stopped() {
        return Err(Refused::Stopped);
    }
    if bytes.len() < MIN_SHADER || bytes.len() > MAX_SHADER || !bytes.starts_with(b"DXBC") {
        return Err(Refused::Invalid);
    }
    blob_in(seen(), trimmed(bytes), KIND_SHADER, |entry| push(entry, MAX_QUEUE))
}

// Returns the key a shader is saved under without queueing it, or nothing when it is not DXBC.
pub fn shader_key(bytes: &[u8]) -> Option<Key> {
    if bytes.len() < MIN_SHADER || bytes.len() > MAX_SHADER || !bytes.starts_with(b"DXBC") {
        return None;
    }
    let bytes = trimmed(bytes);
    let known = locked(seen()).blobs.get(&seen_key(bytes, KIND_SHADER)).copied();
    Some(known.unwrap_or_else(|| sha1_of(bytes)))
}

// Takes a root signature blob for the recording and returns its key, refusing empty or oversized ones.
pub fn submit_blob(bytes: &[u8]) -> Result<Key, Refused> {
    if stopped() {
        return Err(Refused::Stopped);
    }
    if bytes.is_empty() || bytes.len() > MAX_BLOB {
        return Err(Refused::Invalid);
    }
    blob_in(seen(), bytes, KIND_BLOB, |entry| push(entry, MAX_QUEUE + BLOB_HEADROOM))
}

// Takes a pipeline or layout record for the recording, with its create time when known.
pub fn submit_item(record: &Record, micros: Option<u32>) -> Result<(), Refused> {
    if stopped() {
        return Err(Refused::Stopped);
    }
    item_in(seen(), pack::encode(record), micros, TIMES.load(Ordering::Acquire), |entry| push(entry, MAX_QUEUE))
}

// ------------ The Recording File ------------
// Opened only when neither it nor its folder is a link. A recording that can't be read is set aside next to it and a
// new one is started; new entries go after the last whole record.

// Opens the recording, setting an unreadable one aside and starting a new file in its place.
fn open_recording(path: &Path) -> std::io::Result<(File, Scan)> {
    let mut file = open_unlinked(path)?;
    let scan = pack::scan_pack(&mut file)?;
    if scan.good > 0 || file.metadata()?.len() == 0 {
        return Ok((file, scan));
    }
    drop(file);
    let mut aside = path.file_name().unwrap_or_default().to_os_string();
    aside.push(RECORDING_ASIDE_SUFFIX);
    rename_unlinked(path, &aside)?;
    log(&format!(
        "the recording could not be read, so it was kept as {} and a new one was started",
        aside.to_string_lossy()
    ));
    let mut file = open_unlinked(path)?;
    let scan = pack::scan_pack(&mut file)?;
    Ok((file, scan))
}

// Opens the recording at the end of its last whole record and returns the keys it already holds.
fn resume_recording(path: &Path) -> std::io::Result<(File, HashSet<Key>)> {
    let (mut file, scan) = open_recording(path)?;
    let mut keys: HashSet<Key> = scan.blobs;
    keys.extend(scan.items);
    if scan.good == 0 {
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&pack::header())?;
    } else {
        file.set_len(scan.good)?;
        file.seek(SeekFrom::Start(scan.good))?;
    }
    Ok((file, keys))
}

// Marks each entry in the batch as now in the file and tells which ones were new.
fn claim(file: &mut HashSet<Key>, batch: &[Entry]) -> Vec<bool> {
    batch.iter().map(|entry| !matches!(entry, Entry::Time(..)) && file.insert(entry.key())).collect()
}

// Writes one entry to the recording and tells whether it was a shader, an item or nothing.
fn write_entry(out: &mut impl Write, entry: &Entry) -> std::io::Result<Wrote> {
    match entry {
        Entry::Blob(key, bytes) => pack::write_blob(out, key, bytes).map(|()| Wrote::Shader),
        Entry::Item(_, encoded, _) => out.write_all(encoded).map(|()| Wrote::Item),
        Entry::Time(..) => Ok(Wrote::Nothing),
    }
}

struct Times {
    file: File,
    room: u64,
}

impl Times {
    // Opens the create times file the launcher left and starts this session in it, or nothing.
    fn open(dir: &Path) -> Option<Times> {
        let path = dir.join(CREATES_NAME);
        std::fs::symlink_metadata(&path).ok()?;
        let mut file = open_unlinked(&path).ok()?;
        let room = CREATES_LIMIT.checked_sub(file.seek(SeekFrom::End(0)).ok()? + CREATE_RECORD as u64)?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as u32);
        file.write_all(&session_mark(started)).ok()?;
        Some(Times { file, room })
    }

    // Appends create time records while there is room, telling whether they were written.
    fn add(&mut self, records: &[u8]) -> bool {
        let fits = records.len() as u64 <= self.room;
        self.room = self.room.saturating_sub(records.len() as u64);
        fits && self.file.write_all(records).is_ok()
    }
}

// ------------ The Writer Thread ------------
// Logs what was saved at the first change, then every 5 s at most, with how many pipelines came too early.
// Past the size limit it keeps only new shaders and pipelines that use one, and stops at a quarter more.

// Returns the size at which recording stops, a quarter past the limit.
fn hard_limit(limit: u64) -> u64 {
    limit.saturating_add(limit / 4)
}

// Tells whether to write an entry, keeping only pipelines that use a new shader once over the limit.
fn keeps(entry: &Entry, selective: bool, new_shaders: &HashSet<Key>) -> bool {
    match entry {
        _ if !selective => true,
        Entry::Item(_, encoded, _) => {
            pack::decode_framed(encoded).is_some_and(|record| record.keys().iter().any(|key| new_shaders.contains(key)))
        }
        _ => true,
    }
}

struct Progress {
    known: usize,
    logged: u32,
    early: &'static AtomicU32,
    early_logged: u32,
    at: Option<Instant>,
}

impl Progress {
    // Tells whether a progress line is due because something changed and enough time passed.
    fn due(&self, saved: u32, early: u32, now: Instant, force: bool) -> bool {
        let changed = saved != self.logged || early != self.early_logged;
        changed && (force || self.at.is_none_or(|at| now.duration_since(at) >= PROGRESS_EVERY))
    }

    // Logs how many entries were saved and how many pipelines came too early, when due.
    fn report(&mut self, saved: u32, force: bool) {
        let (now, early) = (Instant::now(), self.early.load(Ordering::Relaxed));
        if !self.due(saved, early, now, force) {
            return;
        }
        if saved != self.logged {
            log(&format!("{saved} new entries saved, {} in the recording", self.known + saved as usize));
        }
        if early != self.early_logged {
            log(&format!("{early}{EARLY_ROOTS_LINE}"));
        }
        (self.logged, self.early_logged, self.at) = (saved, early, Some(now));
    }
}

// Logs the failure, stops taking entries for good and tells the launcher why.
fn give_up(what: &str, error: &std::io::Error, on_failed: &impl Fn(&str)) {
    log(&format!("the recording could not be {what}, so recording stopped ({error})"));
    {
        let mut queue = locked(&QUEUE);
        DEAD.store(true, Ordering::Release);
        queue.items.clear();
        queue.bytes = 0;
    }
    on_failed(&format!("The recording could not be {what} ({error})."));
}

// Stops taking entries because the recording reached its hard size limit, and logs it.
fn reach_limit(limit: u64) {
    let mut queue = locked(&QUEUE);
    FULL.store(true, Ordering::Release);
    queue.items.clear();
    queue.bytes = 0;
    drop(queue);
    log(&format!("the recording reached its {}{LIMIT_REACHED_LINE}", limit >> 20));
}

// Stops on Peebify's request, flushes what was written and logs how many waiting entries were dropped.
fn halt(out: &mut impl Write, saved: u32, waiting: usize, on_stopped: &impl Fn()) {
    let dropped = {
        let mut queue = locked(&QUEUE);
        HALTED.store(true, Ordering::Release);
        let dropped = waiting + queue.items.len();
        queue.items.clear();
        queue.bytes = 0;
        dropped
    };
    match out.flush() {
        Ok(()) => log(&format!(
            "Peebify stopped the recording: {saved} new entries were saved and {dropped} still waiting were dropped"
        )),
        Err(error) => log(&format!("Peebify stopped the recording, but its last entries could not be written ({error})")),
    }
    on_stopped();
}

// Starts the writer thread that saves queued entries to the recording until a stop, failure or limit.
pub fn start(
    path: &Path,
    limit: u64,
    command: &'static AtomicU32,
    early: &'static AtomicU32,
    on_saved: impl Fn(u32) + Send + 'static,
    on_failed: impl Fn(&str) + Send + 'static,
    on_stopped: impl Fn() + Send + 'static,
) -> std::io::Result<()> {
    COMMAND.store(core::ptr::from_ref(command).cast_mut(), Ordering::Release);
    HALTED.store(false, Ordering::Release);
    let mut times = path.parent().and_then(Times::open);
    TIMES.store(times.is_some(), Ordering::Release);
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("peebify-shader-writer".into())
        .spawn(move || {
            let opened = resume_recording(&path).and_then(|(mut file, keys)| Ok((file.stream_position()?, file, keys)));
            let (mut written, file, keys) = match opened {
                Ok(opened) => opened,
                Err(error) => return give_up("opened", &error, &on_failed),
            };
            let known = keys.len();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            log(&format!("recording to {name} ({known} entries already in it)"));
            locked(seen()).file = keys;
            let mut selective = limit > 0 && written >= limit;
            if limit > 0 && written >= hard_limit(limit) {
                reach_limit(limit);
            }
            let mut new_shaders: HashSet<Key> = HashSet::new();
            let mut out = BufWriter::with_capacity(1 << 20, file);
            let (mut saved, mut shaders) = (0u32, 0u32);
            let mut reported_drops = 0u64;
            let mut progress = Progress { known, logged: 0, early, early_logged: 0, at: None };
            loop {
                let batch: Vec<Entry> = {
                    let mut queue = locked(&QUEUE);
                    if queue.items.is_empty() {
                        queue = WAKE
                            .wait_timeout(queue, DRAIN_EVERY)
                            .map(|(guard, _)| guard)
                            .unwrap_or_else(|poisoned| poisoned.into_inner().0);
                        if !queue.items.is_empty() {
                            drop(queue);
                            std::thread::sleep(SETTLE);
                            queue = locked(&QUEUE);
                        }
                    }
                    if queue.dropped != reported_drops {
                        log(&format!("the queue was full, {} entries were skipped", queue.dropped));
                        reported_drops = queue.dropped;
                    }
                    queue.items.drain(..).collect()
                };
                if halted() {
                    progress.report(saved, true);
                    halt(&mut out, saved, batch.len(), &on_stopped);
                    return;
                }
                if batch.is_empty() {
                    progress.report(saved, false);
                    continue;
                }
                let fresh: Vec<bool> =
                    batch.chunks(CLAIM_CHUNK).flat_map(|chunk| claim(&mut locked(seen()).file, chunk)).collect();
                let shaders_before = shaders;
                let mut outcome = Ok(());
                let mut timed = Vec::new();
                for (entry, fresh) in batch.iter().zip(fresh) {
                    if FULL.load(Ordering::Acquire) {
                        break;
                    }
                    if let (Some(_), Some(record)) = (&times, entry.create_time()) {
                        timed.extend(record);
                    }
                    if !fresh || !keeps(entry, selective, &new_shaders) {
                        continue;
                    }
                    match write_entry(&mut out, entry) {
                        Ok(Wrote::Nothing) => {}
                        Ok(wrote) => {
                            saved += 1;
                            shaders += u32::from(wrote == Wrote::Shader);
                            written += entry.on_disk();
                            if selective && wrote == Wrote::Shader {
                                new_shaders.insert(entry.key());
                            }
                            if limit > 0 && written >= limit && !selective {
                                selective = true;
                                log(&format!(
                                    "the recording reached its {} MB limit, so it keeps only new shaders and the                                      pipelines that use them",
                                    limit >> 20
                                ));
                            }
                            if limit > 0 && written >= hard_limit(limit) {
                                reach_limit(limit);
                            }
                        }
                        Err(error) => {
                            outcome = Err(error);
                            break;
                        }
                    }
                }
                if !timed.is_empty() && times.as_mut().is_some_and(|times| !times.add(&timed)) {
                    times = None;
                }
                if let Err(error) = outcome.and_then(|()| out.flush()) {
                    progress.report(saved, true);
                    give_up("written", &error, &on_failed);
                    return;
                }
                let size: usize = batch.iter().map(Entry::len).sum();
                drop(batch);
                {
                    let mut queue = locked(&QUEUE);
                    queue.bytes = queue.bytes.saturating_sub(size);
                }
                if shaders != shaders_before {
                    on_saved(shaders);
                }
                progress.report(saved, FULL.load(Ordering::Acquire));
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests;
