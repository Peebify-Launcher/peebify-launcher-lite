// ------------ Pipeline Reuse ------------
// On NVIDIA 621 and later a pipeline created again waits on Windows' shader cache, so each one the game creates is kept
// and an identical create of one nobody else holds gets it back with no driver call. Once in doubt it stays off.

use core::cell::Cell;
use core::ffi::c_void;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock};

use peebify_helpers::shaders::d3d12::raw::{ComputeDesc, GraphicsDesc, StreamDesc};
use peebify_helpers::shaders::d3d12::{self, sub, IID_DEVICE, NONE};
use peebify_helpers::shaders::pack::{self, Key, Record};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::hooks::{patch_slot, release};
use crate::writer;

pub const MAX_KEPT: usize = 4096;
const MAX_CACHED_BLOB: usize = 64 << 20;
const SLOT_QUERY_INTERFACE: usize = 0;
const SLOT_ADD_REF: usize = 1;
const SLOT_SET_PRIVATE_DATA: usize = 4;
const SLOT_SET_PRIVATE_INTERFACE: usize = 5;
const SLOT_DEVICE_REMOVED: usize = 37;
const PIPELINE_TABLES: usize = 2;
const IID_PIPELINE_STATE: u128 = 0x765a30f3_f624_4c6f_a828_ace948622445;
const DEBUG_NAMES: [u128; 2] = [0x429b8c22_9188_4b0c_8742_acb0bf85c200, 0x4cca5fd8_921f_42c8_8566_70caf2a9b741];
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

const UNSET: u8 = 0;
const ON: u8 = 1;
const OFF: u8 = 2;
const WATCHING: u8 = 1;
const UNWATCHED: u8 = 2;

type QueryInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type AddRef = unsafe extern "system" fn(*mut c_void) -> u32;
type RemovedReason = unsafe extern "system" fn(*mut c_void) -> i32;
type SetPrivateData = unsafe extern "system" fn(*mut c_void, *const GUID, u32, *const c_void) -> i32;
type SetPrivateInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *const c_void) -> i32;

static ASKED: AtomicBool = AtomicBool::new(false);
static STATE: AtomicU8 = AtomicU8::new(UNSET);
static RUNTIME: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static TABLES: [AtomicUsize; PIPELINE_TABLES] = [const { AtomicUsize::new(0) }; PIPELINE_TABLES];
static WATCHED: [AtomicU8; PIPELINE_TABLES] = [const { AtomicU8::new(0) }; PIPELINE_TABLES];
static PRIVATE: [[AtomicUsize; 2]; PIPELINE_TABLES] = [const { [const { AtomicUsize::new(0) }; 2] }; PIPELINE_TABLES];
static REUSED: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

// ------------ The Kept Pipelines ------------
// One device's pipelines by key, least recently asked for first. Nothing under the lock calls out but the runtime's own
// AddRef; whatever leaves the store is released after the lock is let go.
#[derive(Default)]
struct Store {
    device: usize,
    kept: HashMap<Key, (usize, u64)>,
    order: BTreeMap<u64, Key>,
    objects: HashSet<usize>,
    tick: u64,
}

impl Store {
    // Returns the next use tick for ordering kept pipelines.
    fn next(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    // Moves the store to another device, handing back every pipeline kept for the old one to release.
    fn switch(&mut self, device: usize) -> Vec<usize> {
        if self.device == device {
            return Vec::new();
        }
        self.device = device;
        self.drain()
    }

    // Returns the kept pipeline for the key and marks it as just asked for, or nothing.
    fn touch(&mut self, key: &Key) -> Option<usize> {
        let tick = self.next();
        let (object, used) = self.kept.get_mut(key)?;
        self.order.remove(used);
        *used = tick;
        self.order.insert(tick, *key);
        Some(*object)
    }

    // Keeps a pipeline under its key and returns what to release, the new one itself when already kept.
    fn keep(&mut self, key: Key, object: usize) -> Vec<usize> {
        if self.kept.contains_key(&key) || self.objects.contains(&object) {
            return vec![object];
        }
        let tick = self.next();
        self.kept.insert(key, (object, tick));
        self.order.insert(tick, key);
        self.objects.insert(object);
        let mut dropped = Vec::new();
        while self.kept.len() > MAX_KEPT {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some((object, _)) = self.kept.remove(&oldest) {
                self.objects.remove(&object);
                dropped.push(object);
            }
        }
        dropped
    }

    // Empties the store and returns every kept pipeline for release.
    fn drain(&mut self) -> Vec<usize> {
        self.order.clear();
        self.objects.clear();
        self.kept.drain().map(|(_, (object, _))| object).collect()
    }

    // Tells whether the object is one of the kept pipelines.
    fn holds(&self, object: usize) -> bool {
        self.objects.contains(&object)
    }
}

// Locks the store of kept pipelines, carrying on even when another thread panicked holding it.
fn store() -> MutexGuard<'static, Store> {
    STORE.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Returns the method in the given slot of a COM object's table.
unsafe fn method<F>(object: *mut c_void, slot: usize) -> F {
    core::mem::transmute_copy(&*(*(object as *const *const usize)).add(slot))
}

// Asks a COM object for another interface through its own table.
unsafe fn query(object: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    method::<QueryInterface>(object, SLOT_QUERY_INTERFACE)(object, iid, out)
}

// Releases each of the objects.
unsafe fn release_all(objects: Vec<usize>) {
    for object in objects {
        release(object as *mut c_void);
    }
}

// Returns the GUID as the number form the interface ids are kept in.
fn guid_value(guid: &GUID) -> u128 {
    let tail = u64::from_be_bytes(guid.data4);
    (u128::from(guid.data1) << 96) | (u128::from(guid.data2) << 80) | (u128::from(guid.data3) << 64) | u128::from(tail)
}

// ------------ On And Off ------------
// The launcher asks for it on NVIDIA 621 or later with no mod or graphics layer beside the game; the hooks then turn it on
// only when they reach the runtime's own methods. Off is for the rest of the process and releases every kept pipeline.

// Records that the launcher asked for pipeline reuse in this session.
pub fn ask() {
    ASKED.store(true, Ordering::Release);
}

// Returns the memory range a loaded module occupies, or nothing when it cannot be read.
unsafe fn module_range(module: HMODULE) -> Option<Range<usize>> {
    if module.is_null() {
        return None;
    }
    let mut info: MODULEINFO = core::mem::zeroed();
    let read = K32GetModuleInformation(GetCurrentProcess(), module, &mut info, core::mem::size_of::<MODULEINFO>() as u32);
    let start = info.lpBaseOfDll as usize;
    (read != 0 && start != 0 && info.SizeOfImage > 0).then(|| start..start.saturating_add(info.SizeOfImage as usize))
}

// Turns reuse on when asked and the hooked methods are the runtime's own, else turns it off.
pub unsafe fn start(runtime: HMODULE, tables: &[*mut usize], originals: &[usize]) {
    if !ASKED.load(Ordering::Acquire) {
        return;
    }
    let Some(range) = module_range(runtime) else {
        return off("the Direct3D 12 runtime's place in memory can't be read");
    };
    RUNTIME[0].store(range.start, Ordering::Release);
    RUNTIME[1].store(range.end, Ordering::Release);
    let tables_in = tables.iter().filter(|table| !table.is_null()).all(|table| range.contains(&(*table as usize)));
    if !tables_in || originals.is_empty() || !originals.iter().all(|original| range.contains(original)) {
        return off("something sits between the hooks and the Direct3D 12 runtime");
    }
    if nvapi_off() {
        return;
    }
    if STATE.compare_exchange(UNSET, ON, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        writer::log(&format!("pipelines created again are handed back from up to {MAX_KEPT} kept ones (NVIDIA 621 or later)"));
    }
}

// Turns reuse off for the rest of the process, releases every kept pipeline and logs the totals.
pub fn off(reason: &str) {
    let was = STATE.swap(OFF, Ordering::AcqRel);
    let dropped = store().drain();
    let released = dropped.len();
    unsafe { release_all(dropped) };
    match was {
        ON => writer::log(&format!(
            "pipelines created again are no longer handed back: {reason} ({} creates got a kept pipeline back, {} found it still held, {released} kept ones released)",
            REUSED.load(Ordering::Relaxed),
            HELD.load(Ordering::Relaxed)
        )),
        UNSET if ASKED.load(Ordering::Acquire) => writer::log(&format!("pipelines created again aren't handed back: {reason}")),
        _ => {}
    }
}

// Turns reuse off because the recording stopped.
pub fn stop() {
    off("the recording stopped");
}

// Tells whether reuse is on, turning it off when the recording has stopped.
fn active() -> bool {
    if STATE.load(Ordering::Acquire) != ON {
        return false;
    }
    if writer::stopped() {
        off("the recording stopped");
        return false;
    }
    true
}

// Tells whether this thread is inside a create the hooks passed through, true when unknown.
fn inside() -> bool {
    INSIDE.try_with(Cell::get).unwrap_or(true)
}

// Runs a create with this thread marked as inside one, so nested creates are not looked up.
pub fn through<R>(call: impl FnOnce() -> R) -> R {
    let _ = INSIDE.try_with(|inside| inside.set(true));
    let result = call();
    let _ = INSIDE.try_with(|inside| inside.set(false));
    result
}

// ------------ NVAPI In The Process ------------
// NVAPI can set extension state a description doesn't show (for a thread or the next create) through calls that aren't
// hooked, so reuse is off for good once nvapi64.dll is loaded. The check runs before any lock is taken.

// Tells whether nvapi64.dll is loaded in the game.
fn nvapi_loaded() -> bool {
    !unsafe { GetModuleHandleA(c"nvapi64.dll".as_ptr().cast()) }.is_null()
}

// Turns reuse off for good when NVAPI is loaded and tells whether it did.
fn nvapi_off() -> bool {
    if !nvapi_loaded() {
        return false;
    }
    off("NVAPI is loaded in the game, so a create may carry extension state its description doesn't show");
    true
}

// ------------ What The Record Leaves Out ------------
// The key is the record's plus the device, the root signature object, the stream output's rasterized stream, the
// CachedPSO blob, a stream's every subobject in order and whether each shader's pointer and length were empty.

// Returns the reuse key for a record on a device, with the extra bytes its record leaves out.
pub fn key_of(device: usize, record: &Record, extra: &[u8]) -> Key {
    let mut bytes = pack::encode(record);
    bytes.extend_from_slice(&device.to_le_bytes());
    bytes.extend_from_slice(extra);
    pack::sha1_of(&bytes)
}

// Returns two flags telling whether a shader's pointer and its length were empty.
fn emptiness(data: *const c_void, length: usize) -> u8 {
    u8::from(data.is_null()) | (u8::from(length == 0) << 1)
}

// Returns the key of a CachedPSO blob, the empty key for none, or nothing when it is too big or missing.
unsafe fn cached_key(data: *const c_void, length: usize) -> Option<Key> {
    match (data.is_null(), length) {
        (_, 0) => Some(NONE),
        (false, length) if length <= MAX_CACHED_BLOB => {
            Some(pack::sha1_of(core::slice::from_raw_parts(data as *const u8, length)))
        }
        _ => None,
    }
}

// Returns the extra key bytes of a classic graphics description, or nothing when its blob is unusable.
pub unsafe fn graphics_extra(desc: *const c_void) -> Option<Vec<u8>> {
    let desc = &*(desc as *const GraphicsDesc);
    let mut extra = (desc.root_signature as usize).to_le_bytes().to_vec();
    extra.extend(cached_key(desc.cached.data, desc.cached.length)?);
    extra.extend(desc.stream_output.rasterized.to_le_bytes());
    extra.extend([&desc.vs, &desc.ps, &desc.ds, &desc.hs, &desc.gs].map(|code| emptiness(code.data, code.length)));
    Some(extra)
}

// Returns the extra key bytes of a compute description, or nothing when its blob is unusable.
pub unsafe fn compute_extra(desc: *const c_void) -> Option<Vec<u8>> {
    let desc = &*(desc as *const ComputeDesc);
    let mut extra = (desc.root_signature as usize).to_le_bytes().to_vec();
    extra.extend(cached_key(desc.cached.data, desc.cached.length)?);
    extra.push(emptiness(desc.cs.data, desc.cs.length));
    Some(extra)
}

// Reads a 64-bit word at the offset, or zero when the data is too short.
fn word_at(data: &[u8], at: usize) -> usize {
    data.get(at..at + 8).map_or(0, |b| usize::from_le_bytes(b.try_into().unwrap_or([0; 8])))
}

// Returns the byte spans in a stream subobject that hold pointers and so must not count toward the key.
fn pointer_spans(kind: u32) -> &'static [Range<usize>] {
    match kind {
        sub::STREAM_OUTPUT => &[0..8, 16..24],
        sub::INPUT_LAYOUT => &[0..8],
        sub::VIEW_INSTANCING => &[8..16],
        _ => &[],
    }
}

// Returns the extra key bytes of a pipeline stream, or nothing when it is missing or over the limit.
pub unsafe fn stream_extra(desc: *const c_void, limit: usize) -> Option<Vec<u8>> {
    let desc = &*(desc as *const StreamDesc);
    if desc.stream.is_null() || desc.size == 0 || desc.size > limit {
        return None;
    }
    stream_bytes(core::slice::from_raw_parts(desc.stream as *const u8, desc.size))
}

// Builds the extra key bytes from each stream subobject in order, with its pointers zeroed out.
unsafe fn stream_bytes(stream: &[u8]) -> Option<Vec<u8>> {
    let mut extra = Vec::with_capacity(stream.len() + 64);
    for (kind, data) in d3d12::parse_stream(stream).ok()? {
        extra.extend(kind.to_le_bytes());
        let (pointer, length) = (word_at(data, 0) as *const c_void, word_at(data, 8));
        match kind {
            sub::VS..=sub::GS | sub::CS | sub::AS | sub::MS | sub::SERIALIZED_ROOT_SIGNATURE => {
                extra.push(emptiness(pointer, length))
            }
            sub::CACHED_PSO => extra.extend(cached_key(pointer, length)?),
            _ => {
                let start = extra.len();
                extra.extend_from_slice(data);
                for span in pointer_spans(kind) {
                    if let Some(bytes) = extra.get_mut(start + span.start..start + span.end) {
                        bytes.fill(0);
                    }
                }
            }
        }
    }
    Some(extra)
}

// ------------ Handing One Back ------------
// A create is asked about only while on, outside a create the runtime routes through another, and with NVAPI not loaded.
// A kept pipeline goes back only when the AddRef here makes two (the store's and this one) and the device isn't removed.

// Returns the device a create runs on when reuse may answer it, or nothing.
pub unsafe fn device_for(this: *mut c_void, riid: *const GUID, out: *mut *mut c_void) -> Option<usize> {
    if this.is_null() || riid.is_null() || out.is_null() || inside() || !active() || nvapi_off() {
        return None;
    }
    let mut device = core::ptr::null_mut();
    if query(this, &GUID::from_u128(IID_DEVICE), &mut device) < 0 || device.is_null() {
        return None;
    }
    release(device);
    Some(device as usize)
}

// Hands back the kept pipeline for the key when nobody else holds it and the device is still alive.
pub unsafe fn claim(this: *mut c_void, device: usize, key: &Key, riid: *const GUID, out: *mut *mut c_void) -> Option<i32> {
    let (pinned, free, dropped) = {
        let mut store = store();
        let dropped = store.switch(device);
        match store.touch(key).map(|object| object as *mut c_void) {
            Some(object) => (object, method::<AddRef>(object, SLOT_ADD_REF)(object) == 2, dropped),
            None => (core::ptr::null_mut(), false, dropped),
        }
    };
    release_all(dropped);
    if pinned.is_null() {
        return None;
    }
    if !free {
        HELD.fetch_add(1, Ordering::Relaxed);
        release(pinned);
        return None;
    }
    if method::<RemovedReason>(this, SLOT_DEVICE_REMOVED)(this) != 0 {
        release(pinned);
        let dropped = store().drain();
        release_all(dropped);
        return None;
    }
    let result = query(pinned, riid, out);
    release(pinned);
    if result < 0 {
        return None;
    }
    REUSED.fetch_add(1, Ordering::Relaxed);
    Some(result)
}

// Keeps a newly made pipeline for later reuse when its table is watched, releasing what drops out.
pub unsafe fn keep(device: usize, key: Key, made: *mut c_void) {
    if made.is_null() {
        return;
    }
    let mut object = core::ptr::null_mut();
    if query(made, &GUID::from_u128(IID_PIPELINE_STATE), &mut object) < 0 || object.is_null() {
        return;
    }
    if !watched(*(object as *const usize)) {
        return release(object);
    }
    let dropped = {
        let mut store = store();
        match STATE.load(Ordering::Acquire) == ON {
            true => {
                let mut dropped = store.switch(device);
                dropped.extend(store.keep(key, object as usize));
                dropped
            }
            false => vec![object as usize],
        }
    };
    release_all(dropped);
}

// ------------ Private Data On A Kept Pipeline ------------
// Only pipelines whose method table is the runtime's and has its private data methods swapped are kept. Data other
// than a debug name on a kept one (a layer's destruction callback) would outlive the game's hold, so reuse ends.

// Tells whether a pipeline table has its private data methods watched, watching a new one first.
unsafe fn watched(table: usize) -> bool {
    for index in 0..PIPELINE_TABLES {
        match TABLES[index].compare_exchange(0, table, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return watch(index, table),
            Err(held) if held == table => return WATCHED[index].load(Ordering::Acquire) == WATCHING,
            Err(_) => {}
        }
    }
    false
}

// Swaps the private data methods of a pipeline table, turning reuse off when it is not the runtime's.
unsafe fn watch(index: usize, table: usize) -> bool {
    let runtime = RUNTIME[0].load(Ordering::Acquire)..RUNTIME[1].load(Ordering::Acquire);
    if !runtime.contains(&table) {
        WATCHED[index].store(UNWATCHED, Ordering::Release);
        off("the game's pipelines aren't the Direct3D 12 runtime's own");
        return false;
    }
    let (data, interface) = match index {
        0 => (set_private::<0> as *const () as usize, set_interface::<0> as *const () as usize),
        _ => (set_private::<1> as *const () as usize, set_interface::<1> as *const () as usize),
    };
    let slots = table as *mut usize;
    let swapped = patch_slot(slots, SLOT_SET_PRIVATE_DATA, data, &PRIVATE[index][0])
        && patch_slot(slots, SLOT_SET_PRIVATE_INTERFACE, interface, &PRIVATE[index][1]);
    WATCHED[index].store(if swapped { WATCHING } else { UNWATCHED }, Ordering::Release);
    if !swapped {
        off("Windows would not let the private data methods of the pipelines be watched");
    }
    swapped
}

// Turns reuse off when a kept pipeline is given private data other than a debug name.
fn private_data(object: *mut c_void, guid: *const GUID) {
    if STATE.load(Ordering::Acquire) != ON || guid.is_null() {
        return;
    }
    let value = guid_value(unsafe { &*guid });
    if DEBUG_NAMES.contains(&value) || !store().holds(object as usize) {
        return;
    }
    off("the game or a layer gave a kept pipeline data of its own");
}

// Checks private data set on a pipeline, then passes the call to the original method.
unsafe extern "system" fn set_private<const T: usize>(this: *mut c_void, guid: *const GUID, size: u32, data: *const c_void) -> i32 {
    private_data(this, guid);
    match PRIVATE[T][0].load(Ordering::Acquire) {
        0 => E_FAIL,
        original => core::mem::transmute::<usize, SetPrivateData>(original)(this, guid, size, data),
    }
}

// Checks a private interface set on a pipeline, then passes the call to the original method.
unsafe extern "system" fn set_interface<const T: usize>(this: *mut c_void, guid: *const GUID, data: *const c_void) -> i32 {
    private_data(this, guid);
    match PRIVATE[T][1].load(Ordering::Acquire) {
        0 => E_FAIL,
        original => core::mem::transmute::<usize, SetPrivateInterface>(original)(this, guid, data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicU32;

    fn key(n: u8) -> Key {
        [n; 20]
    }

    #[test]
    fn the_store_keeps_one_device_and_evicts_the_least_recently_asked_for() {
        let mut store = Store::default();
        assert!(store.switch(1).is_empty());
        for n in 0..MAX_KEPT {
            let mut k = [0u8; 20];
            k[..8].copy_from_slice(&(n as u64).to_le_bytes());
            assert!(store.keep(k, 0x1000 + n).is_empty());
        }
        let first = [0u8; 20];
        assert_eq!(store.touch(&first), Some(0x1000), "asked for again, so it is the newest");
        assert_eq!(store.keep(key(0xEE), 0x9000), vec![0x1001], "the oldest untouched one goes");
        assert!(store.holds(0x1000) && !store.holds(0x1001));
        assert_eq!(store.kept.len(), MAX_KEPT);
        assert_eq!(store.keep(key(0xEE), 0x9001), vec![0x9001], "the first one made stays");
        assert_eq!(store.keep(key(0xEF), 0x9000), vec![0x9000], "one object is never kept twice");
        assert_eq!(store.switch(1), Vec::<usize>::new());
        assert_eq!(store.switch(2).len(), MAX_KEPT, "another device releases them all");
        assert!(store.kept.is_empty() && store.order.is_empty() && !store.holds(0x1000));
        assert_eq!(store.touch(&first), None);
    }

    #[test]
    fn debug_names_are_known_by_their_guids() {
        for name in DEBUG_NAMES {
            assert_eq!(guid_value(&GUID::from_u128(name)), name);
        }
        assert_eq!(guid_value(&GUID::from_u128(IID_PIPELINE_STATE)), IID_PIPELINE_STATE);
    }

    fn add(stream: &mut Vec<u8>, kind: u32, data: &[u8], align: usize) {
        stream.extend_from_slice(&kind.to_le_bytes());
        stream.resize(stream.len() + align.max(4) - 4, 0);
        stream.extend_from_slice(data);
        stream.resize(stream.len().div_ceil(8) * 8, 0);
    }

    fn code(pointer: usize, length: usize) -> Vec<u8> {
        [pointer.to_le_bytes(), length.to_le_bytes()].concat()
    }

    fn output(rasterized: u32, pointer: usize) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        data[..8].copy_from_slice(&pointer.to_le_bytes());
        data[28..].copy_from_slice(&rasterized.to_le_bytes());
        data
    }

    #[test]
    fn a_stream_keys_on_what_its_record_drops_but_not_on_where_its_shaders_sit() {
        let (blob, other) = ([7u8; 64], [8u8; 64]);
        let build = |shader: usize, rasterized: u32, cached: &[(usize, usize)]| {
            let mut stream = Vec::new();
            add(&mut stream, sub::VS, &code(shader, 128), 8);
            add(&mut stream, sub::STREAM_OUTPUT, &output(rasterized, shader), 8);
            for (pointer, length) in cached {
                add(&mut stream, sub::CACHED_PSO, &code(*pointer, *length), 8);
            }
            add(&mut stream, sub::TOPOLOGY, &3u32.to_le_bytes(), 4);
            unsafe { stream_bytes(&stream) }
        };
        let base = build(0x1000, 0, &[(blob.as_ptr() as usize, 64)]);
        assert!(base.is_some());
        assert_eq!(build(0x2000, 0, &[(blob.as_ptr() as usize, 64)]), base, "shaders and pointers are keyed by the record");
        assert_ne!(build(0x1000, 1, &[(blob.as_ptr() as usize, 64)]), base, "the rasterized stream");
        assert_ne!(build(0x1000, 0, &[(other.as_ptr() as usize, 64)]), base, "the CachedPSO blob");
        let twice = build(0x1000, 0, &[(other.as_ptr() as usize, 64), (blob.as_ptr() as usize, 64)]);
        assert!(twice.is_some() && twice != base, "a second CachedPSO the runtime refuses is never the first's");
        assert_eq!(build(0x1000, 0, &[(0, 64)]), None, "a blob without bytes is never handed one back");
        assert_ne!(build(0, 0, &[]), build(0x1000, 0, &[]), "an empty shader pointer is not a shader");
        assert_eq!(unsafe { stream_bytes(&[1, 0, 0, 0]) }, None, "a cut stream");
    }

    #[test]
    fn classic_descriptions_key_on_the_root_signature_object_blob_and_rasterized_stream() {
        let blob = [5u8; 32];
        let mut desc: GraphicsDesc = unsafe { core::mem::zeroed() };
        let base = unsafe { graphics_extra((&desc as *const GraphicsDesc).cast()) };
        desc.stream_output.rasterized = 1;
        let rasterized = unsafe { graphics_extra((&desc as *const GraphicsDesc).cast()) };
        desc.stream_output.rasterized = 0;
        desc.root_signature = 0x5000 as *mut c_void;
        let rooted = unsafe { graphics_extra((&desc as *const GraphicsDesc).cast()) };
        desc.cached.data = blob.as_ptr().cast();
        desc.cached.length = blob.len();
        let cached = unsafe { graphics_extra((&desc as *const GraphicsDesc).cast()) };
        assert!(base.is_some());
        let all = [&base, &rasterized, &rooted, &cached];
        for (i, a) in all.iter().enumerate() {
            assert!(all.iter().skip(i + 1).all(|b| b != a), "each differs");
        }
        let mut compute: ComputeDesc = unsafe { core::mem::zeroed() };
        compute.cached.length = 9;
        assert_eq!(unsafe { compute_extra((&compute as *const ComputeDesc).cast()) }, None);
        let record = Record::Compute12(d3d12::ComputePso { root_signature: NONE, shader: key(1), node_mask: 0, flags: 0 });
        assert_ne!(key_of(1, &record, &[]), key_of(2, &record, &[]), "the device");
        assert_ne!(key_of(1, &record, &[]), key_of(1, &record, &[0]));
    }

    #[repr(C)]
    struct Fake {
        table: *const usize,
        count: AtomicU32,
    }

    unsafe extern "system" fn fake_query(this: *mut c_void, _iid: *const GUID, out: *mut *mut c_void) -> i32 {
        fake_add(this);
        *out = this;
        0
    }

    unsafe extern "system" fn fake_add(this: *mut c_void) -> u32 {
        (*(this as *const Fake)).count.fetch_add(1, Ordering::AcqRel) + 1
    }

    unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
        (*(this as *const Fake)).count.fetch_sub(1, Ordering::AcqRel) - 1
    }

    unsafe extern "system" fn fake_private(_this: *mut c_void, _guid: *const GUID, _size: u32, _data: *const c_void) -> i32 {
        0
    }

    unsafe extern "system" fn fake_removed(_this: *mut c_void) -> i32 {
        0
    }

    fn count(fake: &Fake) -> u32 {
        fake.count.load(Ordering::Acquire)
    }

    #[test]
    fn a_kept_pipeline_goes_back_only_when_nobody_holds_it_and_private_data_ends_reuse() {
        let table: &'static mut [usize] = Box::leak(vec![0usize; SLOT_DEVICE_REMOVED + 1].into_boxed_slice());
        table[SLOT_QUERY_INTERFACE] = fake_query as *const () as usize;
        table[SLOT_ADD_REF] = fake_add as *const () as usize;
        table[2] = fake_release as *const () as usize;
        table[SLOT_SET_PRIVATE_DATA] = fake_private as *const () as usize;
        table[SLOT_SET_PRIVATE_INTERFACE] = fake_private as *const () as usize;
        table[SLOT_DEVICE_REMOVED] = fake_removed as *const () as usize;
        let start = table.as_ptr() as usize;
        RUNTIME[0].store(start, Ordering::Release);
        RUNTIME[1].store(start + core::mem::size_of_val(table), Ordering::Release);
        let device = Fake { table: table.as_ptr(), count: AtomicU32::new(1) };
        let pipeline = Fake { table: table.as_ptr(), count: AtomicU32::new(1) };
        let (this, made) = (core::ptr::from_ref(&device) as *mut c_void, core::ptr::from_ref(&pipeline) as *mut c_void);
        ASKED.store(true, Ordering::Release);
        STATE.store(ON, Ordering::Release);
        let riid = GUID::from_u128(IID_PIPELINE_STATE);

        let at = unsafe { device_for(this, &riid, &mut core::ptr::null_mut()) }.expect("asked about while on");
        assert_eq!((at, count(&device)), (this as usize, 1));
        unsafe { keep(at, key(1), made) };
        assert_eq!(count(&pipeline), 2, "the game's and the store's");
        let mut out = core::ptr::null_mut();
        assert_eq!(unsafe { claim(this, at, &key(1), &riid, &mut out) }, None, "the game still holds it");
        assert_eq!(count(&pipeline), 2);
        assert_eq!(unsafe { claim(this, at, &key(2), &riid, &mut out) }, None, "another key");
        unsafe { fake_release(made) };
        assert_eq!(unsafe { claim(this, at, &key(1), &riid, &mut out) }, Some(0));
        assert_eq!((out, count(&pipeline)), (made, 2), "handed back to the game, still kept");

        unsafe { set_private::<0>(made, &GUID::from_u128(DEBUG_NAMES[1]), 0, core::ptr::null()) };
        assert_eq!(STATE.load(Ordering::Acquire), ON, "a debug name changes nothing");
        unsafe { set_interface::<0>(made, &GUID::from_u128(0x1234), core::ptr::null()) };
        assert_eq!(STATE.load(Ordering::Acquire), OFF);
        assert_eq!(count(&pipeline), 1, "every kept one is released");
        assert_eq!(unsafe { device_for(this, &riid, &mut out) }, None, "and it stays off");
        assert!(through(inside) && !inside());
    }
}
