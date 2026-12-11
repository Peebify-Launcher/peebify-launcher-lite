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
use peebify_helpers::shaders::vulkan;

const MIN_SHADER: usize = 32;
const MAX_SHADER: usize = 16 << 20;
const MAX_BLOB: usize = 1 << 20;
const MAX_QUEUE: usize = 256 << 20;
const BLOB_HEADROOM: usize = 16 << 20;
const EARLY_QUEUE: usize = 28 << 20;
const EARLY_HEADROOM: usize = 4 << 20;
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
static STARTED: AtomicBool = AtomicBool::new(false);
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

// Returns the queue's room for an entry, much smaller until the writer starts so a recording never armed holds little.
fn room_for(room: usize, started: bool) -> usize {
    match started {
        true => room,
        false => EARLY_QUEUE + room.saturating_sub(MAX_QUEUE).min(EARLY_HEADROOM),
    }
}

// Puts an entry on the queue and wakes the writer, refusing when stopped or full.
fn push(entry: Entry, room: usize) -> Result<(), Refused> {
    let mut queue = locked(&QUEUE);
    if stopped() {
        return Err(Refused::Stopped);
    }
    if queue.add(entry, room_for(room, STARTED.load(Ordering::Acquire)))? {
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

// Takes a Vulkan SPIR-V module for the recording and returns its key, refusing what is not one.
pub fn submit_spirv(bytes: &[u8]) -> Result<Key, Refused> {
    if stopped() {
        return Err(Refused::Stopped);
    }
    if !vulkan::is_spirv(bytes) {
        return Err(Refused::Invalid);
    }
    blob_in(seen(), bytes, KIND_SHADER, |entry| push(entry, MAX_QUEUE))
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

// Drops everything waiting and takes nothing more, for entries held before a recording that never started.
pub fn discard() {
    let mut queue = locked(&QUEUE);
    DEAD.store(true, Ordering::Release);
    queue.items.clear();
    queue.bytes = 0;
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
    STARTED.store(true, Ordering::Release);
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

// ------------ Recording Writer Tests ------------
// The keys a shader, root signature or pipeline is saved under, the recording's limit and stop, what counts as
// saved, and threads and full queues that never lose or repeat an entry.
#[cfg(test)]
mod tests {
    use super::*;
    use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso, InputElement};

    static EARLY: AtomicU32 = AtomicU32::new(0);

    fn shader(seed: u8) -> Vec<u8> {
        let mut bytes = vec![seed; 3000];
        bytes[..4].copy_from_slice(b"DXBC");
        bytes
    }

    fn container(code: &[u8]) -> Vec<u8> {
        let size = 36 + 8 + code.len();
        let mut bytes = b"DXBC".to_vec();
        bytes.extend((1..=16).collect::<Vec<u8>>());
        for word in [1u32, size as u32, 1, 36] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(b"SHEX");
        bytes.extend((code.len() as u32).to_le_bytes());
        bytes.extend(code);
        bytes
    }

    #[test]
    fn a_shader_with_data_after_its_container_gets_the_key_of_the_container_alone() {
        let whole = container(&[7u8; 64]);
        let mut padded = whole.clone();
        padded.extend([0xAB; 40]);
        assert_eq!(trimmed(&padded), &whole[..]);
        assert_eq!(sha1_of(trimmed(&padded)), sha1_of(&whole), "the same key a shader read from the game's files gets");
        assert_eq!(seen_key(trimmed(&padded), KIND_SHADER), seen_key(&whole, KIND_SHADER));
        assert_eq!(
            Container::parse(trimmed(&padded)).map(|c| c.bytes().len()),
            Some(whole.len()),
            "so it can be shared"
        );

        let mut bogus = padded.clone();
        bogus[24..28].copy_from_slice(&(padded.len() as u32 + 1).to_le_bytes());
        assert_eq!(trimmed(&bogus), &bogus[..], "a stated size past the end keeps every byte");
        assert_eq!(trimmed(&shader(3)), &shader(3)[..], "and so does a container that does not read");
    }

    #[test]
    fn a_pipeline_loaded_from_a_library_is_saved_without_a_create_time() {
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        assert_eq!(item_in(&seen, pack::encode(&compute(6)), None, true, queued(&queue, usize::MAX)), Ok(()));
        assert!(
            matches!(locked(&queue).items.front(), Some(entry @ Entry::Item(_, _, None)) if entry.create_time().is_none())
        );
        let item = pack::encode(&compute(7));
        locked(&seen).file.insert(sha1_of(&item));
        assert_eq!(item_in(&seen, item, None, true, queued(&queue, usize::MAX)), Ok(()));
        assert_eq!(locked(&queue).items.len(), 1, "one already saved adds no time either");
    }

    fn wait_for(done: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        done()
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-recorder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn compute(seed: u8) -> Record<'static> {
        Record::Compute12(ComputePso { root_signature: [seed; 20], shader: [seed; 20], node_mask: 0, flags: 0 })
    }

    fn queued(into: &Mutex<Queue>, room: usize) -> impl Fn(Entry) -> Result<(), Refused> + '_ {
        move |entry| locked(into).add(entry, room).map(|_| ())
    }

    fn empty_queue() -> Mutex<Queue> {
        Mutex::new(Queue { items: VecDeque::new(), bytes: 0, dropped: 0 })
    }

    #[test]
    fn a_recording_stops_when_peebify_says_stop_stops_at_its_exact_limit_and_refuses_a_linked_file() {
        static STOP: AtomicU32 = AtomicU32::new(0);
        static SAVED: AtomicU32 = AtomicU32::new(0);
        static STOPPED: AtomicU32 = AtomicU32::new(0);
        let dir = scratch("stop");
        let path = dir.join("recording.pack");
        let saved = |shaders| SAVED.store(shaders, Ordering::Release);
        let stopped_now = || {
            STOPPED.fetch_add(1, Ordering::AcqRel);
        };
        start(&path, 0, &STOP, &EARLY, saved, |_| {}, stopped_now).unwrap();
        assert!(submit(&shader(21)).is_ok() && submit(&shader(22)).is_ok());
        assert!(wait_for(|| SAVED.load(Ordering::Acquire) == 2));
        let kept = std::fs::metadata(&path).unwrap().len();
        STOP.store(COMMAND_STOP, Ordering::Release);
        assert!(stopped());
        assert_eq!(submit(&shader(23)), Err(Refused::Stopped), "nothing is taken once the stop is in the session");
        assert!(wait_for(|| STOPPED.load(Ordering::Acquire) == 1), "the writer reports the stop");
        STOP.store(0, Ordering::Release);
        assert!(stopped() && submit(&shader(24)).is_err(), "a stop is never taken back");
        std::thread::sleep(Duration::from_millis(300));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len() as u64, kept);
        assert_eq!(pack::parse(&bytes).unwrap().len(), 2, "what was saved before the stop stays");
        let _ = std::fs::remove_dir_all(&dir);

        static LIMIT: AtomicU32 = AtomicU32::new(0);
        let dir = scratch("limit");
        let path = dir.join("recording.pack");
        start(&path, 4096, &LIMIT, &EARLY, |_| {}, |_| {}, || {}).unwrap();
        for seed in 1..=3 {
            assert!(submit(&shader(seed)).is_ok());
        }
        assert!(wait_for(|| FULL.load(Ordering::Acquire)));
        assert!(submit(&shader(9)).is_err());
        std::thread::sleep(Duration::from_millis(500));
        let length = std::fs::metadata(&path).unwrap().len();
        assert_eq!(length, pack::HEADER_LEN as u64 + 2 * (BLOB_HEAD + 3000), "it stops once the file passes the limit");
        let _ = std::fs::remove_dir_all(&dir);

        static LINKED: AtomicU32 = AtomicU32::new(0);
        static REPORTED: Mutex<String> = Mutex::new(String::new());
        let dir = scratch("linked");
        let target = dir.join("protected.dll");
        std::fs::write(&target, b"keep me").unwrap();
        std::fs::hard_link(&target, dir.join("recording.pack")).unwrap();
        let failed_now = |message: &str| *locked(&REPORTED) = message.to_string();
        start(&dir.join("recording.pack"), 0, &LINKED, &EARLY, |_| {}, failed_now, || {}).unwrap();
        assert!(wait_for(failed), "a recording that can't be opened stops the hooks queueing");
        assert!(locked(&REPORTED).starts_with("The recording could not be opened"));
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn past_the_limit_only_new_shaders_and_the_pipelines_that_use_them_are_kept() {
        let item = pack::encode(&Record::Compute12(ComputePso {
            root_signature: [7; 20],
            shader: [5; 20],
            node_mask: 0,
            flags: 0,
        }));
        let entry = Entry::Item(sha1_of(&item), item, Some(900));
        let blob = Entry::Blob([6; 20], vec![1, 2, 3]);
        let none = HashSet::new();
        assert!(
            keeps(&entry, false, &none) && keeps(&blob, true, &none),
            "under the limit everything, past it shaders"
        );
        assert!(!keeps(&entry, true, &none), "a pipeline of shaders already saved is left out past the limit");
        assert!(keeps(&entry, true, &HashSet::from([[5; 20]])), "one that uses a shader saved past the limit stays");
        assert_eq!(hard_limit(1024 << 20), 1280 << 20, "it stops for good a quarter past the limit");
    }

    #[test]
    fn only_new_shader_and_root_signature_blobs_count_as_saved_shaders() {
        let (mut out, mut keys) = (Vec::new(), HashSet::new());
        let (a, root) = (shader(5), vec![7u8; 64]);
        let item = pack::encode(&Record::Compute12(ComputePso {
            root_signature: sha1_of(&root),
            shader: [5; 20],
            node_mask: 0,
            flags: 0,
        }));
        let batch = [
            Entry::Blob(sha1_of(&a), a.clone()),
            Entry::Blob(sha1_of(&root), root.clone()),
            Entry::Blob(sha1_of(&a), a),
            Entry::Item(sha1_of(&item), item.clone(), Some(900)),
            Entry::Item(sha1_of(&item), item.clone(), Some(900)),
            Entry::Time(sha1_of(&item), 900),
        ];
        assert_eq!(claim(&mut keys, &batch), [true, true, false, true, false, false], "each key is written once");
        assert_eq!(write_entry(&mut out, &batch[0]).unwrap(), Wrote::Shader);
        assert_eq!(write_entry(&mut out, &batch[1]).unwrap(), Wrote::Shader);
        assert_eq!(write_entry(&mut out, &batch[3]).unwrap(), Wrote::Item, "not a shader");
        assert_eq!(write_entry(&mut out, &batch[5]).unwrap(), Wrote::Nothing);
        let on_disk: u64 = [&batch[0], &batch[1], &batch[3]].iter().map(|e| e.on_disk()).sum();
        assert_eq!(out.len() as u64, on_disk, "the limit counts exactly what reaches the file");
        assert_eq!(batch[3].on_disk(), item.len() as u64, "an item's encoding already has its header");
    }

    #[test]
    fn a_dxbc_checksum_is_the_seen_key_unless_it_is_blank_or_a_bypass_value() {
        let mut bytes = shader(9);
        bytes[4..20].copy_from_slice(&(1..=16).collect::<Vec<u8>>());
        let key = seen_key(&bytes, KIND_SHADER);
        assert_eq!(
            (key.hash, key.kind),
            (u128::from_le_bytes(bytes[4..20].try_into().unwrap()), KIND_SHADER | KIND_CHECKSUM)
        );
        let mut changed = bytes.clone();
        changed[100] ^= 1;
        assert_eq!(seen_key(&changed, KIND_SHADER), key, "the bytes past the checksum are not hashed");
        assert_ne!(seen_key(&bytes, KIND_BLOB), key);
        for fill in [0u8, 1, 2] {
            let mut blank = bytes.clone();
            blank[4..20].fill(fill);
            let key = seen_key(&blank, KIND_SHADER);
            assert_eq!((key.hash, key.kind), (word_hash(&blank), KIND_SHADER), "checksum filled with {fill}");
        }
        assert_eq!(seen_key(b"DXBC1234", KIND_SHADER).kind, KIND_SHADER, "too short to hold a checksum");
    }

    #[test]
    fn the_word_hash_tells_apart_inputs_that_differ_only_in_the_tail_or_the_length() {
        let base = vec![3u8; 21];
        let mut tail = base.clone();
        tail[20] = 4;
        assert_ne!(word_hash(&base), word_hash(&tail));
        assert_ne!(word_hash(&base), word_hash(&base[..20]));
        assert_ne!(word_hash(&[0u8; 8]), word_hash(&[0u8; 16]));
        assert_ne!(word_hash(&[]), word_hash(&[0]));
        assert_eq!(word_hash(&base), word_hash(&base.clone()));
    }

    #[test]
    fn threads_racing_on_shared_shaders_leave_each_one_seen_once() {
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        std::thread::scope(|scope| {
            for thread in 0..8u32 {
                let (seen, queue) = (&seen, &queue);
                scope.spawn(move || {
                    for i in 0..1000u32 {
                        let owner = if i < 500 { u32::MAX } else { thread };
                        let mut bytes = vec![0u8; 64];
                        bytes[..4].copy_from_slice(&i.to_le_bytes());
                        bytes[4..8].copy_from_slice(&owner.to_le_bytes());
                        blob_in(seen, &bytes, KIND_BLOB, queued(queue, usize::MAX)).unwrap();
                    }
                });
            }
        });
        let seen = locked(&seen);
        assert_eq!(seen.blobs.len(), 500 + 8 * 500);
        assert_eq!(seen.blobs.values().collect::<HashSet<_>>().len(), seen.blobs.len());
        assert!(locked(&queue).items.len() >= seen.blobs.len(), "a race may queue one twice, never drop one");
    }

    #[test]
    fn a_refused_push_leaves_nothing_seen_and_a_repeat_at_a_full_queue_is_not_dropped() {
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        let a = shader(1);
        assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, 0)), Err(Refused::Full));
        assert!(locked(&seen).blobs.is_empty());
        assert_eq!(item_in(&seen, pack::encode(&compute(1)), Some(5), false, queued(&queue, 0)), Err(Refused::Full));
        assert!(locked(&seen).items.is_empty());
        assert_eq!(locked(&queue).dropped, 2);

        assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&a)));
        assert_eq!(blob_in(&seen, &a, KIND_SHADER, queued(&queue, 0)), Ok(sha1_of(&a)));
        assert_eq!(locked(&queue).dropped, 2, "a shader already taken is no drop");
    }

    #[test]
    fn what_the_recording_already_holds_is_never_queued_again() {
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        let (old, new) = (shader(1), shader(2));
        let item = pack::encode(&compute(3));
        locked(&seen).file.extend([sha1_of(&old), sha1_of(&item)]);
        assert_eq!(blob_in(&seen, &old, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&old)));
        assert_eq!(item_in(&seen, item.clone(), Some(7), false, queued(&queue, usize::MAX)), Ok(()));
        assert!(locked(&queue).items.is_empty(), "a later session queues nothing it already has");
        assert_eq!(blob_in(&seen, &new, KIND_SHADER, queued(&queue, usize::MAX)), Ok(sha1_of(&new)));
        assert_eq!(locked(&queue).items.len(), 1, "a new shader still is");

        let (seen, timed) = (Mutex::new(Seen::default()), empty_queue());
        locked(&seen).file.insert(sha1_of(&item));
        assert_eq!(item_in(&seen, item.clone(), Some(7), true, queued(&timed, usize::MAX)), Ok(()));
        assert_eq!(item_in(&seen, item.clone(), Some(8), true, queued(&timed, usize::MAX)), Ok(()));
        let queue = locked(&timed);
        assert!(matches!(queue.items.front(), Some(Entry::Time(key, 7)) if *key == sha1_of(&item)));
        assert_eq!(queue.items.len(), 1, "only a pipeline's first create in a session is timed");
    }

    #[test]
    fn an_input_layout_is_queued_once_and_keying_its_shader_hands_nothing_over() {
        use peebify_helpers::shaders::pack::Layout11;
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        let vs = container(&[5u8; 48]);
        let key = shader_key(&vs).unwrap();
        assert_eq!(key, sha1_of(&vs));
        assert!(locked(super::seen()).blobs.values().all(|known| *known != key), "the shader isn't marked as saved");
        let element = InputElement {
            name: "POSITION".into(),
            semantic_index: 0,
            format: 6,
            slot: 0,
            offset: 0,
            class: 0,
            step: 0,
        };
        let layout = pack::encode(&Record::Layout11(Box::new(Layout11 { vs: key, input: vec![element] })));
        assert_eq!(item_in(&seen, layout.clone(), None, true, queued(&queue, usize::MAX)), Ok(()));
        assert_eq!(item_in(&seen, layout.clone(), None, true, queued(&queue, usize::MAX)), Ok(()));
        assert_eq!(locked(&queue).items.len(), 1, "the same layout made again is saved once");
        assert!(matches!(locked(&queue).items.front(), Some(Entry::Item(k, _, None)) if *k == sha1_of(&layout)));

        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        locked(&seen).file.insert(sha1_of(&layout));
        assert_eq!(item_in(&seen, layout, None, true, queued(&queue, usize::MAX)), Ok(()));
        assert!(locked(&queue).items.is_empty(), "nor once more when the recording holds it");
        assert_eq!(shader_key(b"DXBC too short"), None);
    }

    #[test]
    fn a_pipeline_that_would_not_read_back_is_refused_before_it_is_queued() {
        let (seen, queue) = (Mutex::new(Seen::default()), empty_queue());
        let pso = GraphicsPso {
            root_signature: [1; 20],
            shaders: [[2; 20], [3; 20], d3d12::NONE, d3d12::NONE, d3d12::NONE],
            blend: d3d12::default_blend(),
            sample_mask: u32::MAX,
            rasterizer: d3d12::default_rasterizer(),
            depth_stencil: d3d12::default_depth_stencil(),
            input: vec![InputElement {
                name: "A".repeat(200),
                semantic_index: 0,
                format: 6,
                slot: 0,
                offset: 0,
                class: 0,
                step: 0,
            }],
            ib_strip_cut: 0,
            topology: 3,
            num_render_targets: 1,
            rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
            dsv_format: 0,
            sample_count: 1,
            sample_quality: 0,
            node_mask: 0,
            flags: 0,
        };
        let poison = pack::encode(&Record::Graphics12(Box::new(pso)));
        assert_eq!(item_in(&seen, poison, Some(1), false, queued(&queue, usize::MAX)), Err(Refused::Invalid));
        assert!(locked(&queue).items.is_empty() && locked(&seen).items.is_empty());
        assert_eq!(item_in(&seen, pack::encode(&compute(4)), Some(1), false, queued(&queue, usize::MAX)), Ok(()));
    }

    #[test]
    fn before_the_writer_starts_the_queue_holds_about_32_mb_with_a_little_room_kept_for_blobs() {
        assert_eq!(room_for(MAX_QUEUE, true), MAX_QUEUE);
        assert_eq!(room_for(MAX_QUEUE + BLOB_HEADROOM, true), MAX_QUEUE + BLOB_HEADROOM);
        assert_eq!(room_for(MAX_QUEUE, false), 28 << 20);
        assert_eq!(room_for(MAX_QUEUE + BLOB_HEADROOM, false), 32 << 20, "the whole early queue");
        let mut queue = Queue { items: VecDeque::new(), bytes: 0, dropped: 0 };
        let early = room_for(MAX_QUEUE, false);
        while queue.add(Entry::Blob([1; 20], vec![0; 1 << 20]), early).is_ok() {}
        assert_eq!((queue.bytes, queue.dropped), (28 << 20, 1), "a shader past the early cap is refused");
        let blob = room_for(MAX_QUEUE + BLOB_HEADROOM, false);
        assert_eq!(queue.add(Entry::Blob([2; 20], vec![0; 4096]), blob), Ok(false), "a layout still fits");
    }

    #[test]
    fn root_signatures_still_fit_when_the_queue_is_full_and_only_the_first_push_wakes_the_writer() {
        let mut queue = Queue { items: VecDeque::new(), bytes: MAX_QUEUE - 64, dropped: 0 };
        let root = vec![1u8; 512];
        assert_eq!(queue.add(Entry::Blob([1; 20], shader(1)), MAX_QUEUE), Err(Refused::Full));
        assert_eq!(queue.add(Entry::Blob([2; 20], root.clone()), MAX_QUEUE + BLOB_HEADROOM), Ok(true));
        assert_eq!(queue.add(Entry::Blob([3; 20], root), MAX_QUEUE + BLOB_HEADROOM), Ok(false));
        assert_eq!((queue.items.len(), queue.dropped), (2, 1));
    }

    #[test]
    fn creation_times_go_only_into_a_file_the_launcher_left_and_stop_at_its_cap() {
        let dir = scratch("times");
        assert!(Times::open(&dir).is_none(), "no file, no times");
        std::fs::write(dir.join(CREATES_NAME), []).unwrap();
        let mut times = Times::open(&dir).unwrap();
        assert!(times.add(&create_record(&[1; 20], 42_000)));
        drop(times);
        let sessions =
            peebify_helpers::shaders::session::parse_creates(&std::fs::read(dir.join(CREATES_NAME)).unwrap());
        assert_eq!((sessions.len(), sessions[0].times.clone()), (1, vec![([1; 20], 42_000)]));
        let mut nearly = Times::open(&dir).unwrap();
        nearly.room = CREATE_RECORD as u64;
        assert!(nearly.add(&create_record(&[2; 20], 1)));
        assert!(!nearly.add(&create_record(&[3; 20], 1)), "past the cap");
        drop(nearly);
        std::fs::write(dir.join(CREATES_NAME), vec![0u8; CREATES_LIMIT as usize]).unwrap();
        assert!(Times::open(&dir).is_none(), "a full file takes nothing more");
        std::fs::remove_file(dir.join(CREATES_NAME)).unwrap();
        std::fs::write(dir.join("elsewhere.bin"), b"keep me").unwrap();
        std::fs::hard_link(dir.join("elsewhere.bin"), dir.join(CREATES_NAME)).unwrap();
        assert!(Times::open(&dir).is_none(), "a linked file takes nothing");
        assert_eq!(std::fs::read(dir.join("elsewhere.bin")).unwrap(), b"keep me");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_oversized_log_becomes_the_older_file_and_a_small_one_is_kept() {
        let dir = scratch("log");
        let path = dir.join("recorder.log");
        let older = dir.join(DLL_LOG_OLDER);

        assert_eq!(reset_if_large(&path).unwrap().1, 0);
        std::fs::write(&path, vec![b'x'; 1024]).unwrap();
        let (mut file, used) = reset_if_large(&path).unwrap();
        assert_eq!(used, 1024);
        file.write_all(b"next\n").unwrap();
        drop(file);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1029, "new lines go after the kept ones");
        std::fs::write(&older, b"the one before").unwrap();
        std::fs::write(&path, vec![b'x'; DLL_LOG_KEPT as usize + 1]).unwrap();
        let (file, used) = reset_if_large(&path).unwrap();
        let mut log = LineLog::new(file, used as usize, LOG_LIMIT);
        log.write_at(0, "the newest line");
        drop(log);
        assert_eq!(used, 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1970-01-01T00:00:00.000Z the newest line\n");
        assert_eq!(
            std::fs::metadata(&older).unwrap().len(),
            DLL_LOG_KEPT + 1,
            "one older file is kept, replacing the last"
        );
        std::fs::remove_file(&path).unwrap();
        let target = dir.join("protected.txt");
        std::fs::write(&target, vec![b'y'; DLL_LOG_KEPT as usize + 1]).unwrap();
        std::fs::hard_link(&target, &path).unwrap();
        assert!(reset_if_large(&path).is_err(), "a linked log is refused, not moved or cut");
        assert_eq!(std::fs::metadata(&target).unwrap().len(), DLL_LOG_KEPT + 1);
        assert_eq!(std::fs::metadata(&older).unwrap().len(), DLL_LOG_KEPT + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_log_stops_taking_lines_at_its_cap_counting_what_the_file_held() {
        let dir = scratch("log-cap");
        let path = dir.join("recorder.log");
        std::fs::write(&path, vec![b'x'; 1000]).unwrap();
        let (file, used) = reset_if_large(&path).unwrap();
        let mut log = LineLog::new(file, used as usize, 2000);
        for number in 0..100 {
            log.write_at(0, &format!("{number} new entries saved, {number} in the recording"));
        }
        drop(log);
        let text = std::fs::read(&path).unwrap();
        assert!(text.len() <= 2000);
        assert_eq!(String::from_utf8_lossy(&text).matches("size limit").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_is_logged_at_the_first_save_then_at_most_every_five_seconds_unless_forced() {
        let start = Instant::now();
        let mut progress = Progress { known: 0, logged: 0, early: &EARLY, early_logged: 0, at: None };
        assert!(!progress.due(0, 0, start, true), "nothing saved, nothing to say");
        assert!(progress.due(1, 0, start, false), "the first save is logged at once");
        assert!(
            progress.due(0, 3, start, false),
            "and so are the first pipelines left out for an early root signature"
        );
        progress.logged = 1;
        progress.at = Some(start);
        let burst = (2..2000)
            .filter(|saved| progress.due(*saved, 0, start + Duration::from_millis(*saved as u64), false))
            .count();
        assert_eq!(burst, 0, "a loading burst within five seconds adds no lines");
        assert!(!progress.due(1, 9, start + Duration::from_secs(1), false), "nor does a growing count left out");
        assert!(progress.due(5, 0, start + PROGRESS_EVERY, false));
        assert!(progress.due(1, 4, start + PROGRESS_EVERY, false));
        assert!(
            progress.due(5, 0, start + Duration::from_secs(1), true),
            "the limit, a failure or a stop logs it at once"
        );
        assert!(!progress.due(1, 0, start + PROGRESS_EVERY, true), "an unchanged count is not logged again");
    }

    #[test]
    fn a_recording_with_a_damaged_header_is_kept_aside_not_truncated() {
        let dir = scratch("test");
        let path = dir.join("recording.pack");

        let (_, scan) = open_recording(&path).unwrap();
        assert_eq!(scan.good, 0);
        assert!(!dir.join("recording.pack.bad").exists());

        std::fs::write(&path, b"not a pack at all, but someone's work").unwrap();
        let (file, scan) = open_recording(&path).unwrap();
        assert_eq!(scan.good, 0);
        assert_eq!(file.metadata().unwrap().len(), 0);
        assert_eq!(std::fs::read(dir.join("recording.pack.bad")).unwrap(), b"not a pack at all, but someone's work");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recording_in_a_junctioned_folder_is_refused_and_a_plain_one_opens() {
        let dir = scratch("junction");
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("recording.pack"), b"not a pack, and not ours to set aside").unwrap();
        let junction = dir.join("shaders");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&real)
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(open_recording(&junction.join("recording.pack")).is_err());
            assert_eq!(std::fs::read(real.join("recording.pack")).unwrap(), b"not a pack, and not ours to set aside");
            assert!(!real.join("recording.pack.bad").exists());
        }
        assert!(open_recording(&dir.join("recording.pack")).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_after_a_run_of_zeros_are_kept_and_only_a_zero_tail_is_cut() {
        let dir = scratch("zeros");
        let path = dir.join("recording.pack");
        let (a, b) = (shader(1), shader(2));
        let mut pack = pack::header();
        pack::write_blob(&mut pack, &sha1_of(&a), &a).unwrap();
        pack.extend([0u8; 5 * 819]);
        pack::write_blob(&mut pack, &sha1_of(&b), &b).unwrap();
        std::fs::write(&path, &pack).unwrap();

        let (mut file, keys) = resume_recording(&path).unwrap();
        assert_eq!(file.stream_position().unwrap(), pack.len() as u64, "new entries go after the last one");
        assert_eq!(file.metadata().unwrap().len(), pack.len() as u64, "nothing after the zeros is cut off");
        assert_eq!(keys, [sha1_of(&a), sha1_of(&b)].into_iter().collect());
        drop(file);

        std::fs::write(&path, [&pack[..], &[0u8; 4096]].concat()).unwrap();
        let (file, _) = resume_recording(&path).unwrap();
        assert_eq!(file.metadata().unwrap().len(), pack.len() as u64, "a zero-filled tail is cut");
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recording_that_ends_in_a_session_mark_keeps_it_and_new_entries_go_after_it() {
        let dir = scratch("mark");
        let path = dir.join("recording.pack");
        let (a, b) = (shader(3), shader(4));
        let mut pack = pack::header();
        pack::write_blob(&mut pack, &sha1_of(&a), &a).unwrap();
        pack.extend(pack::session_record("2.1", 0));
        std::fs::write(&path, &pack).unwrap();

        let (_, scan) = open_recording(&path).unwrap();
        assert_eq!(scan.good, pack.len() as u64);
        let (mut file, mut keys) = resume_recording(&path).unwrap();
        assert_eq!(file.stream_position().unwrap(), pack.len() as u64);
        let entry = [Entry::Blob(sha1_of(&b), b.clone())];
        assert_eq!(claim(&mut keys, &entry), [true]);
        assert_eq!(write_entry(&mut file, &entry[0]).unwrap(), Wrote::Shader);
        drop(file);
        let bytes = std::fs::read(&path).unwrap();
        let records = pack::parse(&bytes).unwrap();
        assert!(matches!(records[1], Record::Other { tag: pack::TAG_SESSION, .. }), "the mark is kept");
        assert_eq!(records[2], Record::Blob { key: sha1_of(&b), bytes: &b });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
