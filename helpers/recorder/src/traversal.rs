// ------------ Traversal Fix ------------
// Places the small resources a Direct3D 12 game makes one at a time into pooled heaps made ahead on a worker thread,
// so streaming a new area doesn't wait on the driver. Anything unusual goes to the game's own call unchanged.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::cell::Cell;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use peebify_helpers::common::wide;
use peebify_helpers::shaders::d3d12::raw::{
    AllocationInfo, HeapDesc, HeapProperties, QueueDesc, ResourceDesc, ResourceDesc1,
};
use peebify_helpers::shaders::d3d12::{IID_DEVICE, IID_DEVICE1};
use peebify_helpers::shaders::session::{
    Session, TRAVERSAL_ACTIVE, TRAVERSAL_FAILED, TRAVERSAL_HOOKED, TRAVERSAL_REFUSED, TRAVERSAL_WAITING,
};
use windows_sys::core::GUID;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::Sleep;

use crate::hooks::{device_refused, patch_slot, release, system_module, Install};
use crate::writer;

const MIB: u64 = 1 << 20;
const LARGEST_PLACED: u64 = 16 * MIB;
const LARGEST_ALIGNMENT: u64 = 64 << 10;
const HEAP_SIZES: [u64; 4] = [16 * MIB, 32 * MIB, 64 * MIB, 128 * MIB];
const KEEP_RUN: u64 = 16 * MIB;
const KEEP_FREE: u64 = 32 * MIB;
const POOL_CAP: u64 = 1 << 30;
const GROW_BELOW_PERCENT: u128 = 90;
const GIVE_BACK_ABOVE_PERCENT: u128 = 95;
const LEAST_MEMORY: u64 = 8 << 30;
const HEAP_MISSES: u32 = 3;
const TICK: Duration = Duration::from_millis(250);
const LEAST_TICK: Duration = Duration::from_millis(50);
const POLL_MS: u32 = 250;
const SLOW_POLL_MS: u32 = 2000;
const FAST_POLLING: Duration = Duration::from_secs(60);

const HEAP_TYPE_DEFAULT: u32 = 1;
const HEAP_FLAG_CREATE_NOT_ZEROED: u32 = 0x1000;
const HEAP_FLAG_ALLOW_ONLY_BUFFERS: u32 = 0xc0;
const HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES: u32 = 0x44;
const DIMENSION_BUFFER: u32 = 1;
const DIMENSION_TEXTURE1D: u32 = 2;
const DIMENSION_TEXTURE3D: u32 = 4;
const LAYOUT_UNKNOWN: u32 = 0;
const LAYOUT_ROW_MAJOR: u32 = 1;
const LAST_PLAIN_FORMAT: u32 = 99;
const STATE_ACCELERATION_STRUCTURE: u32 = 0x40_0000;
const PRIORITY_NORMAL: u32 = 0x7800_0000;
const QUEUE_TYPES: [i32; 3] = [0, 2, 3];
const FEATURE_LEVEL_11_0: i32 = 0xb000;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;

const SLOT_QUERY_INTERFACE: usize = 0;
const SLOT_ADD_REF: usize = 1;
const SLOT_RELEASE: usize = 2;
const SLOT_GET_PRIVATE_DATA: usize = 3;
const SLOT_SET_PRIVATE_DATA: usize = 4;
const SLOT_SET_PRIVATE_DATA_INTERFACE: usize = 5;
const SLOT_GET_DEVICE: usize = 7;
const SLOT_NODE_COUNT: usize = 7;
const SLOT_CREATE_COMMAND_QUEUE: usize = 8;
const SLOT_ALLOCATION_INFO: usize = 25;
const SLOT_COMMITTED: usize = 27;
const SLOT_CREATE_HEAP: usize = 28;
const SLOT_PLACED: usize = 29;
const SLOT_MAKE_RESIDENT: usize = 34;
const SLOT_EVICT: usize = 35;
const SLOT_CREATE_FENCE: usize = 36;
const SLOT_REMOVED_REASON: usize = 37;
const SLOT_ADAPTER_LUID: usize = 43;
const SLOT_RESIDENCY_PRIORITY: usize = 46;
const SLOT_ENQUEUE_RESIDENT: usize = 50;
const SLOT_COMMITTED1: usize = 53;
const SLOT_ALLOCATION_INFO2: usize = 68;
const SLOT_COMMITTED2: usize = 69;
const SLOT_PLACED1: usize = 70;
const SLOT_COMMITTED3: usize = 76;
const SLOT_PLACED2: usize = 77;
const SLOT_EXECUTE: usize = 10;
const SLOT_QUEUE_SIGNAL: usize = 14;
const SLOT_FENCE_COMPLETED: usize = 8;
const SLOT_ADAPTER_BY_LUID: usize = 26;
const SLOT_ADAPTER_DESC: usize = 8;
const SLOT_VIDEO_MEMORY: usize = 14;
const DEVICE_SLOTS: usize = 80;
const TABLES: usize = 3;
const ADAPTER_DESC_SIZE: usize = 304;
const DEDICATED_MEMORY_AT: usize = 272;

const IID_UNKNOWN: u128 = 0x00000000_0000_0000_c000_000000000046;
const IID_DEVICE3: u128 = 0x81dadc15_2bad_4392_93c5_101345c4aa98;
const IID_DEVICE4: u128 = 0xe865df17_a9ee_46f9_a463_3098315aa2e5;
const IID_DEVICE8: u128 = 0x9218e6bb_f944_4f7e_a75c_b1b2c7b701f3;
const IID_DEVICE10: u128 = 0x517f8718_aa66_49f9_b02b_a7ab89c06031;
const IID_HEAP: u128 = 0x6b3b2502_6e51_45b3_90ee_9884265e8df3;
const IID_FENCE: u128 = 0x0a753dcf_c4d8_4b91_adf6_be5a60d95a76;
const IID_COMMAND_QUEUE: u128 = 0x0ec870a6_5d7e_4c22_8cfc_5baae07616ed;
const IID_RESOURCE: u128 = 0x696442be_a72e_4059_bc79_5b5c98040fad;
const IID_RESOURCE1: u128 = 0x9d5e227a_4430_4161_88b3_3eca6bb16e19;
const IID_RESOURCE2: u128 = 0xbe36ec3b_ea85_4aeb_a45a_e9d76404a495;
const IID_FACTORY1: u128 = 0x770aae78_f26f_4dba_a829_253c83d1b387;
const IID_FACTORY4: u128 = 0x1bc6ea02_ef36_464f_bf0c_21ca39e5168a;
const IID_ADAPTER3: u128 = 0x645967a4_1392_4310_a798_8053ce3e93fd;
const GUID_NOTIFIER: u128 = 0x3c0f5a1e_9d24_4b7a_8e61_5f2b7d90c4a8;
const GUID_BLOCK: u128 = 0x7d4e2b91_36c8_4f05_a1d7_c25e8b0f6a13;

const DEVICE_LEVELS: [(u128, u32); 6] =
    [(IID_DEVICE, 0), (IID_DEVICE1, 1), (IID_DEVICE3, 3), (IID_DEVICE4, 4), (IID_DEVICE8, 8), (IID_DEVICE10, 10)];

type CreateDevice = unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> i32;
type Query = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type Counted = unsafe extern "system" fn(*mut c_void) -> u32;
type Committed = unsafe extern "system" fn(
    *mut c_void,
    *const HeapProperties,
    u32,
    *const ResourceDesc,
    u32,
    *const c_void,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Committed1 = unsafe extern "system" fn(
    *mut c_void,
    *const HeapProperties,
    u32,
    *const ResourceDesc,
    u32,
    *const c_void,
    *mut c_void,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Committed2 = unsafe extern "system" fn(
    *mut c_void,
    *const HeapProperties,
    u32,
    *const ResourceDesc1,
    u32,
    *const c_void,
    *mut c_void,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Committed3 = unsafe extern "system" fn(
    *mut c_void,
    *const HeapProperties,
    u32,
    *const ResourceDesc1,
    i32,
    *const c_void,
    *mut c_void,
    u32,
    *const u32,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Placed = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const ResourceDesc,
    u32,
    *const c_void,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Placed1 = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const ResourceDesc1,
    u32,
    *const c_void,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type Placed2 = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u64,
    *const ResourceDesc1,
    i32,
    *const c_void,
    u32,
    *const u32,
    *const GUID,
    *mut *mut c_void,
) -> i32;
type AllocationOf =
    unsafe extern "system" fn(*mut c_void, *mut AllocationInfo, u32, u32, *const ResourceDesc) -> *mut AllocationInfo;
type AllocationOf2 = unsafe extern "system" fn(
    *mut c_void,
    *mut AllocationInfo,
    u32,
    u32,
    *const ResourceDesc1,
    *mut c_void,
) -> *mut AllocationInfo;
type CreateHeap = unsafe extern "system" fn(*mut c_void, *const HeapDesc, *const GUID, *mut *mut c_void) -> i32;
type CreateFence = unsafe extern "system" fn(*mut c_void, u64, u32, *const GUID, *mut *mut c_void) -> i32;
type CreateQueue = unsafe extern "system" fn(*mut c_void, *const QueueDesc, *const GUID, *mut *mut c_void) -> i32;
type Residency = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void) -> i32;
type Priority = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *const u32) -> i32;
type Enqueue = unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void, *mut c_void, u64) -> i32;
type Execute = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);
type QueueSignal = unsafe extern "system" fn(*mut c_void, *mut c_void, u64) -> i32;
type FenceCompleted = unsafe extern "system" fn(*mut c_void) -> u64;
type GetPrivate = unsafe extern "system" fn(*mut c_void, *const GUID, *mut u32, *mut c_void) -> i32;
type SetPrivate = unsafe extern "system" fn(*mut c_void, *const GUID, u32, *const c_void) -> i32;
type SetPrivateInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *mut c_void) -> i32;
type RemovedReason = unsafe extern "system" fn(*mut c_void) -> i32;
type AdapterLuid = unsafe extern "system" fn(*mut c_void, *mut u64) -> *mut u64;
type CreateFactory = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> i32;
type AdapterByLuid = unsafe extern "system" fn(*mut c_void, u64, *const GUID, *mut *mut c_void) -> i32;
type AdapterDescOf = unsafe extern "system" fn(*mut c_void, *mut u8) -> i32;
type VideoMemory = unsafe extern "system" fn(*mut c_void, u32, u32, *mut [u64; 4]) -> i32;

static DEVICE_ORIGINALS: [[AtomicUsize; DEVICE_SLOTS]; TABLES] =
    [const { [const { AtomicUsize::new(0) }; DEVICE_SLOTS] }; TABLES];
static QUEUE_ORIGINALS: [AtomicUsize; TABLES] = [const { AtomicUsize::new(0) }; TABLES];
static CORE_SEEN: AtomicBool = AtomicBool::new(false);
static DEVICE_FAILURES: AtomicU32 = AtomicU32::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);
static PLACED_ANY: AtomicBool = AtomicBool::new(false);
static NEXT_QUEUE: AtomicU64 = AtomicU64::new(1);
static NEXT_BLOCK: AtomicU64 = AtomicU64::new(1);
static SESSION: OnceLock<&'static Session> = OnceLock::new();
static QUEUES: Mutex<Vec<Arc<Queue>>> = Mutex::new(Vec::new());
static REGISTERING: Mutex<()> = Mutex::new(());
static STATE: Mutex<State> = Mutex::new(State { pools: Vec::new(), asked: Vec::new(), refused: Vec::new() });
static WAKE: Condvar = Condvar::new();
static DEFERRED: AtomicPtr<Notifier> = AtomicPtr::new(core::ptr::null_mut());

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

// Locks a mutex, carrying on even when another thread panicked holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Locks a mutex, or when told not to wait, returns none while another thread holds it.
fn hold<T>(mutex: &Mutex<T>, wait: bool) -> Option<MutexGuard<'_, T>> {
    if wait {
        return Some(lock(mutex));
    }
    match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

// Builds a GUID from its number.
fn guid(value: u128) -> GUID {
    GUID::from_u128(value)
}

// Returns a GUID's number, so it can be compared.
fn number_of(guid: &GUID) -> u128 {
    (u128::from(guid.data1) << 96)
        | (u128::from(guid.data2) << 80)
        | (u128::from(guid.data3) << 64)
        | u128::from(u64::from_be_bytes(guid.data4))
}

// Reads one method from a COM object's table.
unsafe fn method(object: *mut c_void, slot: usize) -> usize {
    *(*(object as *const *const usize)).add(slot)
}

// Returns the method table of a COM object.
unsafe fn table_of(object: *mut c_void) -> *mut usize {
    *(object as *const *mut usize)
}

// Asks an object for another interface, or null when it does not have it.
unsafe fn query(object: *mut c_void, iid: u128) -> *mut c_void {
    let mut out = core::ptr::null_mut();
    let call: Query = core::mem::transmute(method(object, SLOT_QUERY_INTERFACE));
    match call(object, &guid(iid), &mut out) >= 0 {
        true => out,
        false => core::ptr::null_mut(),
    }
}

// Takes one more reference to a COM object.
unsafe fn add_ref(object: *mut c_void) {
    let call: Counted = core::mem::transmute(method(object, SLOT_ADD_REF));
    call(object);
}

// Reads the original method saved for a device table, or zero when none was saved.
fn device_original(index: usize, slot: usize) -> usize {
    DEVICE_ORIGINALS.get(index).and_then(|table| table.get(slot)).map_or(0, |saved| saved.load(Ordering::Acquire))
}

struct Inside;

impl Inside {
    // Marks this thread as inside the fix's own calls, or none when it already is, so a nested call passes through.
    fn enter() -> Option<Inside> {
        let entered = INSIDE.try_with(|inside| !inside.replace(true)).ok()?;
        entered.then_some(Inside)
    }
}

impl Drop for Inside {
    // Marks this thread as outside the fix's own calls again.
    fn drop(&mut self) {
        let _ = INSIDE.try_with(|inside| inside.set(false));
    }
}

// ------------ Which Resources Go In A Pool ------------
// A plain committed resource in video memory of 16 MB or less: no render target, depth, unordered access, sharing,
// protected session, sampler feedback, acceleration structure or video format. Anything else is the game's own call.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Buffers,
    Textures,
}

impl Kind {
    // Returns the kind's place in per-kind arrays.
    fn index(self) -> usize {
        match self {
            Kind::Buffers => 0,
            Kind::Textures => 1,
        }
    }

    // Returns the heap flags that let a heap hold only this kind, as resource heap tier 1 cards need.
    fn heap_flags(self) -> u32 {
        match self {
            Kind::Buffers => HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            Kind::Textures => HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        }
    }

    // Names the kind for the log.
    fn name(self) -> &'static str {
        match self {
            Kind::Buffers => "buffers",
            Kind::Textures => "textures",
        }
    }
}

// Tells which pool a committed resource can come from and whether it needs zeroed memory, or none for the game's call.
fn placeable(heap: &HeapProperties, heap_flags: u32, desc: &ResourceDesc, acceleration: bool) -> Option<(Kind, bool)> {
    let video_memory = heap.kind == HEAP_TYPE_DEFAULT && heap.cpu_page == 0 && heap.memory_pool == 0;
    let one_node = heap.creation_nodes <= 1 && heap.visible_nodes <= 1;
    if !video_memory || !one_node || heap_flags & !HEAP_FLAG_CREATE_NOT_ZEROED != 0 || desc.flags != 0 || acceleration {
        return None;
    }
    if desc.sample_count != 1 || desc.sample_quality != 0 || !matches!(desc.alignment, 0 | 4096 | 65536) {
        return None;
    }
    let kind = match (desc.dimension, desc.layout) {
        (DIMENSION_BUFFER, LAYOUT_ROW_MAJOR) => Kind::Buffers,
        (DIMENSION_TEXTURE1D..=DIMENSION_TEXTURE3D, LAYOUT_UNKNOWN)
            if (1..=LAST_PLAIN_FORMAT).contains(&desc.format) =>
        {
            Kind::Textures
        }
        _ => return None,
    };
    Some((kind, heap_flags & HEAP_FLAG_CREATE_NOT_ZEROED == 0))
}

// Tells whether the room the driver asked for is small enough and aligned the way a pooled heap can give it.
fn fits(info: &AllocationInfo) -> bool {
    let aligned = info.alignment.is_power_of_two() && info.alignment <= LARGEST_ALIGNMENT;
    info.size > 0 && info.size <= LARGEST_PLACED && aligned
}

// Tells whether the game asked for a resource interface, so the object it gets back has the private data methods.
unsafe fn resource_interface(iid: *const GUID) -> bool {
    iid.as_ref().is_some_and(|iid| [IID_RESOURCE, IID_RESOURCE1, IID_RESOURCE2].contains(&number_of(iid)))
}

// Returns the same resource in the older description, or none when it asks for a sampler feedback region.
fn older(desc: &ResourceDesc1) -> Option<ResourceDesc> {
    (desc.feedback_mip_region == [0; 3]).then_some(ResourceDesc {
        dimension: desc.dimension,
        alignment: desc.alignment,
        width: desc.width,
        height: desc.height,
        depth_or_array_size: desc.depth_or_array_size,
        mip_levels: desc.mip_levels,
        format: desc.format,
        sample_count: desc.sample_count,
        sample_quality: desc.sample_quality,
        layout: desc.layout,
        flags: desc.flags,
    })
}

// ------------ The Heap Sub-Allocator ------------
// Never-used parts of a heap are zeroed, as committed memory is; a used range goes back only to a resource made without
// zeroing, and only once every queue that could have touched it has passed the fence value noted when it was freed.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Span {
    start: u64,
    end: u64,
}

impl Span {
    // Returns how many bytes the span covers.
    fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

// Rounds up to a multiple of a power-of-two alignment, or none on overflow.
fn align_up(value: u64, alignment: u64) -> Option<u64> {
    let mask = alignment.checked_sub(1)?;
    value.checked_add(mask).map(|value| value & !mask)
}

// Takes an aligned run of the size out of a sorted free list, returning where it starts.
fn carve(spans: &mut Vec<Span>, size: u64, alignment: u64) -> Option<u64> {
    let (at, start, end) = spans.iter().enumerate().find_map(|(at, span)| {
        let start = align_up(span.start, alignment)?;
        let end = start.checked_add(size)?;
        (end <= span.end).then_some((at, start, end))
    })?;
    let span = spans.remove(at);
    if end < span.end {
        spans.insert(at, Span { start: end, end: span.end });
    }
    if span.start < start {
        spans.insert(at, Span { start: span.start, end: start });
    }
    Some(start)
}

// Puts a span back into a sorted free list, joining it with the spans it touches.
fn give_back(spans: &mut Vec<Span>, span: Span) {
    let at = spans.partition_point(|known| known.start < span.start);
    let mut joined = span;
    let mut first = at;
    if let Some(before) = at.checked_sub(1).and_then(|before| spans.get(before)) {
        if before.end == joined.start {
            joined.start = before.start;
            first = at - 1;
        }
    }
    let mut last = at;
    if let Some(after) = spans.get(at) {
        if after.start == joined.end {
            joined.end = after.end;
            last = at + 1;
        }
    }
    spans.splice(first..last, [joined]);
}

struct Block {
    id: u64,
    heap: usize,
    kind: Kind,
    size: u64,
    clean: Vec<Span>,
    dirty: Vec<Span>,
    live: u32,
    fenced: u32,
    priority: u32,
}

impl Block {
    // Starts a block over a fresh heap, all of it never used, at the normal residency priority a heap starts with.
    fn new(heap: usize, kind: Kind, size: u64) -> Block {
        let id = NEXT_BLOCK.fetch_add(1, Ordering::Relaxed);
        let clean = vec![Span { start: 0, end: size }];
        Block { id, heap, kind, size, clean, dirty: Vec::new(), live: 0, fenced: 0, priority: PRIORITY_NORMAL }
    }

    // Notes a residency priority asked for a resource in the block, telling whether it is the highest yet.
    fn raise(&mut self, priority: u32) -> bool {
        let higher = priority > self.priority;
        if higher {
            self.priority = priority;
        }
        higher
    }

    // Counts the never-used bytes left.
    fn clean_bytes(&self) -> u64 {
        self.clean.iter().map(|span| span.len()).sum()
    }

    // Returns the longest never-used run left.
    fn largest_clean(&self) -> u64 {
        self.clean.iter().map(|span| span.len()).max().unwrap_or(0)
    }

    // Tells whether nothing lives in the block and no freed range still waits on a fence.
    fn idle(&self) -> bool {
        self.live == 0 && self.fenced == 0
    }

    // Tells whether less than half the block is still never used, so a fresh heap serves zeroed requests better.
    fn worn(&self) -> bool {
        self.clean_bytes().saturating_mul(2) < self.size
    }
}

struct Freed {
    block: u64,
    span: Span,
    waits: Vec<(u64, u64)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Taken {
    block: u64,
    heap: usize,
    span: Span,
    clean: bool,
}

struct Pool {
    device: usize,
    adapter: usize,
    blocks: Vec<Block>,
    freed: Vec<Freed>,
    made: [usize; 2],
    asked: [bool; 2],
    placing: bool,
    misses: u32,
}

impl Pool {
    // Starts an empty pool for a device and its adapter, each held by one reference.
    fn new(device: usize, adapter: usize) -> Pool {
        let (blocks, freed) = (Vec::new(), Vec::new());
        Pool { device, adapter, blocks, freed, made: [0; 2], asked: [false; 2], placing: true, misses: 0 }
    }

    // Finds a block by its id.
    fn block_mut(&mut self, id: u64) -> Option<&mut Block> {
        self.blocks.iter_mut().find(|block| block.id == id)
    }

    // Takes room for a resource from the kind's heaps, preferring used memory when the game said it needn't be zeroed.
    fn take(&mut self, kind: Kind, size: u64, alignment: u64, zeroed: bool) -> Option<Taken> {
        self.asked[kind.index()] = true;
        if !self.placing {
            return None;
        }
        let passes: &[bool] = if zeroed { &[true] } else { &[false, true] };
        for &clean in passes {
            for block in self.blocks.iter_mut().filter(|block| block.kind == kind) {
                let spans = if clean { &mut block.clean } else { &mut block.dirty };
                if let Some(start) = carve(spans, size, alignment) {
                    block.live += 1;
                    let span = Span { start, end: start.saturating_add(size) };
                    return Some(Taken { block: block.id, heap: block.heap, span, clean });
                }
            }
        }
        None
    }

    // Keeps a block's heap from going back while the fix uses it outside the lock, returning the heap.
    fn pin(&mut self, id: u64) -> Option<usize> {
        let block = self.block_mut(id)?;
        block.live += 1;
        Some(block.heap)
    }

    // Lets a pinned block's heap go back again.
    fn unpin(&mut self, id: u64) {
        if let Some(block) = self.block_mut(id) {
            block.live = block.live.saturating_sub(1);
        }
    }

    // Pins any heap of the pool for a call that needs one of the fix's own, returning its block and heap.
    fn lend(&mut self) -> Option<(u64, usize)> {
        let id = self.blocks.first()?.id;
        self.pin(id).map(|heap| (id, heap))
    }

    // Notes a residency priority for a block and pins its heap when the priority is its highest yet.
    fn raise(&mut self, id: u64, priority: u32) -> Option<usize> {
        let raised = self.block_mut(id)?.raise(priority);
        raised.then(|| self.pin(id)).flatten()
    }

    // Puts back room a placement could not use, into the list it came from.
    fn give_up(&mut self, taken: &Taken, clean: bool) {
        if let Some(block) = self.block_mut(taken.block) {
            block.live = block.live.saturating_sub(1);
            give_back(if clean { &mut block.clean } else { &mut block.dirty }, taken.span);
        }
    }

    // Notes a destroyed resource's range, kept from reuse until every queue passes the given fence values.
    fn release(&mut self, block: u64, span: Span, waits: Vec<(u64, u64)>) {
        if let Some(found) = self.block_mut(block) {
            found.live = found.live.saturating_sub(1);
            found.fenced += 1;
            self.freed.push(Freed { block, span, waits });
        }
    }

    // Returns to their heaps the freed ranges whose fence values every queue has passed.
    fn settle(&mut self, passed: impl Fn(u64, u64) -> bool) {
        let (ready, waiting): (Vec<Freed>, Vec<Freed>) = core::mem::take(&mut self.freed)
            .into_iter()
            .partition(|freed| freed.waits.iter().all(|&(queue, value)| passed(queue, value)));
        self.freed = waiting;
        for freed in ready {
            if let Some(block) = self.block_mut(freed.block) {
                block.fenced = block.fenced.saturating_sub(1);
                give_back(&mut block.dirty, freed.span);
            }
        }
    }

    // Returns the size of the next heap the kind needs ahead of the game, or none while it has room or hit the cap.
    fn needs(&self, kind: Kind) -> Option<u64> {
        if !self.placing || !self.asked[kind.index()] || self.misses >= HEAP_MISSES {
            return None;
        }
        let blocks = || self.blocks.iter().filter(|block| block.kind == kind);
        let free: u64 = blocks().map(Block::clean_bytes).sum();
        let run = blocks().map(Block::largest_clean).max().unwrap_or(0);
        if run >= KEEP_RUN && free >= KEEP_FREE {
            return None;
        }
        let size = HEAP_SIZES[self.made[kind.index()].min(HEAP_SIZES.len() - 1)];
        let pooled: u64 = self.blocks.iter().map(|block| block.size).sum();
        (pooled.saturating_add(size) <= POOL_CAP).then_some(size)
    }

    // Adds a fresh heap the worker made.
    fn add(&mut self, heap: usize, kind: Kind, size: u64) {
        self.made[kind.index()] += 1;
        self.blocks.push(Block::new(heap, kind, size));
    }

    // Takes out the idle heaps to release: every one when giving memory back, else those mostly used up.
    fn retire(&mut self, all: bool) -> Vec<usize> {
        let (gone, kept): (Vec<Block>, Vec<Block>) =
            core::mem::take(&mut self.blocks).into_iter().partition(|block| block.idle() && (all || block.worn()));
        self.blocks = kept;
        gone.into_iter().map(|block| block.heap).collect()
    }
}

// Tells whether a new heap of the size keeps the process at or under 90% of its video memory budget.
fn may_grow(usage: u64, budget: u64, size: u64) -> bool {
    u128::from(usage) + u128::from(size) <= u128::from(budget) * GROW_BELOW_PERCENT / 100
}

// Tells whether the process uses more than 95% of its video memory budget, so idle heaps go back.
fn must_give_back(usage: u64, budget: u64) -> bool {
    u128::from(usage) * 100 > u128::from(budget) * GIVE_BACK_ABOVE_PERCENT
}

struct State {
    pools: Vec<Pool>,
    asked: Vec<usize>,
    refused: Vec<usize>,
}

impl State {
    // Tells whether the device already has a pool, waits to be checked or was refused.
    fn knows(&self, device: usize) -> bool {
        self.pools.iter().any(|pool| pool.device == device)
            || self.asked.contains(&device)
            || self.refused.contains(&device)
    }

    // Tells whether the device's pool takes new resources, or none when it has no pool.
    fn placing(&self, device: usize) -> Option<bool> {
        self.pools.iter().find(|pool| pool.device == device).map(|pool| pool.placing)
    }

    // Settles a device's pool and ends placing when told; an ended pool's device is refused so it is not adopted again.
    fn look_after(
        &mut self,
        device: usize,
        passed: impl Fn(u64, u64) -> bool,
        ending: bool,
        budget: Option<(u64, u64)>,
    ) -> Option<Tended> {
        let at = self.pools.iter().position(|pool| pool.device == device)?;
        let pool = &mut self.pools[at];
        pool.settle(passed);
        if ending {
            pool.placing = false;
        }
        let crowded = budget.is_some_and(|(usage, budget)| must_give_back(usage, budget));
        let retired = pool.retire(!pool.placing || crowded);
        let grow = match budget {
            Some((usage, budget)) if !crowded => {
                let wanted = |kind| pool.needs(kind).filter(|size| may_grow(usage, budget, *size));
                [Kind::Buffers, Kind::Textures].into_iter().find_map(|kind| wanted(kind).map(|size| (kind, size)))
            }
            _ => None,
        };
        let finished = !pool.placing && pool.blocks.is_empty();
        if finished {
            self.pools.remove(at);
            self.refused.push(device);
        }
        Some(Tended { retired, grow, finished })
    }
}

struct Tended {
    retired: Vec<usize>,
    grow: Option<(Kind, u64)>,
    finished: bool,
}

// ------------ Queues And Their Fences ------------
// Each queue the game submits to gets a fence of the fix's own, signalled right after every submit. A freed range
// waits for each queue's last value plus the submits still under way; a queue whose signal failed blocks reuse.

struct Queue {
    id: u64,
    queue: usize,
    device: usize,
    fence: usize,
    issued: AtomicU64,
    pending: AtomicU32,
    broken: AtomicBool,
    alive: AtomicBool,
    signaling: Mutex<()>,
}

impl Queue {
    // Signals the queue's own fence with its next value after a submit, marking the queue broken when it can't.
    unsafe fn signal(&self) {
        {
            let _signaling = lock(&self.signaling);
            let next = self.issued.load(Ordering::SeqCst).saturating_add(1);
            let refused = self.fence == 0 || {
                let queue = self.queue as *mut c_void;
                let signal: QueueSignal = core::mem::transmute(method(queue, SLOT_QUEUE_SIGNAL));
                signal(queue, self.fence as *mut c_void, next) < 0
            };
            match refused {
                true => self.broken.store(true, Ordering::SeqCst),
                false => self.issued.store(next, Ordering::SeqCst),
            }
        }
        self.pending.fetch_sub(1, Ordering::SeqCst);
    }

    // Returns the fence value that covers every submit made to the queue before now.
    fn covering(&self) -> u64 {
        let pending = u64::from(self.pending.load(Ordering::SeqCst));
        let issued = self.issued.load(Ordering::SeqCst);
        match self.broken.load(Ordering::SeqCst) {
            true => u64::MAX,
            false => issued.saturating_add(pending),
        }
    }
}

// Notes, for each queue that may belong to the device, the fence value that covers every submit made before now.
fn waits_in(queues: &[Arc<Queue>], device: usize) -> Vec<(u64, u64)> {
    queues
        .iter()
        .filter(|queue| queue.device == device || queue.device == 0)
        .map(|queue| (queue.id, queue.covering()))
        .collect()
}

// Returns the live entry for a queue, if it is tracked.
fn known_queue(queue: *mut c_void) -> Option<Arc<Queue>> {
    lock(&QUEUES).iter().find(|known| known.queue == queue as usize && known.alive.load(Ordering::Acquire)).cloned()
}

// Returns the device a queue belongs to without keeping a reference, or null when Windows won't say.
unsafe fn device_of(queue: *mut c_void) -> *mut c_void {
    let mut device = core::ptr::null_mut();
    let get: Query = core::mem::transmute(method(queue, SLOT_GET_DEVICE));
    if get(queue, &guid(IID_DEVICE), &mut device) < 0 {
        return core::ptr::null_mut();
    }
    release(device);
    device
}

// Makes a fence of the fix's own on the device, or null when Windows refuses.
unsafe fn make_fence(device: *mut c_void) -> *mut c_void {
    let mut fence = core::ptr::null_mut();
    let create: CreateFence = core::mem::transmute(method(device, SLOT_CREATE_FENCE));
    match create(device, 0, 0, &guid(IID_FENCE), &mut fence) >= 0 {
        true => fence,
        false => core::ptr::null_mut(),
    }
}

// Starts tracking a queue on its first submit: its device, a fence of the fix's own and a note when it is destroyed.
unsafe fn register(queue: *mut c_void) -> Arc<Queue> {
    let _registering = lock(&REGISTERING);
    if let Some(known) = known_queue(queue) {
        return known;
    }
    let device = device_of(queue);
    let fence = if device.is_null() { core::ptr::null_mut() } else { make_fence(device) };
    let entry = {
        let mut queues = lock(&QUEUES);
        let entry = Arc::new(Queue {
            id: NEXT_QUEUE.fetch_add(1, Ordering::Relaxed),
            queue: queue as usize,
            device: device as usize,
            fence: fence as usize,
            issued: AtomicU64::new(0),
            pending: AtomicU32::new(0),
            broken: AtomicBool::new(fence.is_null()),
            alive: AtomicBool::new(true),
            signaling: Mutex::new(()),
        });
        queues.push(entry.clone());
        entry
    };
    if !watch_gone(queue, Gone::Queue(entry.id)) {
        writer::log("traversal fix: a queue can't say when it is destroyed, so its fence stays until the game exits");
    }
    if fence.is_null() {
        writer::log("traversal fix: a queue got no fence, so ranges its device frees are never reused");
    }
    entry
}

// Passes a submit on, then signals the queue's own fence so freed ranges know when the submit is done.
unsafe extern "system" fn execute<const T: usize>(queue: *mut c_void, count: u32, lists: *const *mut c_void) {
    let original = QUEUE_ORIGINALS.get(T).map_or(0, |saved| saved.load(Ordering::Acquire));
    if original == 0 {
        return;
    }
    let call: Execute = core::mem::transmute(original);
    let tracked = known_queue(queue).unwrap_or_else(|| register(queue));
    tracked.pending.fetch_add(1, Ordering::SeqCst);
    call(queue, count, lists);
    tracked.signal();
}

// Returns the submit detour that uses the given table's saved original.
fn execute_detour(index: usize) -> usize {
    match index {
        0 => execute::<0> as *const () as usize,
        1 => execute::<1> as *const () as usize,
        _ => execute::<2> as *const () as usize,
    }
}

// ------------ Knowing When An Object Is Gone ------------
// A small object of the fix's own rides on each placed resource and tracked queue as private data. Windows releases it
// when the object is destroyed; the last release never waits on a lock and leaves the news to the worker when busy.

enum Gone {
    Resource { device: usize, block: u64, span: Span },
    Queue(u64),
}

#[repr(C)]
struct Notifier {
    table: &'static [usize; 3],
    refs: AtomicU32,
    gone: Gone,
    next: *mut Notifier,
}

static NOTIFIER_TABLE: OnceLock<[usize; 3]> = OnceLock::new();

// Returns the notifier's IUnknown method table, made once.
fn notifier_table() -> &'static [usize; 3] {
    NOTIFIER_TABLE.get_or_init(|| {
        let query = notifier_query as *const () as usize;
        [query, notifier_add_ref as *const () as usize, notifier_release as *const () as usize]
    })
}

// Calls one of a notifier's counting methods through its own table, as Windows does.
unsafe fn count_on(notifier: *mut Notifier, slot: usize) -> u32 {
    let call: unsafe extern "system" fn(*mut Notifier) -> u32 = core::mem::transmute((*notifier).table[slot]);
    call(notifier)
}

// Answers only for IUnknown, since the object holding the notifier only keeps and releases it.
unsafe extern "system" fn notifier_query(this: *mut Notifier, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    if !iid.as_ref().is_some_and(|iid| number_of(iid) == IID_UNKNOWN) {
        *out = core::ptr::null_mut();
        return E_NOINTERFACE;
    }
    count_on(this, SLOT_ADD_REF);
    *out = this.cast();
    0
}

// Counts one more holder of the notifier.
unsafe extern "system" fn notifier_add_ref(this: *mut Notifier) -> u32 {
    (*this).refs.fetch_add(1, Ordering::AcqRel).saturating_add(1)
}

// Drops one holder, and on the last one reports the object gone and frees the notifier.
unsafe extern "system" fn notifier_release(this: *mut Notifier) -> u32 {
    let before = (*this).refs.fetch_sub(1, Ordering::AcqRel);
    if before != 1 {
        return before.saturating_sub(1);
    }
    let notifier = Box::from_raw(this);
    if !gone(&notifier.gone, false) {
        defer(notifier);
    }
    0
}

// Asks Windows to hold a notifier on the object so its destruction reaches the fix, telling whether it took.
unsafe fn watch_gone(object: *mut c_void, what: Gone) -> bool {
    let (table, refs, next) = (notifier_table(), AtomicU32::new(1), core::ptr::null_mut());
    let notifier = Box::into_raw(Box::new(Notifier { table, refs, gone: what, next }));
    let set: SetPrivateInterface = core::mem::transmute(method(object, SLOT_SET_PRIVATE_DATA_INTERFACE));
    if set(object, &guid(GUID_NOTIFIER), notifier.cast()) < 0 {
        drop(Box::from_raw(notifier));
        return false;
    }
    count_on(notifier, SLOT_RELEASE);
    true
}

// Hands a destroyed object's news to the fix, telling whether it did; without waiting it gives up on a busy lock.
fn gone(what: &Gone, wait: bool) -> bool {
    let Some(queues) = hold(&QUEUES, wait) else {
        return false;
    };
    match *what {
        Gone::Queue(id) => {
            if let Some(queue) = queues.iter().find(|queue| queue.id == id) {
                queue.alive.store(false, Ordering::Release);
            }
            true
        }
        Gone::Resource { device, block, span } => {
            let waits = waits_in(&queues, device);
            drop(queues);
            let Some(mut state) = hold(&STATE, wait) else {
                return false;
            };
            if let Some(pool) = state.pools.iter_mut().find(|pool| pool.device == device) {
                pool.release(block, span, waits);
            }
            true
        }
    }
}

// Leaves a destroyed object's news for the worker on a list that takes no lock, for when the fix's locks were busy.
fn defer(notifier: Box<Notifier>) {
    let node = Box::into_raw(notifier);
    let mut head = DEFERRED.load(Ordering::Acquire);
    loop {
        unsafe { (*node).next = head };
        match DEFERRED.compare_exchange_weak(head, node, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(now) => head = now,
        }
    }
}

// Hands the news left for the worker to the fix, returning how much there was.
fn drain_gone() -> usize {
    let mut node = DEFERRED.swap(core::ptr::null_mut(), Ordering::AcqRel);
    let mut count = 0;
    while !node.is_null() {
        let notifier = unsafe { Box::from_raw(node) };
        node = notifier.next;
        gone(&notifier.gone, true);
        count += 1;
    }
    count
}

// Tells whether an object carries the fix's notifier, which among pageable objects only its placed resources do.
unsafe fn placed_by_fix(object: *mut c_void) -> bool {
    if object.is_null() {
        return false;
    }
    let mut size = 0u32;
    let get: GetPrivate = core::mem::transmute(method(object, SLOT_GET_PRIVATE_DATA));
    get(object, &guid(GUID_NOTIFIER), &mut size, core::ptr::null_mut()) >= 0
}

// Tags a placed resource with its block, so a residency priority the game sets on it can reach the block's heap.
unsafe fn note_block(resource: *mut c_void, block: u64) {
    let bytes = block.to_le_bytes();
    let set: SetPrivate = core::mem::transmute(method(resource, SLOT_SET_PRIVATE_DATA));
    set(resource, &guid(GUID_BLOCK), bytes.len() as u32, bytes.as_ptr().cast());
}

// Reads the block a placed resource was tagged with, or none when it carries no tag.
unsafe fn block_of(object: *mut c_void) -> Option<u64> {
    let mut bytes = [0u8; 8];
    let mut size = bytes.len() as u32;
    let get: GetPrivate = core::mem::transmute(method(object, SLOT_GET_PRIVATE_DATA));
    let read = get(object, &guid(GUID_BLOCK), &mut size, bytes.as_mut_ptr().cast()) >= 0;
    (read && size as usize == bytes.len()).then(|| u64::from_le_bytes(bytes))
}

// ------------ Placing A Resource ------------
// The checks run first, then the driver says how much room the resource needs. The resource is placed with the same
// description, state, clear value and interface, and the game gets it exactly as it would a committed one.

#[derive(Clone, Copy)]
enum Form {
    Plain(*const ResourceDesc, u32),
    Desc1(*const ResourceDesc1, u32),
    Layout(*const ResourceDesc1, i32),
}

impl Form {
    // Reads the description in its older form, telling whether the resource starts as an acceleration structure.
    unsafe fn read(&self) -> Option<(ResourceDesc, bool)> {
        let acceleration = |state: u32| state & STATE_ACCELERATION_STRUCTURE != 0;
        match *self {
            Form::Plain(desc, state) => desc.as_ref().map(|desc| (*desc, acceleration(state))),
            Form::Desc1(desc, state) => desc.as_ref().and_then(older).map(|desc| (desc, acceleration(state))),
            Form::Layout(desc, _) => desc.as_ref().and_then(older).map(|desc| (desc, false)),
        }
    }

    // Asks the driver how much room and alignment the resource needs.
    unsafe fn allocation(&self, device: *mut c_void) -> AllocationInfo {
        let mut info = AllocationInfo::default();
        match *self {
            Form::Plain(desc, _) => {
                let call: AllocationOf = core::mem::transmute(method(device, SLOT_ALLOCATION_INFO));
                call(device, &mut info, 0, 1, desc);
            }
            Form::Desc1(desc, _) | Form::Layout(desc, _) => {
                let call: AllocationOf2 = core::mem::transmute(method(device, SLOT_ALLOCATION_INFO2));
                call(device, &mut info, 0, 1, desc, core::ptr::null_mut());
            }
        }
        info
    }

    // Creates the resource at an offset in one of the fix's heaps, with everything else as the game asked.
    unsafe fn place(
        &self,
        device: *mut c_void,
        heap: *mut c_void,
        offset: u64,
        clear: *const c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> i32 {
        match *self {
            Form::Plain(desc, state) => {
                let call: Placed = core::mem::transmute(method(device, SLOT_PLACED));
                call(device, heap, offset, desc, state, clear, iid, out)
            }
            Form::Desc1(desc, state) => {
                let call: Placed1 = core::mem::transmute(method(device, SLOT_PLACED1));
                call(device, heap, offset, desc, state, clear, iid, out)
            }
            Form::Layout(desc, layout) => {
                let call: Placed2 = core::mem::transmute(method(device, SLOT_PLACED2));
                call(device, heap, offset, desc, layout, clear, 0, core::ptr::null(), iid, out)
            }
        }
    }
}

// Returns the device's base interface, which names it whichever interface the game called through, or zero.
unsafe fn device_key(this: *mut c_void) -> usize {
    let base = query(this, IID_DEVICE);
    release(base);
    base as usize
}

// Hands a device the fix has not seen to the worker by its key alone; it is held only once a queue of it is tracked.
fn ask(device: usize) {
    let new = {
        let mut state = lock(&STATE);
        let new = !state.knows(device);
        if new {
            state.asked.push(device);
        }
        new
    };
    if new {
        WAKE.notify_one();
    }
}

// Puts back room a placement could not use.
fn give_up(device: usize, taken: &Taken, clean: bool) {
    if let Some(pool) = lock(&STATE).pools.iter_mut().find(|pool| pool.device == device) {
        pool.give_up(taken, clean);
    }
}

// Places the resource in a pooled heap and hands it to the game, telling whether it did; else the caller asks Windows.
unsafe fn try_place(
    this: *mut c_void,
    heap: *const HeapProperties,
    heap_flags: u32,
    form: Form,
    clear: *const c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> bool {
    if out.is_null() || STOPPED.load(Ordering::Acquire) || !resource_interface(iid) {
        return false;
    }
    let Some(heap) = heap.as_ref() else {
        return false;
    };
    let Some(_inside) = Inside::enter() else {
        return false;
    };
    let Some((desc, acceleration)) = form.read() else {
        return false;
    };
    let Some((kind, zeroed)) = placeable(heap, heap_flags, &desc, acceleration) else {
        return false;
    };
    let device = device_key(this);
    if device == 0 {
        return false;
    }
    let placing = lock(&STATE).placing(device);
    match placing {
        Some(true) => {}
        Some(false) => return false,
        None => {
            ask(device);
            return false;
        }
    }
    let info = form.allocation(this);
    if !fits(&info) {
        return false;
    }
    let (taken, short) = match lock(&STATE).pools.iter_mut().find(|pool| pool.device == device) {
        Some(pool) => {
            let taken = pool.take(kind, info.size, info.alignment, zeroed);
            (taken, taken.is_none() && pool.needs(kind).is_some())
        }
        None => (None, false),
    };
    let Some(taken) = taken else {
        if short {
            WAKE.notify_one();
        }
        return false;
    };
    let mut resource = core::ptr::null_mut();
    let made = form.place(this, taken.heap as *mut c_void, taken.span.start, clear, iid, &mut resource);
    if made < 0 || resource.is_null() {
        give_up(device, &taken, taken.clean);
        return false;
    }
    if !watch_gone(resource, Gone::Resource { device, block: taken.block, span: taken.span }) {
        release(resource);
        give_up(device, &taken, false);
        return false;
    }
    note_block(resource, taken.block);
    *out = resource;
    PLACED_ANY.store(true, Ordering::Release);
    if let Some(session) = SESSION.get() {
        session.placed.fetch_add(1, Ordering::Relaxed);
    }
    true
}

// Places an eligible committed resource in a pooled heap, else creates it as the game asked.
unsafe extern "system" fn committed<const T: usize>(
    this: *mut c_void,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    if try_place(this, heap, heap_flags, Form::Plain(desc, state), clear, iid, out) {
        return 0;
    }
    let original = device_original(T, SLOT_COMMITTED);
    if original == 0 {
        return E_FAIL;
    }
    let original: Committed = core::mem::transmute(original);
    original(this, heap, heap_flags, desc, state, clear, iid, out)
}

// Places an eligible committed resource made without a protected session, else creates it as the game asked.
unsafe extern "system" fn committed1<const T: usize>(
    this: *mut c_void,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc,
    state: u32,
    clear: *const c_void,
    protected: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    if protected.is_null() && try_place(this, heap, heap_flags, Form::Plain(desc, state), clear, iid, out) {
        return 0;
    }
    let original = device_original(T, SLOT_COMMITTED1);
    if original == 0 {
        return E_FAIL;
    }
    let original: Committed1 = core::mem::transmute(original);
    original(this, heap, heap_flags, desc, state, clear, protected, iid, out)
}

// Places an eligible committed resource from the newer description, else creates it as the game asked.
unsafe extern "system" fn committed2<const T: usize>(
    this: *mut c_void,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    state: u32,
    clear: *const c_void,
    protected: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    if protected.is_null() && try_place(this, heap, heap_flags, Form::Desc1(desc, state), clear, iid, out) {
        return 0;
    }
    let original = device_original(T, SLOT_COMMITTED2);
    if original == 0 {
        return E_FAIL;
    }
    let original: Committed2 = core::mem::transmute(original);
    original(this, heap, heap_flags, desc, state, clear, protected, iid, out)
}

// Places an eligible committed resource given a starting layout and no castable formats, else as the game asked.
unsafe extern "system" fn committed3<const T: usize>(
    this: *mut c_void,
    heap: *const HeapProperties,
    heap_flags: u32,
    desc: *const ResourceDesc1,
    layout: i32,
    clear: *const c_void,
    protected: *mut c_void,
    castable: u32,
    formats: *const u32,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let plain = protected.is_null() && castable == 0;
    if plain && try_place(this, heap, heap_flags, Form::Layout(desc, layout), clear, iid, out) {
        return 0;
    }
    let original = device_original(T, SLOT_COMMITTED3);
    if original == 0 {
        return E_FAIL;
    }
    let original: Committed3 = core::mem::transmute(original);
    original(this, heap, heap_flags, desc, layout, clear, protected, castable, formats, iid, out)
}

// ------------ Residency ------------
// A placed resource can't be made resident or evicted on its own; its heap is, and the fix's heaps always stay
// resident. These calls pass the game's other objects on unchanged, leave the placed ones out and raise their heaps.

// Returns the positions of the objects to pass on, or none when every object goes on unchanged.
unsafe fn kept(count: u32, objects: *const *mut c_void) -> Option<Vec<usize>> {
    if !PLACED_ANY.load(Ordering::Acquire) || objects.is_null() || count == 0 {
        return None;
    }
    let list = core::slice::from_raw_parts(objects, count as usize);
    let kept: Vec<usize> =
        list.iter().enumerate().filter(|(_, object)| !placed_by_fix(**object)).map(|(at, _)| at).collect();
    (kept.len() < list.len()).then_some(kept)
}

// Picks the kept entries out of a list the game passed.
unsafe fn picked<T: Copy>(list: *const T, kept: &[usize]) -> Vec<T> {
    kept.iter().map(|&at| *list.add(at)).collect()
}

// Makes the game's objects resident, leaving out the fix's placed resources.
unsafe extern "system" fn make_resident<const T: usize>(
    this: *mut c_void,
    count: u32,
    objects: *const *mut c_void,
) -> i32 {
    let original = device_original(T, SLOT_MAKE_RESIDENT);
    if original == 0 {
        return E_FAIL;
    }
    let original: Residency = core::mem::transmute(original);
    match kept(count, objects) {
        None => original(this, count, objects),
        Some(kept) if kept.is_empty() => 0,
        Some(kept) => {
            let list = picked(objects, &kept);
            original(this, list.len() as u32, list.as_ptr())
        }
    }
}

// Evicts the game's objects, leaving out the fix's placed resources.
unsafe extern "system" fn evict<const T: usize>(this: *mut c_void, count: u32, objects: *const *mut c_void) -> i32 {
    let original = device_original(T, SLOT_EVICT);
    if original == 0 {
        return E_FAIL;
    }
    let original: Residency = core::mem::transmute(original);
    match kept(count, objects) {
        None => original(this, count, objects),
        Some(kept) if kept.is_empty() => 0,
        Some(kept) => {
            let list = picked(objects, &kept);
            original(this, list.len() as u32, list.as_ptr())
        }
    }
}

// Runs an action on the pool of the device a hooked method was called on, under the fix's lock, or none without one.
unsafe fn with_pool<R>(this: *mut c_void, act: impl FnOnce(&mut Pool) -> Option<R>) -> Option<R> {
    let device = device_key(this);
    lock(&STATE).pools.iter_mut().find(|pool| pool.device == device).and_then(act)
}

// Raises the heaps holding the placed resources in a priority call to the highest level the game gave any of them.
unsafe fn raise_heaps(
    original: Priority,
    this: *mut c_void,
    count: u32,
    objects: *const *mut c_void,
    priorities: *const u32,
    kept: &[usize],
) {
    let placed = (0..count as usize).filter(|at| !kept.contains(at));
    let asked: Vec<(u64, u32)> =
        placed.filter_map(|at| block_of(*objects.add(at)).map(|block| (block, *priorities.add(at)))).collect();
    if asked.is_empty() {
        return;
    }
    let raised: Vec<(u64, usize, u32)> = with_pool(this, |pool| {
        let raise = |&(block, level): &(u64, u32)| pool.raise(block, level).map(|heap| (block, heap, level));
        Some(asked.iter().filter_map(raise).collect())
    })
    .unwrap_or_default();
    for &(_, heap, level) in &raised {
        let heap = heap as *mut c_void;
        original(this, 1, &heap, &level);
    }
    with_pool(this, |pool| {
        raised.iter().for_each(|&(block, _, _)| pool.unpin(block));
        Some(())
    });
}

// Sets residency priorities for the game's objects, leaving out the fix's placed resources and raising their heaps.
unsafe extern "system" fn priority<const T: usize>(
    this: *mut c_void,
    count: u32,
    objects: *const *mut c_void,
    priorities: *const u32,
) -> i32 {
    let original = device_original(T, SLOT_RESIDENCY_PRIORITY);
    if original == 0 {
        return E_FAIL;
    }
    let original: Priority = core::mem::transmute(original);
    match kept(count, objects) {
        Some(kept) if !priorities.is_null() => {
            raise_heaps(original, this, count, objects, priorities, &kept);
            if kept.is_empty() {
                return 0;
            }
            let (list, levels) = (picked(objects, &kept), picked(priorities, &kept));
            original(this, list.len() as u32, list.as_ptr(), levels.as_ptr())
        }
        _ => original(this, count, objects, priorities),
    }
}

// Queues the game's objects to be made resident, passing one of the fix's own heaps when only placed ones were given.
unsafe extern "system" fn enqueue_resident<const T: usize>(
    this: *mut c_void,
    flags: u32,
    count: u32,
    objects: *const *mut c_void,
    fence: *mut c_void,
    value: u64,
) -> i32 {
    let original = device_original(T, SLOT_ENQUEUE_RESIDENT);
    if original == 0 {
        return E_FAIL;
    }
    let original: Enqueue = core::mem::transmute(original);
    match kept(count, objects) {
        None => original(this, flags, count, objects, fence, value),
        Some(kept) if kept.is_empty() => {
            let Some((block, heap)) = with_pool(this, Pool::lend) else {
                return original(this, flags, count, objects, fence, value);
            };
            let heap = heap as *mut c_void;
            // Windows signals the fence only after the paging queued by the game's earlier calls, keeping their order.
            let made = original(this, flags, 1, &heap, fence, value);
            with_pool(this, |pool| {
                pool.unpin(block);
                Some(())
            });
            made
        }
        Some(kept) => {
            let list = picked(objects, &kept);
            original(this, flags, list.len() as u32, list.as_ptr(), fence, value)
        }
    }
}

// Lists the hooked device methods with the interface level each needs and the detour for that table's originals.
fn detours_for<const T: usize>() -> [(usize, u32, usize); 8] {
    [
        (SLOT_COMMITTED, 0, committed::<T> as *const () as usize),
        (SLOT_MAKE_RESIDENT, 0, make_resident::<T> as *const () as usize),
        (SLOT_EVICT, 0, evict::<T> as *const () as usize),
        (SLOT_RESIDENCY_PRIORITY, 1, priority::<T> as *const () as usize),
        (SLOT_ENQUEUE_RESIDENT, 3, enqueue_resident::<T> as *const () as usize),
        (SLOT_COMMITTED1, 4, committed1::<T> as *const () as usize),
        (SLOT_COMMITTED2, 8, committed2::<T> as *const () as usize),
        (SLOT_COMMITTED3, 10, committed3::<T> as *const () as usize),
    ]
}

// Lists the hooked device methods for the table at the given index.
fn device_detours(index: usize) -> [(usize, u32, usize); 8] {
    match index {
        0 => detours_for::<0>(),
        1 => detours_for::<1>(),
        _ => detours_for::<2>(),
    }
}

// ------------ The Pool Worker ------------
// Checks each device the game places on, makes heaps ahead while the budget has room, settles fenced ranges and gives
// idle heaps back. It never holds the fix's locks while it calls Direct3D or DXGI.

struct Seen {
    id: u64,
    device: usize,
    issued: u64,
    alive: bool,
    broken: bool,
    completed: u64,
}

impl Seen {
    // Tells whether a destroyed queue can go: its last submit finished, or its fence failed on a known device.
    fn forgettable(&self) -> bool {
        // A broken queue's pool stopped placing, but one of no known device must keep guarding every pool.
        let finished = !self.broken && self.completed >= self.issued;
        !self.alive && (finished || (self.broken && self.device != 0))
    }
}

struct Reading {
    queues: Vec<Seen>,
    next: u64,
}

impl Reading {
    // Tells whether a queue has passed a fence value; one missing from the reading has if its id came before it.
    fn passed(&self, queue: u64, value: u64) -> bool {
        // Ids are given and queues listed under one lock, so a missing id below the mark was forgotten.
        match self.queues.iter().find(|known| known.id == queue) {
            Some(known) => known.completed >= value,
            None => queue < self.next,
        }
    }
}

// Reads every tracked queue's counters and the next queue id under the lock, then each fence's completed value.
unsafe fn read_queues() -> Reading {
    let (mut seen, next) = {
        let queues = lock(&QUEUES);
        let seen: Vec<(Seen, usize)> = queues
            .iter()
            .map(|queue| {
                let issued = queue.issued.load(Ordering::SeqCst);
                let (alive, broken) = (queue.alive.load(Ordering::Acquire), queue.broken.load(Ordering::SeqCst));
                (Seen { id: queue.id, device: queue.device, issued, alive, broken, completed: 0 }, queue.fence)
            })
            .collect();
        (seen, NEXT_QUEUE.load(Ordering::Relaxed))
    };
    for (queue, fence) in &mut seen {
        if *fence != 0 {
            let completed: FenceCompleted = core::mem::transmute(method(*fence as *mut c_void, SLOT_FENCE_COMPLETED));
            queue.completed = completed(*fence as *mut c_void);
        }
    }
    Reading { queues: seen.into_iter().map(|(queue, _)| queue).collect(), next }
}

// Reads how much local video memory the process uses and may use, or none when DXGI won't say.
unsafe fn budget_of(adapter: usize) -> Option<(u64, u64)> {
    let mut info = [0u64; 4];
    let read: VideoMemory = core::mem::transmute(method(adapter as *mut c_void, SLOT_VIDEO_MEMORY));
    (read(adapter as *mut c_void, 0, 0, &mut info) >= 0 && info[0] > 0).then_some((info[1], info[0]))
}

// Finds the DXGI adapter with the given id through the interface that reads the memory budget.
unsafe fn adapter_of(luid: u64) -> Option<*mut c_void> {
    let dxgi = system_module("dxgi.dll");
    if dxgi.is_null() {
        return None;
    }
    let create = GetProcAddress(dxgi, c"CreateDXGIFactory1".as_ptr() as *const u8)?;
    let create: CreateFactory = core::mem::transmute(create);
    let mut factory = core::ptr::null_mut();
    if create(&guid(IID_FACTORY1), &mut factory) < 0 || factory.is_null() {
        return None;
    }
    let newer = query(factory, IID_FACTORY4);
    release(factory);
    if newer.is_null() {
        return None;
    }
    let by_luid: AdapterByLuid = core::mem::transmute(method(newer, SLOT_ADAPTER_BY_LUID));
    let mut adapter = core::ptr::null_mut();
    let found = by_luid(newer, luid, &guid(IID_ADAPTER3), &mut adapter);
    release(newer);
    (found >= 0 && !adapter.is_null()).then_some(adapter)
}

// Checks the device is one card with more than 8 GB of its own memory and a budget reading, returning its adapter.
unsafe fn qualify(device: *mut c_void) -> Result<(usize, u64), String> {
    let nodes: Counted = core::mem::transmute(method(device, SLOT_NODE_COUNT));
    let count = nodes(device);
    if count != 1 {
        return Err(format!("it spans {count} graphics cards"));
    }
    let mut luid = 0u64;
    let luid_of: AdapterLuid = core::mem::transmute(method(device, SLOT_ADAPTER_LUID));
    luid_of(device, &mut luid);
    let adapter = adapter_of(luid).ok_or("its graphics card could not be found through DXGI")?;
    let mut desc = [0u8; ADAPTER_DESC_SIZE];
    let describe: AdapterDescOf = core::mem::transmute(method(adapter, SLOT_ADAPTER_DESC));
    let mut memory = 0u64;
    if describe(adapter, desc.as_mut_ptr()) >= 0 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&desc[DEDICATED_MEMORY_AT..DEDICATED_MEMORY_AT + 8]);
        memory = u64::from_le_bytes(bytes);
    }
    if memory <= LEAST_MEMORY {
        release(adapter);
        return Err(format!("its graphics card has {} MB of its own memory, 8 GB or less", memory >> 20));
    }
    if budget_of(adapter as usize).is_none() {
        release(adapter);
        return Err("Windows gave no video memory budget for it".to_string());
    }
    Ok((adapter as usize, memory))
}

#[derive(Debug, PartialEq)]
enum Carrier {
    Untracked,
    Fenceless,
    Fence(usize),
}

// Tells whether a device has a tracked queue yet and names one of their fences, which keeps the device alive.
fn carrier(queues: &[Arc<Queue>], device: usize) -> Carrier {
    let mut mine = queues.iter().filter(|queue| queue.device == device).peekable();
    if mine.peek().is_none() {
        return Carrier::Untracked;
    }
    mine.find(|queue| queue.fence != 0).map_or(Carrier::Fenceless, |queue| Carrier::Fence(queue.fence))
}

// Takes a reference to a device through a tracked queue's fence, or none while no queue of it is tracked yet.
unsafe fn hold_device(device: usize) -> Option<Result<(), String>> {
    let carrier = {
        let queues = lock(&QUEUES);
        let carrier = carrier(&queues, device);
        if let Carrier::Fence(fence) = carrier {
            // The fence is released only after its entry leaves the list, and a fence holds a reference to its device.
            add_ref(fence as *mut c_void);
        }
        carrier
    };
    let fence = match carrier {
        Carrier::Untracked => return None,
        Carrier::Fenceless => return Some(Err("its queues got no fence of the fix's own".to_string())),
        Carrier::Fence(fence) => fence as *mut c_void,
    };
    let mut held = core::ptr::null_mut();
    let get: Query = core::mem::transmute(method(fence, SLOT_GET_DEVICE));
    let reached = get(fence, &guid(IID_DEVICE), &mut held) >= 0 && !held.is_null();
    release(fence);
    if !reached {
        return Some(Err("it could not be reached through the fix's own fence".to_string()));
    }
    if held as usize != device {
        release(held);
        return Some(Err("its fence named another device".to_string()));
    }
    Some(Ok(()))
}

// Checks a device the game placed on: once a queue of it is tracked it gets a pool or is refused for good.
unsafe fn adopt(session: &Session, device: usize, stopped: bool) {
    let verdict = match stopped {
        true => Err("the fix was turned off".to_string()),
        false => match hold_device(device) {
            None => return,
            Some(Err(reason)) => Err(reason),
            Some(Ok(())) => qualify(device as *mut c_void).inspect_err(|_| release(device as *mut c_void)),
        },
    };
    let mut state = lock(&STATE);
    state.asked.retain(|asked| *asked != device);
    match verdict {
        Ok((adapter, memory)) => {
            state.pools.push(Pool::new(device, adapter));
            drop(state);
            session.traversal_stage.store(TRAVERSAL_ACTIVE, Ordering::Release);
            writer::log(&format!(
                "traversal fix: placing small resources in pooled heaps on a graphics card with {} MB",
                memory >> 20
            ));
        }
        Err(reason) => {
            state.refused.push(device);
            drop(state);
            let _ = session.traversal_stage.compare_exchange(
                TRAVERSAL_HOOKED,
                TRAVERSAL_REFUSED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            writer::log(&format!("traversal fix: left off for a device, since {reason}"));
        }
    }
}

// Tells whether Direct3D 12 has removed the device.
unsafe fn removed(device: usize) -> bool {
    let reason: RemovedReason = core::mem::transmute(method(device as *mut c_void, SLOT_REMOVED_REASON));
    reason(device as *mut c_void) != 0
}

// Makes a zeroed heap for one kind of resource and adds it to the device's pool.
unsafe fn make_heap(device: usize, kind: Kind, size: u64) {
    let properties = HeapProperties { kind: HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = HeapDesc { size, properties, alignment: LARGEST_ALIGNMENT, flags: kind.heap_flags() };
    let create: CreateHeap = core::mem::transmute(method(device as *mut c_void, SLOT_CREATE_HEAP));
    let mut heap = core::ptr::null_mut();
    let made = create(device as *mut c_void, &desc, &guid(IID_HEAP), &mut heap) >= 0 && !heap.is_null();
    let mut state = lock(&STATE);
    let Some(pool) = state.pools.iter_mut().find(|pool| pool.device == device) else {
        drop(state);
        release(heap);
        return;
    };
    if !made {
        pool.misses += 1;
        drop(state);
        return writer::log(&format!("traversal fix: a {} MB heap for {} could not be made", size >> 20, kind.name()));
    }
    pool.add(heap as usize, kind, size);
    let pooled: u64 = pool.blocks.iter().map(|block| block.size).sum();
    drop(state);
    let (size, pooled) = (size >> 20, pooled >> 20);
    writer::log(&format!("traversal fix: made a {size} MB heap for {}, {pooled} MB pooled", kind.name()));
}

// Settles one pool's fenced ranges, then makes or gives back heaps as its budget allows.
unsafe fn tend(device: usize, adapter: usize, reading: &Reading, stopped: bool) {
    let gone = removed(device);
    let budget = budget_of(adapter);
    let queues: Vec<&Seen> = reading.queues.iter().filter(|queue| queue.device == device).collect();
    let orphaned = !queues.is_empty() && queues.iter().all(|queue| !queue.alive);
    let broken = queues.iter().any(|queue| queue.broken);
    let ending = stopped || gone || orphaned || broken;
    // A removed device runs nothing more, so its freed ranges wait on no fence and its heaps go back at once.
    let passed = |queue, value| gone || reading.passed(queue, value);
    let Some(Tended { retired, grow, finished }) = lock(&STATE).look_after(device, passed, ending, budget) else {
        return;
    };
    if !retired.is_empty() {
        writer::log(&format!("traversal fix: gave back {} idle heap(s)", retired.len()));
    }
    for heap in retired {
        release(heap as *mut c_void);
    }
    if let Some((kind, size)) = grow {
        make_heap(device, kind, size);
    }
    if finished {
        release(adapter as *mut c_void);
        release(device as *mut c_void);
        writer::log("traversal fix: a device's pool is empty and was let go");
    }
}

// Drops the queues the game destroyed that can go, releasing their fences and so their devices.
unsafe fn forget_queues(reading: &Reading) {
    let done: Vec<u64> = reading.queues.iter().filter(|queue| queue.forgettable()).map(|queue| queue.id).collect();
    if done.is_empty() {
        return;
    }
    let gone: Vec<Arc<Queue>> = {
        let mut queues = lock(&QUEUES);
        let (gone, kept): (Vec<Arc<Queue>>, Vec<Arc<Queue>>) =
            core::mem::take(&mut *queues).into_iter().partition(|queue| done.contains(&queue.id));
        *queues = kept;
        gone
    };
    for queue in gone {
        if queue.fence != 0 {
            release(queue.fence as *mut c_void);
        }
    }
}

// Looks after everything once: news left for it, devices to check, fences passed, heaps to make or give back, queues.
unsafe fn tick(session: &Session) {
    drain_gone();
    let stopped = STOPPED.load(Ordering::Acquire);
    let asked = lock(&STATE).asked.clone();
    for device in asked {
        adopt(session, device, stopped);
    }
    let reading = read_queues();
    let pools: Vec<(usize, usize)> = lock(&STATE).pools.iter().map(|pool| (pool.device, pool.adapter)).collect();
    for (device, adapter) in pools {
        tend(device, adapter, &reading, stopped);
    }
    forget_queues(&reading);
}

// ------------ Hooking In ------------
// Throwaway queues of each type and a throwaway device find the tables. Submits are hooked before resource creation,
// so no resource is ever placed before its queues are tracked. If any queue table can't be hooked nothing is placed.

// Hooks submits in every command queue table, telling whether every table found took the hook.
unsafe fn patch_queues(device: *mut c_void) -> bool {
    let create: CreateQueue = core::mem::transmute(method(device, SLOT_CREATE_COMMAND_QUEUE));
    let mut tables: Vec<*mut usize> = Vec::new();
    for kind in QUEUE_TYPES {
        let desc = QueueDesc { kind, priority: 0, flags: 0, node_mask: 0 };
        let mut queue = core::ptr::null_mut();
        if create(device, &desc, &guid(IID_COMMAND_QUEUE), &mut queue) < 0 || queue.is_null() {
            continue;
        }
        let table = table_of(queue);
        release(queue);
        if !tables.contains(&table) {
            tables.push(table);
        }
    }
    if tables.is_empty() || tables.len() > TABLES {
        return false;
    }
    tables
        .iter()
        .enumerate()
        .all(|(index, table)| patch_slot(*table, SLOT_EXECUTE, execute_detour(index), &QUEUE_ORIGINALS[index]))
}

// Hooks resource creation and residency in each device table, returning how many methods went in.
unsafe fn patch_devices(device: *mut c_void) -> usize {
    let mut tables: Vec<(*mut usize, u32)> = Vec::new();
    for (iid, level) in DEVICE_LEVELS {
        let object = query(device, iid);
        if object.is_null() {
            continue;
        }
        let table = table_of(object);
        release(object);
        match tables.iter().position(|(known, _)| *known == table) {
            Some(at) => tables[at].1 = tables[at].1.max(level),
            None if tables.len() < TABLES => tables.push((table, level)),
            None => writer::log("traversal fix: a device interface is in a table it doesn't know, so it's left alone"),
        }
    }
    let mut hooked = 0;
    for (index, (table, level)) in tables.into_iter().enumerate() {
        for (slot, needs, detour) in device_detours(index) {
            if needs <= level && patch_slot(table, slot, detour, &DEVICE_ORIGINALS[index][slot]) {
                hooked += 1;
            }
        }
    }
    hooked
}

// Hooks queue submits and then resource creation once Direct3D 12 is loaded, waiting while it is not.
unsafe fn install() -> Install {
    let module = system_module("d3d12.dll");
    if module.is_null() {
        return Install::NotYet;
    }
    let core = GetModuleHandleW(wide("d3d12core.dll").as_ptr());
    if core.is_null() || !CORE_SEEN.swap(true, Ordering::AcqRel) {
        return Install::NotYet;
    }
    let Some(create) = GetProcAddress(module, c"D3D12CreateDevice".as_ptr() as *const u8) else {
        return Install::Failed("d3d12.dll has no D3D12CreateDevice");
    };
    let create: CreateDevice = core::mem::transmute(create);
    let mut device = core::ptr::null_mut();
    if create(core::ptr::null_mut(), FEATURE_LEVEL_11_0, &guid(IID_DEVICE), &mut device) < 0 || device.is_null() {
        return device_refused(&DEVICE_FAILURES, "the small device the fix makes to find the methods kept failing");
    }
    if !patch_queues(device) {
        release(device);
        return Install::Failed("Windows would not let every command queue table be changed, so nothing is placed");
    }
    let hooked = patch_devices(device);
    release(device);
    match hooked {
        0 => Install::Failed("Windows would not let the Direct3D 12 device table be changed"),
        _ => Install::Done,
    }
}

// Marks the traversal fix as waiting, before a recording can fail, and starts it on its own thread for the session.
pub fn start(session: &'static Session) {
    session.traversal_stage.store(TRAVERSAL_WAITING, Ordering::Release);
    let thread = std::thread::Builder::new().name("peebify-traversal".into()).spawn(move || unsafe { run(session) });
    if thread.is_err() {
        session.traversal_stage.store(TRAVERSAL_FAILED, Ordering::Release);
        writer::log("traversal fix: its thread could not be started");
    }
}

// Hooks Direct3D 12 once the game loads it, then looks after the pools until the game exits.
unsafe fn run(session: &'static Session) {
    let _ = SESSION.set(session);
    let started = Instant::now();
    loop {
        if session.traversal_stop_requested() {
            return writer::log("traversal fix: turned off before Direct3D 12 was hooked");
        }
        match install() {
            Install::Done => break,
            Install::NotYet => Sleep(if started.elapsed() < FAST_POLLING { POLL_MS } else { SLOW_POLL_MS }),
            Install::Failed(message) => {
                session.traversal_stage.store(TRAVERSAL_FAILED, Ordering::Release);
                return writer::log(&format!("traversal fix: {message}"));
            }
        }
    }
    session.traversal_stage.store(TRAVERSAL_HOOKED, Ordering::Release);
    writer::log("traversal fix: hooked Direct3D 12 resource creation and queue submits");
    loop {
        if session.traversal_stop_requested() && !STOPPED.swap(true, Ordering::AcqRel) {
            writer::log("traversal fix: turned off, so nothing more is placed; placed resources stay until freed");
        }
        tick(session);
        let ticked = Instant::now();
        let _ = WAKE.wait_timeout(lock(&STATE), TICK);
        Sleep(LEAST_TICK.saturating_sub(ticked.elapsed()).as_millis() as u32);
    }
}

// ------------ Traversal Fix Tests ------------
// What goes in a pool, the sub-allocator, fenced reuse and forgotten queues, ended pools, lent and raised heaps, the
// budget, the notifier and its deferred news, and every slot, interface id and structure against the Windows headers.
#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::*;

    fn buffer() -> ResourceDesc {
        ResourceDesc {
            dimension: DIMENSION_BUFFER,
            width: 65536,
            height: 1,
            depth_or_array_size: 1,
            mip_levels: 1,
            sample_count: 1,
            layout: LAYOUT_ROW_MAJOR,
            ..Default::default()
        }
    }

    fn texture() -> ResourceDesc {
        ResourceDesc { dimension: 3, width: 256, format: 28, layout: LAYOUT_UNKNOWN, ..buffer() }
    }

    fn video() -> HeapProperties {
        HeapProperties { kind: HEAP_TYPE_DEFAULT, ..Default::default() }
    }

    #[test]
    fn only_plain_small_video_memory_resources_are_placed() {
        assert_eq!(placeable(&video(), 0, &buffer(), false), Some((Kind::Buffers, true)));
        assert_eq!(placeable(&video(), 0, &texture(), false), Some((Kind::Textures, true)));
        assert_eq!(
            placeable(&video(), HEAP_FLAG_CREATE_NOT_ZEROED, &buffer(), false),
            Some((Kind::Buffers, false)),
            "a resource made without zeroing may get used memory"
        );
        let upload = HeapProperties { kind: 2, ..video() };
        assert_eq!(placeable(&upload, 0, &buffer(), false), None, "only video memory");
        let custom = HeapProperties { cpu_page: 1, ..video() };
        assert_eq!(placeable(&custom, 0, &buffer(), false), None);
        let two_cards = HeapProperties { creation_nodes: 2, ..video() };
        assert_eq!(placeable(&two_cards, 0, &buffer(), false), None, "one node only");
        assert_eq!(placeable(&video(), 1, &buffer(), false), None, "shared heaps stay committed");
        assert_eq!(placeable(&video(), 0x800, &buffer(), false), None, "made-not-resident stays committed");
        for flags in [1, 2, 4, 0x20, 0x100] {
            let desc = ResourceDesc { flags, ..texture() };
            assert_eq!(placeable(&video(), 0, &desc, false), None, "flags {flags:#x}");
        }
        assert_eq!(placeable(&video(), 0, &buffer(), true), None, "acceleration structures stay committed");
        let msaa = ResourceDesc { sample_count: 4, ..texture() };
        assert_eq!(placeable(&video(), 0, &msaa, false), None);
        let swizzled = ResourceDesc { layout: 2, ..texture() };
        assert_eq!(placeable(&video(), 0, &swizzled, false), None);
        let nv12 = ResourceDesc { format: 103, ..texture() };
        assert_eq!(placeable(&video(), 0, &nv12, false), None, "video formats stay committed");
        let odd = ResourceDesc { alignment: 4 << 20, ..texture() };
        assert_eq!(placeable(&video(), 0, &odd, false), None);
        let unknown = ResourceDesc { dimension: 0, ..buffer() };
        assert_eq!(placeable(&video(), 0, &unknown, false), None);
    }

    #[test]
    fn only_sixteen_megabytes_or_less_with_a_small_alignment_fits() {
        assert!(fits(&AllocationInfo { size: 65536, alignment: 65536 }));
        assert!(fits(&AllocationInfo { size: LARGEST_PLACED, alignment: 4096 }));
        assert!(!fits(&AllocationInfo { size: LARGEST_PLACED + 1, alignment: 65536 }));
        assert!(!fits(&AllocationInfo { size: u64::MAX, alignment: 65536 }), "the driver's answer to bad input");
        assert!(!fits(&AllocationInfo { size: 65536, alignment: 4 << 20 }));
        assert!(!fits(&AllocationInfo { size: 65536, alignment: 3 }));
        assert!(!fits(&AllocationInfo { size: 0, alignment: 65536 }));
    }

    #[test]
    fn the_newer_description_is_placed_only_without_a_sampler_feedback_region() {
        let desc =
            ResourceDesc1 { dimension: DIMENSION_BUFFER, width: 4096, layout: LAYOUT_ROW_MAJOR, ..Default::default() };
        assert_eq!(older(&desc).map(|older| older.width), Some(4096));
        assert!(older(&ResourceDesc1 { feedback_mip_region: [1, 0, 0], ..desc }).is_none());
        let resource = guid(IID_RESOURCE1);
        assert!(unsafe { resource_interface(&resource) });
        assert!(!unsafe { resource_interface(&guid(IID_UNKNOWN)) }, "an IUnknown has no private data methods");
        assert!(!unsafe { resource_interface(core::ptr::null()) });
    }

    #[test]
    fn runs_are_carved_on_their_alignment_and_join_again_when_given_back() {
        let mut spans = vec![Span { start: 0, end: 1 << 20 }];
        assert_eq!(carve(&mut spans, 4096, 4096), Some(0));
        assert_eq!(carve(&mut spans, 65536, 65536), Some(65536), "aligned past the first run");
        assert_eq!(spans, [Span { start: 4096, end: 65536 }, Span { start: 131072, end: 1 << 20 }]);
        give_back(&mut spans, Span { start: 65536, end: 131072 });
        assert_eq!(spans, [Span { start: 4096, end: 1 << 20 }], "joined on both sides");
        give_back(&mut spans, Span { start: 0, end: 4096 });
        assert_eq!(spans, [Span { start: 0, end: 1 << 20 }]);
        assert_eq!(carve(&mut spans, 2 << 20, 65536), None, "too big");
        assert_eq!(align_up(u64::MAX, 65536), None);
        let mut apart = vec![Span { start: 0, end: 10 }, Span { start: 20, end: 30 }];
        give_back(&mut apart, Span { start: 12, end: 18 });
        assert_eq!(apart.len(), 3, "a span that touches nothing stays on its own");
    }

    #[test]
    fn zeroed_requests_get_only_never_used_memory_and_freed_ranges_wait_for_every_queue() {
        let mut pool = Pool::new(1, 2);
        pool.add(0x1000, Kind::Buffers, 1 << 20);
        let first = pool.take(Kind::Buffers, 65536, 65536, true).unwrap();
        assert!(first.clean);
        assert_eq!(first.span, Span { start: 0, end: 65536 });
        assert_eq!(pool.take(Kind::Textures, 65536, 65536, true), None, "no texture heap yet");
        pool.release(first.block, first.span, vec![(7, 10), (8, 3)]);
        assert!(!pool.blocks[0].idle(), "a freed range waits on its fences");
        pool.settle(|queue, value| queue == 7 && value <= 10);
        assert_eq!(pool.blocks[0].dirty, [], "queue 8 hasn't passed 3 yet");
        pool.settle(|_, _| true);
        assert_eq!(pool.blocks[0].dirty, [first.span]);
        assert!(pool.blocks[0].idle());
        let zeroed = pool.take(Kind::Buffers, 65536, 65536, true).unwrap();
        assert!(zeroed.clean && zeroed.span.start == 65536, "used memory never goes to a zeroed request");
        let reused = pool.take(Kind::Buffers, 65536, 65536, false).unwrap();
        assert!(!reused.clean && reused.span == first.span, "a request made without zeroing takes used memory first");
        pool.give_up(&reused, false);
        assert_eq!(pool.blocks[0].dirty, [first.span], "a failed placement puts its room back");
        assert_eq!(pool.blocks[0].live, 1);
    }

    fn seen(id: u64, completed: u64) -> Seen {
        Seen { id, device: 1, issued: completed, alive: true, broken: false, completed }
    }

    fn queue(id: u64, device: usize, fence: usize) -> Arc<Queue> {
        Arc::new(Queue {
            id,
            queue: 0,
            device,
            fence,
            issued: AtomicU64::new(0),
            pending: AtomicU32::new(0),
            broken: AtomicBool::new(fence == 0),
            alive: AtomicBool::new(true),
            signaling: Mutex::new(()),
        })
    }

    #[test]
    fn a_queue_newer_than_the_reading_has_not_passed_and_a_forgotten_one_has() {
        let reading = Reading { queues: vec![seen(3, 5), seen(5, 2)], next: 6 };
        assert!(reading.passed(3, 5));
        assert!(!reading.passed(3, 6));
        assert!(reading.passed(4, u64::MAX), "queue 4 finished and was forgotten");
        assert!(!reading.passed(6, 0), "queue 6 registered after the reading");
        assert!(!reading.passed(3, u64::MAX), "a broken queue never lets a range go");
    }

    #[test]
    fn a_forgotten_queue_that_had_the_highest_id_still_lets_its_ranges_go() {
        let reading = Reading { queues: vec![seen(3, 5)], next: 8 };
        assert!(reading.passed(7, u64::MAX), "the newest queue was destroyed and forgotten");
        let empty = Reading { queues: Vec::new(), next: 8 };
        assert!(empty.passed(7, u64::MAX), "no queue is left, and every one before the mark is forgotten");
        assert!(!empty.passed(8, 0), "a queue at the mark registered after the reading");
        let mut pool = Pool::new(1, 2);
        pool.add(0x1000, Kind::Buffers, 1 << 20);
        let taken = pool.take(Kind::Buffers, 65536, 65536, true).unwrap();
        pool.release(taken.block, taken.span, vec![(3, 5), (7, 40)]);
        pool.settle(|queue, value| reading.passed(queue, value));
        assert_eq!(pool.blocks[0].dirty, [taken.span]);
        assert!(pool.blocks[0].idle(), "the block can go back again");
    }

    #[test]
    fn a_destroyed_queue_goes_once_finished_or_broken_on_a_known_device() {
        let dead = |broken, device, completed| Seen { id: 1, device, issued: 4, alive: false, broken, completed };
        assert!(dead(false, 1, 4).forgettable());
        assert!(!dead(false, 1, 3).forgettable(), "its last submit is still under way");
        assert!(dead(true, 1, 0).forgettable(), "a broken queue's fence and device go too");
        assert!(!dead(true, 0, 0).forgettable(), "a queue of no known device keeps guarding every pool");
        assert!(!Seen { alive: true, ..dead(false, 1, 4) }.forgettable());
    }

    #[test]
    fn a_device_is_held_only_through_a_tracked_queues_fence() {
        let queues = [queue(1, 10, 0), queue(2, 10, 0x500), queue(3, 20, 0)];
        assert_eq!(carrier(&queues, 10), Carrier::Fence(0x500));
        assert_eq!(carrier(&queues, 20), Carrier::Fenceless, "a device whose queues got no fence is refused");
        assert_eq!(carrier(&queues, 30), Carrier::Untracked, "a device waits until a queue of it is tracked");
    }

    #[test]
    fn a_pool_that_ended_refuses_its_device_so_it_is_not_adopted_again() {
        let mut state = State { pools: vec![Pool::new(7, 8)], asked: Vec::new(), refused: Vec::new() };
        state.pools[0].add(0x1000, Kind::Buffers, 1 << 20);
        let taken = state.pools[0].take(Kind::Buffers, 65536, 65536, true).unwrap();
        let budget = Some((0, 100 << 30));
        let tended = state.look_after(7, |_, _| true, true, budget).unwrap();
        assert!(tended.retired.is_empty() && !tended.finished, "a heap with a live resource stays");
        assert_eq!(state.placing(7), Some(false));
        state.pools[0].release(taken.block, taken.span, vec![(1, 3)]);
        let tended = state.look_after(7, |_, _| false, false, budget).unwrap();
        assert!(!tended.finished, "a freed range still waits on its fence");
        let tended = state.look_after(7, |_, _| true, false, budget).unwrap();
        assert_eq!(tended.retired, [0x1000]);
        assert!(tended.finished && tended.grow.is_none());
        assert_eq!(state.placing(7), None);
        assert!(state.knows(7) && state.refused == [7], "the game's next resource doesn't ask for it again");
        assert!(state.look_after(7, |_, _| true, false, budget).is_none());
    }

    #[test]
    fn a_pool_grows_ahead_only_while_placing_and_under_budget() {
        let mut state = State { pools: vec![Pool::new(7, 8)], asked: Vec::new(), refused: Vec::new() };
        assert_eq!(state.pools[0].take(Kind::Textures, 65536, 65536, true), None);
        let tended = state.look_after(7, |_, _| true, false, Some((0, 100 << 30))).unwrap();
        assert_eq!(tended.grow, Some((Kind::Textures, 16 * MIB)));
        let tight = state.look_after(7, |_, _| true, false, Some((96, 100))).unwrap();
        assert_eq!(tight.grow, None, "no heap above 95% of the budget");
        assert_eq!(state.look_after(7, |_, _| true, false, None).unwrap().grow, None, "no budget reading");
    }

    #[test]
    fn a_heap_lent_to_a_residency_call_stays_until_it_comes_back() {
        let mut pool = Pool::new(1, 2);
        assert_eq!(pool.lend(), None, "a pool without heaps lends nothing");
        pool.add(0x1000, Kind::Buffers, 1 << 20);
        let (block, heap) = pool.lend().unwrap();
        assert_eq!(heap, 0x1000);
        assert!(pool.retire(true).is_empty(), "a lent heap is not given back");
        pool.unpin(block);
        assert_eq!(pool.retire(true), [0x1000]);
    }

    #[test]
    fn a_heap_takes_the_highest_residency_priority_asked_for_a_resource_in_it() {
        let (low, high, maximum) = (0x5000_0000, 0xa001_0000, 0xc800_0000);
        let mut pool = Pool::new(1, 2);
        pool.add(0x1000, Kind::Textures, 1 << 20);
        let block = pool.blocks[0].id;
        assert_eq!(pool.raise(block, low), None, "a lower level never lowers the heap below normal");
        assert_eq!(pool.raise(block, PRIORITY_NORMAL), None);
        assert_eq!(pool.raise(block, high), Some(0x1000));
        assert!(pool.retire(true).is_empty(), "the heap is pinned while its priority is set");
        pool.unpin(block);
        assert_eq!(pool.raise(block, high), None, "already that high");
        assert_eq!(pool.raise(block, maximum), Some(0x1000));
        pool.unpin(block);
        assert_eq!(pool.blocks[0].priority, maximum);
        assert_eq!(pool.raise(block + 1000, maximum), None, "an unknown block");
        assert_eq!(pool.retire(true), [0x1000]);
    }

    #[test]
    fn a_release_while_the_fix_is_busy_never_waits_and_the_worker_hands_the_news_on() {
        let busy = lock(&QUEUES);
        let notifier = Box::into_raw(Box::new(Notifier {
            table: notifier_table(),
            refs: AtomicU32::new(1),
            gone: Gone::Queue(u64::MAX - 1),
            next: core::ptr::null_mut(),
        }));
        assert_eq!(unsafe { notifier_release(notifier) }, 0, "the last release returns at once");
        assert!(!DEFERRED.load(Ordering::Acquire).is_null(), "the news waits for the worker");
        drop(busy);
        assert!(drain_gone() >= 1);
        assert!(gone(&Gone::Queue(u64::MAX - 1), false), "with the locks free the news is handed on at once");
    }

    #[test]
    fn the_fence_value_covers_submits_still_under_way() {
        let queue = Queue {
            id: 1,
            queue: 0,
            device: 1,
            fence: 0,
            issued: AtomicU64::new(4),
            pending: AtomicU32::new(2),
            broken: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            signaling: Mutex::new(()),
        };
        assert_eq!(queue.covering(), 6);
        unsafe { queue.signal() };
        assert!(queue.broken.load(Ordering::SeqCst), "a queue without a fence can't signal");
        assert_eq!(queue.pending.load(Ordering::SeqCst), 1);
        assert_eq!(queue.covering(), u64::MAX);
    }

    #[test]
    fn heaps_grow_ahead_in_steps_up_to_the_cap_and_only_for_kinds_the_game_asked_for() {
        let mut pool = Pool::new(1, 2);
        assert_eq!(pool.needs(Kind::Buffers), None, "nothing asked yet");
        assert_eq!(pool.take(Kind::Buffers, 65536, 65536, true), None);
        assert_eq!(pool.needs(Kind::Buffers), Some(16 * MIB));
        assert_eq!(pool.needs(Kind::Textures), None);
        pool.add(1, Kind::Buffers, 16 * MIB);
        assert_eq!(pool.needs(Kind::Buffers), Some(32 * MIB), "a 16 MB run but under 32 MB free");
        pool.add(2, Kind::Buffers, 32 * MIB);
        assert_eq!(pool.needs(Kind::Buffers), None);
        for heap in 3..12 {
            pool.add(heap, Kind::Buffers, 128 * MIB);
        }
        for block in &mut pool.blocks {
            block.clean.clear();
        }
        assert_eq!(pool.needs(Kind::Buffers), None, "the pool is at its 1 GB cap");
        pool.blocks.truncate(2);
        assert_eq!(pool.needs(Kind::Buffers), Some(128 * MIB), "sizes stop growing at 128 MB");
        pool.misses = HEAP_MISSES;
        assert_eq!(pool.needs(Kind::Buffers), None, "after three failed heaps it stops trying");
        pool.misses = 0;
        pool.placing = false;
        assert_eq!(pool.needs(Kind::Buffers), None);
    }

    #[test]
    fn idle_heaps_go_back_when_used_up_or_when_memory_is_tight() {
        let mut pool = Pool::new(1, 2);
        pool.add(10, Kind::Buffers, 1 << 20);
        pool.add(11, Kind::Buffers, 1 << 20);
        pool.add(12, Kind::Textures, 1 << 20);
        let busy = pool.take(Kind::Buffers, 1 << 19, 65536, true).unwrap();
        pool.blocks[1].clean = vec![Span { start: 0, end: 4096 }];
        assert_eq!(pool.retire(false), [11], "only the idle, mostly used heap");
        assert_eq!(pool.retire(true), [12], "the busy heap stays even when giving back");
        pool.release(busy.block, busy.span, Vec::new());
        pool.settle(|_, _| true);
        assert_eq!(pool.retire(true), [10]);
        assert!(may_grow(70, 100, 20) && !may_grow(71, 100, 20), "at most 90% of the budget");
        assert!(!must_give_back(95, 100) && must_give_back(96, 100), "above 95% of the budget");
        assert!(may_grow(0, u64::MAX, u64::MAX / 2), "no overflow");
    }

    #[test]
    fn the_notifier_answers_only_as_iunknown_and_reports_once_on_its_last_release() {
        let notifier = Box::into_raw(Box::new(Notifier {
            table: notifier_table(),
            refs: AtomicU32::new(1),
            gone: Gone::Queue(u64::MAX),
            next: core::ptr::null_mut(),
        }));
        let mut out = core::ptr::null_mut();
        unsafe {
            assert_eq!(notifier_query(notifier, &guid(IID_RESOURCE), &mut out), E_NOINTERFACE);
            assert!(out.is_null());
            assert_eq!(notifier_query(notifier, &guid(IID_UNKNOWN), &mut out), 0);
            assert_eq!(out, notifier.cast());
            assert_eq!(notifier_query(notifier, &guid(IID_UNKNOWN), core::ptr::null_mut()), E_POINTER);
            assert_eq!(notifier_release(notifier), 1);
            assert_eq!(notifier_release(notifier), 0, "the last release frees it");
        }
    }

    #[test]
    fn a_nested_call_on_the_same_thread_passes_straight_through() {
        let outer = Inside::enter();
        assert!(outer.is_some());
        assert!(Inside::enter().is_none());
        drop(outer);
        assert!(Inside::enter().is_some());
    }

    #[test]
    fn every_slot_interface_and_offset_matches_the_windows_headers() {
        let slot = |offset: usize| offset / core::mem::size_of::<usize>();
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, GetNodeCount)), SLOT_NODE_COUNT);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateCommandQueue)), SLOT_CREATE_COMMAND_QUEUE);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, GetResourceAllocationInfo)), SLOT_ALLOCATION_INFO);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateCommittedResource)), SLOT_COMMITTED);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateHeap)), SLOT_CREATE_HEAP);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreatePlacedResource)), SLOT_PLACED);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, MakeResident)), SLOT_MAKE_RESIDENT);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, Evict)), SLOT_EVICT);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateFence)), SLOT_CREATE_FENCE);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, GetDeviceRemovedReason)), SLOT_REMOVED_REASON);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, GetAdapterLuid)), SLOT_ADAPTER_LUID);
        assert_eq!(slot(offset_of!(ID3D12Device1_Vtbl, SetResidencyPriority)), SLOT_RESIDENCY_PRIORITY);
        assert_eq!(slot(offset_of!(ID3D12Device3_Vtbl, EnqueueMakeResident)), SLOT_ENQUEUE_RESIDENT);
        assert_eq!(slot(offset_of!(ID3D12Device4_Vtbl, CreateCommittedResource1)), SLOT_COMMITTED1);
        assert_eq!(slot(offset_of!(ID3D12Device8_Vtbl, GetResourceAllocationInfo2)), SLOT_ALLOCATION_INFO2);
        assert_eq!(slot(offset_of!(ID3D12Device8_Vtbl, CreateCommittedResource2)), SLOT_COMMITTED2);
        assert_eq!(slot(offset_of!(ID3D12Device8_Vtbl, CreatePlacedResource1)), SLOT_PLACED1);
        assert_eq!(slot(offset_of!(ID3D12Device10_Vtbl, CreateCommittedResource3)), SLOT_COMMITTED3);
        assert_eq!(slot(offset_of!(ID3D12Device10_Vtbl, CreatePlacedResource2)), SLOT_PLACED2);
        assert!(slot(core::mem::size_of::<ID3D12Device10_Vtbl>()) <= DEVICE_SLOTS);
        assert_eq!(slot(offset_of!(ID3D12Object_Vtbl, GetPrivateData)), SLOT_GET_PRIVATE_DATA);
        assert_eq!(slot(offset_of!(ID3D12Object_Vtbl, SetPrivateData)), SLOT_SET_PRIVATE_DATA);
        assert_eq!(D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32, PRIORITY_NORMAL);
        assert_eq!(slot(offset_of!(ID3D12Object_Vtbl, SetPrivateDataInterface)), SLOT_SET_PRIVATE_DATA_INTERFACE);
        assert_eq!(slot(offset_of!(ID3D12DeviceChild_Vtbl, GetDevice)), SLOT_GET_DEVICE);
        assert_eq!(slot(offset_of!(ID3D12CommandQueue_Vtbl, ExecuteCommandLists)), SLOT_EXECUTE);
        assert_eq!(slot(offset_of!(ID3D12CommandQueue_Vtbl, Signal)), SLOT_QUEUE_SIGNAL);
        assert_eq!(slot(offset_of!(ID3D12Fence_Vtbl, GetCompletedValue)), SLOT_FENCE_COMPLETED);
        assert_eq!(slot(offset_of!(IDXGIFactory4_Vtbl, EnumAdapterByLuid)), SLOT_ADAPTER_BY_LUID);
        assert_eq!(slot(offset_of!(IDXGIAdapter_Vtbl, GetDesc)), SLOT_ADAPTER_DESC);
        assert_eq!(slot(offset_of!(IDXGIAdapter3_Vtbl, QueryVideoMemoryInfo)), SLOT_VIDEO_MEMORY);
        for (real, mine) in [
            (ID3D12Device3::IID, IID_DEVICE3),
            (ID3D12Device4::IID, IID_DEVICE4),
            (ID3D12Device8::IID, IID_DEVICE8),
            (ID3D12Device10::IID, IID_DEVICE10),
            (ID3D12Heap::IID, IID_HEAP),
            (ID3D12Fence::IID, IID_FENCE),
            (ID3D12CommandQueue::IID, IID_COMMAND_QUEUE),
            (ID3D12Resource::IID, IID_RESOURCE),
            (ID3D12Resource1::IID, IID_RESOURCE1),
            (ID3D12Resource2::IID, IID_RESOURCE2),
            (IDXGIFactory1::IID, IID_FACTORY1),
            (IDXGIFactory4::IID, IID_FACTORY4),
            (IDXGIAdapter3::IID, IID_ADAPTER3),
            (windows::core::IUnknown::IID, IID_UNKNOWN),
        ] {
            assert_eq!(real.to_u128(), mine);
        }
        assert_eq!(number_of(&guid(IID_DEVICE10)), IID_DEVICE10);
        assert_eq!(core::mem::size_of::<DXGI_ADAPTER_DESC>(), ADAPTER_DESC_SIZE);
        assert_eq!(offset_of!(DXGI_ADAPTER_DESC, DedicatedVideoMemory), DEDICATED_MEMORY_AT);
        assert_eq!(offset_of!(DXGI_QUERY_VIDEO_MEMORY_INFO, Budget), 0);
        assert_eq!(offset_of!(DXGI_QUERY_VIDEO_MEMORY_INFO, CurrentUsage), 8);
        assert_eq!(core::mem::size_of::<DXGI_QUERY_VIDEO_MEMORY_INFO>(), 32);
        assert_eq!(core::mem::size_of::<windows::Win32::Foundation::LUID>(), 8);
        assert_eq!(D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS.0 as u32, HEAP_FLAG_ALLOW_ONLY_BUFFERS);
        assert_eq!(D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES.0 as u32, HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES);
        assert_eq!(D3D12_HEAP_FLAG_CREATE_NOT_ZEROED.0 as u32, HEAP_FLAG_CREATE_NOT_ZEROED);
        assert_eq!(D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32, STATE_ACCELERATION_STRUCTURE);
    }
}
