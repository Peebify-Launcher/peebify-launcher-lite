// ------------ Warm Helper Rules ------------
// The warm helper's testable rules, shared with the launcher: command line, exit codes, AGS and the states file.
// Also D3D11 items, isolating suspects, run order, taking turns, what the driver saved, the watchdog and batches.

#[cfg(windows)]
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

use super::d3d12::{InputElement, NONE};
use super::dxbc::{self, primitive, Binding, Container, Element, Stage};
use super::pack::{Key, Record};
#[cfg(windows)]
use super::Mapped;

mod memory;

pub use memory::{
    out_of_memory, outgrown, plentiful, starved_alone, Budget, Growth, Held, Step, BUDGET_SETTLE_MS, BUDGET_STEP_MS,
    GROWTH_WINDOW_MS, LOW_MEMORY_MS, OUTGROWN_MB,
};

pub const MAGIC: [u8; 8] = *b"PEEBWARM";
pub const LAYOUT_VERSION: u32 = 1;
pub const HEADER_LEN: usize = 20;
pub const AGILITY_FAILED_EXIT: u32 = 3;
pub const ADAPTER_MISSING_EXIT: u32 = 4;
pub const COMMIT_UNSEEN_EXIT: u32 = 5;

// ------------ States ------------
// Waiting until a worker takes the item, running while the driver has it, then one final state that never changes.
// Suspect was in flight when the device was lost, and an item in flight when a run ends for memory stays running.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Waiting = 0,
    Running = 1,
    Created = 2,
    Refused = 3,
    Unbuildable = 4,
    Hung = 5,
    Left = 6,
    Suspect = 7,
    Starved = 8,
    Unsupported = 9,
}

impl State {
    pub const COUNT: usize = 10;

    // Reads a state byte, or none for a byte no state uses.
    pub fn from_byte(byte: u8) -> Option<State> {
        Some(match byte {
            0 => State::Waiting,
            1 => State::Running,
            2 => State::Created,
            3 => State::Refused,
            4 => State::Unbuildable,
            5 => State::Hung,
            6 => State::Left,
            7 => State::Suspect,
            8 => State::Starved,
            9 => State::Unsupported,
            _ => return None,
        })
    }

    // Tells whether this state may replace the stored one, so a final state never changes.
    pub fn may_follow(self, from: u8) -> bool {
        match State::from_byte(from) {
            Some(State::Waiting) => matches!(self, State::Running | State::Left),
            Some(State::Running) => !matches!(self, State::Waiting | State::Running),
            _ => false,
        }
    }
}

// ------------ Replay Outcomes ------------
// Refused is turned down by the runtime or driver with its HRESULT, and starved ran out of memory.
// Unbuildable is what Peebify can't build yet, kept apart as unsupported when this GPU can't build it at all.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Reason {
    Shader,
    Pipeline,
    RootSignature,
    Blob,
    Format,
    Stage,
    Link,
    Layout,
    Record,
    Linkage,
    Uav,
    PassThrough,
    Unsupported,
}

impl Reason {
    const ALL: [Reason; 13] = [
        Reason::Shader,
        Reason::Pipeline,
        Reason::RootSignature,
        Reason::Blob,
        Reason::Format,
        Reason::Stage,
        Reason::Link,
        Reason::Layout,
        Reason::Record,
        Reason::Linkage,
        Reason::Uav,
        Reason::PassThrough,
        Reason::Unsupported,
    ];

    // Gives the reason's code as the launcher and states records spell it.
    pub fn code(self) -> &'static str {
        match self {
            Reason::Shader => "shader",
            Reason::Pipeline => "pipeline",
            Reason::RootSignature => "rootSignature",
            Reason::Blob => "blob",
            Reason::Format => "format",
            Reason::Stage => "stage",
            Reason::Link => "link",
            Reason::Layout => "layout",
            Reason::Record => "record",
            Reason::Linkage => "classLinkage",
            Reason::Uav => "uav",
            Reason::PassThrough => "passThrough",
            Reason::Unsupported => "unsupported",
        }
    }

    // Reads a reason from its code, or none for one this build doesn't know.
    pub fn from_code(code: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|reason| reason.code() == code)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Replay {
    Created,
    Refused(Reason, u32),
    Unbuildable(Reason, u32),
    Starved(Reason, u32),
}

impl Replay {
    // Makes a turned-down create starved when its HRESULT means out of memory, else refused.
    pub fn turned_down(reason: Reason, hr: u32) -> Replay {
        match out_of_memory(hr) {
            true => Replay::Starved(reason, hr),
            false => Replay::Refused(reason, hr),
        }
    }

    // Gives the final state this outcome leaves the item in.
    pub fn state(self) -> State {
        match self {
            Replay::Created => State::Created,
            Replay::Refused(..) => State::Refused,
            Replay::Unbuildable(Reason::Unsupported, _) => State::Unsupported,
            Replay::Unbuildable(..) => State::Unbuildable,
            Replay::Starved(..) => State::Starved,
        }
    }

    // Gives the reason and HRESULT of a failed outcome, or none when it was created.
    pub fn failure(self) -> Option<(Reason, u32)> {
        match self {
            Replay::Created => None,
            Replay::Refused(reason, hr) | Replay::Unbuildable(reason, hr) | Replay::Starved(reason, hr) => {
                Some((reason, hr))
            }
        }
    }
}

// ------------ Header ------------
// Magic, layout version, the helper's pid and item count, then one state byte per item. The launcher takes a file only
// when all four match what it started (or the items file of a run it didn't see end) and the size is exact.

// Builds the states file header from the helper's pid and item count.
pub fn header(pid: u32, count: u32) -> [u8; HEADER_LEN] {
    let mut out = [0u8; HEADER_LEN];
    out[..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&LAYOUT_VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&pid.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out
}

// Gives the state bytes only when the header matches the pid and count and the size is exact.
pub fn states_of(bytes: &[u8], pid: u32, count: usize) -> Option<&[u8]> {
    let (head, states) = bytes.split_at_checked(HEADER_LEN)?;
    let field = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("4 bytes"));
    let matches = head[..8] == MAGIC
        && field(8) == LAYOUT_VERSION
        && field(12) == pid
        && field(16) as usize == count
        && states.len() == count;
    matches.then_some(states)
}

// Reads the pid of the helper that wrote a states file.
pub fn writer(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?))
}

// ------------ What A D3D11 Item Needs ------------
// Checked before any device call: each shader is in the pack, of its slot's stage, without class linkage, linking the
// stage before; a pass-through feeds a lone pixel or geometry shader, and a hull and domain pair match with no UAV.
pub enum D3d11<'a> {
    Draw(Container<'a>, Option<Container<'a>>),
    Laid(Container<'a>, Vec<InputElement>),
    Fed(Container<'a>),
    Geometry(Container<'a>, u32),
    Tessellation(Container<'a>, Container<'a>, u32),
    Dispatch(Container<'a>),
}

// Checks a D3D11 item's shaders before any device call and says how to replay it, or why it can't be.
pub fn d3d11_item<'a>(item: &Record, blob: impl Fn(&Key) -> Option<&'a [u8]>) -> Result<D3d11<'a>, Reason> {
    let shader = |key: &Key, stage: Stage| {
        let container = Container::parse(blob(key).ok_or(Reason::Blob)?).ok_or(Reason::Format)?;
        match container.stage() == stage {
            true if container.declarations().class_linkage => Err(Reason::Linkage),
            true => Ok(container),
            false => Err(Reason::Stage),
        }
    };
    match item {
        Record::Vertex { vs } => Ok(D3d11::Draw(shader(vs, Stage::Vertex)?, None)),
        Record::Pixel { vs, ps } if *vs == NONE => Ok(D3d11::Fed(shader(ps, Stage::Pixel)?)),
        Record::Pixel { vs, ps } => {
            let vs = shader(vs, Stage::Vertex)?;
            let ps = shader(ps, Stage::Pixel)?;
            if !dxbc::links(&vs.outputs(), &ps.inputs(), Stage::Pixel) {
                return Err(Reason::Link);
            }
            Ok(D3d11::Draw(vs, Some(ps)))
        }
        Record::Geometry { gs } => {
            let gs = shader(gs, Stage::Geometry)?;
            let input = gs.declarations().primitive;
            match primitive::drawable(input) {
                true => Ok(D3d11::Geometry(gs, input)),
                false => Err(Reason::Stage),
            }
        }
        Record::Tessellation { hs, ds } => {
            let (hs, ds) = (shader(hs, Stage::Hull)?, shader(ds, Stage::Domain)?);
            let (h, d) = (hs.declarations(), ds.declarations());
            if !dxbc::tessellation_pairs(&h, &d) || !dxbc::links(&hs.outputs(), &ds.inputs(), Stage::Domain) {
                return Err(Reason::Link);
            }
            if hs.bindings().iter().chain(&ds.bindings()).any(Binding::is_uav) {
                return Err(Reason::Uav);
            }
            Ok(D3d11::Tessellation(hs, ds, h.input_points))
        }
        Record::Compute { cs } => Ok(D3d11::Dispatch(shader(cs, Stage::Compute)?)),
        Record::Layout11(layout) => Ok(D3d11::Laid(shader(&layout.vs, Stage::Vertex)?, layout.input.clone())),
        _ => Err(Reason::Record),
    }
}

// ------------ A Vertex Shader Drawn Alone ------------
// AMD compiles a vertex shader with the pixel stage behind it, so there one that writes a position and reads no buffer,
// or has a recorded layout, is drawn with a pixel shader writing zero. Other cards draw a vertex shader alone.
pub const AMD_VENDOR_ID: u32 = 0x1002;
pub const ZERO_PIXEL_HLSL: &str = "float4 main() : SV_Target0\n{\n    return 0;\n}\n";

// Tells whether a vertex shader that reads no buffer is drawn with a zero pixel shader behind it.
pub fn zero_pixel_behind(vendor_id: u32, vs: &Container) -> bool {
    !vs.inputs().iter().any(Element::from_vertex_buffer) && zero_pixel_behind_layout(vendor_id, vs)
}

// Tells whether a vertex shader with a recorded layout is drawn with a zero pixel shader, only on AMD.
pub fn zero_pixel_behind_layout(vendor_id: u32, vs: &Container) -> bool {
    vendor_id == AMD_VENDOR_ID && vs.outputs().iter().any(Element::is_position)
}

// ------------ Isolating Suspects ------------
// After a crash the launcher puts the items in flight first and names how many; the helper creates those one at a time
// on one worker, each D3D11 one confirmed on its own, before any other worker starts.
pub const D3D11_BATCH: usize = 16;

// Tells whether the next item is still one of the suspects to create alone.
pub fn isolating(next: usize, isolate: usize) -> bool {
    isolate > 0 && next <= isolate
}

// Gives how many items go in one batch, one for Direct3D 12 and suspects, else the D3D11 batch size.
pub fn batch_len(direct3d12: bool, index: usize, isolate: usize) -> usize {
    if direct3d12 || index < isolate {
        1
    } else {
        D3D11_BATCH
    }
}

// ------------ The Order Of A Run Started Again ------------
// A run started again reads the first pack and an order file: the pack's item indices it takes, in the order it takes
// them, each once. Its states file then holds one state per index of the order.
pub const ORDER_MAGIC: [u8; 8] = *b"PEEBORDR";

// Encodes the order of a run started again as its magic, count and item indices.
pub fn encode_order(order: &[usize]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ORDER_MAGIC.len() + 4 + order.len() * 4);
    out.extend_from_slice(&ORDER_MAGIC);
    out.extend_from_slice(&(order.len() as u32).to_le_bytes());
    out.extend(order.iter().flat_map(|at| (*at as u32).to_le_bytes()));
    out
}

// Reads an order file, or none unless every index is in range and appears once.
pub fn order_of(bytes: &[u8], items: usize) -> Option<Vec<usize>> {
    let rest = bytes.strip_prefix(ORDER_MAGIC.as_slice())?;
    let (count, rest) = rest.split_at_checked(4)?;
    let (indices, tail) = rest.as_chunks::<4>();
    let order: Vec<usize> = indices.iter().map(|at| u32::from_le_bytes(*at) as usize).collect();
    let mut seen = vec![false; items];
    let once = order.iter().all(|at| seen.get_mut(*at).is_some_and(|seen| !std::mem::replace(seen, true)));
    (tail.is_empty() && u32::from_le_bytes(count.try_into().ok()?) as usize == order.len() && once).then_some(order)
}

// ------------ Taking Turns ------------
// Workers take items by seat while fewer live seats than the allowed count sit below theirs, so a seat whose worker
// never got going (no device, no thread) hands its turn to the next one up.

// Tells whether a worker's seat may take items, passing the turns of seats that never got going.
pub fn admitted(seat: usize, allowed: usize, lost: &[usize]) -> bool {
    seat.saturating_sub(lost.iter().filter(|at| **at < seat).count()) < allowed
}

// ------------ What The Driver Has Saved ------------
// AMD's driver writes its D3D12 cache behind the creates, so every mark_every items a run commits and tags it.
// Once confirmed every item below the tag is saved, and missing the last confirmation exits COMMIT_UNSEEN_EXIT.
pub const MARK_FLOOR: usize = 1000;
pub const COMMIT_WAIT_MS: u64 = 480_000;

// Gives how many items go between commits, a hundredth of the run but at least the floor.
pub fn mark_every(total: usize) -> usize {
    (total / 100).max(MARK_FLOOR)
}

// Gives the index of the first item not yet final, counting an unknown byte as unfinished.
pub fn first_unfinished(states: &[u8]) -> usize {
    let unfinished = |byte: &u8| matches!(State::from_byte(*byte), None | Some(State::Waiting | State::Running));
    states.iter().position(unfinished).unwrap_or(states.len())
}

// ------------ Watchdog ------------
// Time suspended doesn't count, since a gap over 5s is a pause.
// A worker without a device after 3 minutes ends the run, and a run ends as hung after replacing 8 hung workers.
pub const PASS_MS: u64 = 100;
pub const PAUSE_GAP_MS: u64 = 5_000;
pub const HUNG_MS: u64 = 60_000;
pub const STOP_GRACE_MS: u64 = 2_000;
pub const DEVICE_MS: u64 = 180_000;
pub const MAX_REPLACEMENTS: usize = 8;

// Moves the watchdog clock on by a gap, unless the gap is long enough to be a pause.
pub fn advance(clock: u64, gap: u64) -> u64 {
    if gap > PAUSE_GAP_MS {
        clock
    } else {
        clock + gap
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Watched {
    Device,
    Items,
    Closing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Fine,
    Hung,
    Left,
    NoDevice,
}

// Judges whether a watched worker is fine, hung, left behind or never got a device.
pub fn verdict(watched: Watched, since: u64, now: u64, stop: Option<u64>, hung_ms: u64) -> Verdict {
    match (watched, stop) {
        (_, Some(stop)) if now.saturating_sub(since.max(stop)) > STOP_GRACE_MS => Verdict::Left,
        (_, Some(_)) => Verdict::Fine,
        (Watched::Device, None) if now.saturating_sub(since) > DEVICE_MS => Verdict::NoDevice,
        (Watched::Closing, None) if now.saturating_sub(since) > DEVICE_MS => Verdict::Left,
        (Watched::Items, None) if now.saturating_sub(since) > hung_ms => Verdict::Hung,
        _ => Verdict::Fine,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfterHang {
    Replace,
    Carry,
    End,
}

// Decides whether a hung worker is replaced, carried to the end, or ends the run after too many.
pub fn after_hang(replaced: usize, work_left: bool) -> AfterHang {
    match () {
        _ if !work_left => AfterHang::Carry,
        _ if replaced >= MAX_REPLACEMENTS => AfterHang::End,
        _ => AfterHang::Replace,
    }
}

// ------------ D3D11 Batches ------------
// A D3D11 item counts as created only once the GPU has confirmed the batch it was drawn in. One the runtime turned down
// is settled at once; a device lost before the confirmation leaves the whole batch suspect, and the run ends there.
#[derive(Default)]
pub struct Batch {
    waiting: Vec<usize>,
}

impl Batch {
    // Adds a created item to the batch awaiting confirmation, handing a failed one back to settle at once.
    pub fn submit(&mut self, index: usize, outcome: Replay) -> Option<(usize, Replay)> {
        match outcome {
            Replay::Created => {
                self.waiting.push(index);
                None
            }
            failed => Some((index, failed)),
        }
    }

    // Gives how many items await the GPU's confirmation.
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    // Tells whether no item awaits confirmation.
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    // Gives the items awaiting confirmation.
    pub fn items(&self) -> &[usize] {
        &self.waiting
    }

    // Empties the batch and gives its items as created, or suspect when the device was lost.
    pub fn confirm(&mut self, lost: bool) -> (Vec<usize>, State) {
        (self.waiting.drain(..).collect(), if lost { State::Suspect } else { State::Created })
    }
}

// ------------ The Command Line ------------
// --pack and --states are required, threads default to all but two and a budget of 0 is none.
// --no-flush holds D3DSCache's file flushes until every create is done, and --eased 0 lets every worker start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    Normal,
    BelowNormal,
    Idle,
}

#[derive(PartialEq, Eq, Debug)]
pub struct Options {
    pub pack: PathBuf,
    pub states: PathBuf,
    pub order: Option<PathBuf>,
    pub threads: usize,
    pub eased: usize,
    pub memory_mb: u64,
    pub isolate: usize,
    pub stop_event: Option<String>,
    pub priority: Priority,
    pub adapter: Option<u64>,
    pub adapter_ids: Option<(u32, u32, u32)>,
    pub parent: Option<u32>,
    pub sdk_version: u32,
    pub ags: Option<Ags>,
    pub no_flush: bool,
    pub hung_ms: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ags {
    pub dll: PathBuf,
    pub app: String,
    pub engine: String,
}

// Reads vendor, device and subsystem ids written as hex parts split by colons.
fn hex_ids(text: &str) -> Option<(u32, u32, u32)> {
    let ids: Vec<u32> = text.split(':').map(|id| u32::from_str_radix(id, 16).ok()).collect::<Option<_>>()?;
    match ids[..] {
        [vendor, device, subsystem] => Some((vendor, device, subsystem)),
        _ => None,
    }
}

// Reads the warm helper's command line into options, failing on an unknown or missing argument.
pub fn options(mut args: impl Iterator<Item = String>, logical: usize) -> Result<Options, String> {
    let (mut pack, mut states, mut stop_event, mut adapter, mut parent) = (None, None, None, None, None);
    let (mut adapter_ids, mut order) = (None, None);
    let mut threads = logical.saturating_sub(2).max(1);
    let (mut memory_mb, mut isolate, mut sdk_version, mut priority) = (0, 0, 0, Priority::BelowNormal);
    let mut eased = 0;
    let (mut ags_dll, mut ags_app, mut ags_engine) = (None, None, String::new());
    let (mut no_flush, mut hung_ms) = (false, HUNG_MS);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--pack" => pack = Some(PathBuf::from(value()?)),
            "--states" => states = Some(PathBuf::from(value()?)),
            "--order" => order = Some(PathBuf::from(value()?)),
            "--threads" => threads = value()?.parse().map_err(|_| "bad --threads")?,
            "--eased" => eased = value()?.parse().map_err(|_| "bad --eased")?,
            "--memory-mb" => memory_mb = value()?.parse().map_err(|_| "bad --memory-mb")?,
            "--isolate" => isolate = value()?.parse().map_err(|_| "bad --isolate")?,
            "--stop-event" => stop_event = Some(value()?),
            "--priority" => {
                priority = match value()?.as_str() {
                    "normal" => Priority::Normal,
                    "idle" => Priority::Idle,
                    _ => Priority::BelowNormal,
                }
            }
            "--adapter" => adapter = Some(u64::from_str_radix(&value()?, 16).map_err(|_| "bad --adapter")?),
            "--adapter-id" => adapter_ids = Some(hex_ids(&value()?).ok_or("bad --adapter-id")?),
            "--parent" => parent = Some(value()?.parse().map_err(|_| "bad --parent")?),
            "--sdk-version" => sdk_version = value()?.parse().map_err(|_| "bad --sdk-version")?,
            "--ags-dll" => ags_dll = Some(PathBuf::from(value()?)),
            "--ags-app" => ags_app = Some(value()?).filter(|app| !app.is_empty()),
            "--ags-engine" => ags_engine = value()?,
            "--no-flush" => no_flush = true,
            "--hung-ms" => hung_ms = value()?.parse().map_err(|_| "bad --hung-ms")?,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Options {
        pack: pack.ok_or("--pack is required")?,
        states: states.ok_or("--states is required")?,
        order,
        threads: threads.clamp(1, logical.max(1)),
        eased,
        memory_mb,
        isolate,
        stop_event,
        priority,
        adapter,
        adapter_ids,
        parent,
        sdk_version,
        ags: match (ags_dll, ags_app) {
            (Some(dll), Some(app)) => Some(Ags { dll, app, engine: ags_engine }),
            (None, None) => None,
            _ => return Err("--ags-dll and --ags-app go together".into()),
        },
        no_flush,
        hung_ms: hung_ms.max(HUNG_MS),
    })
}

// ------------ AMD's AGS Library ------------
// A device made through amd_ags_x64.dll registers the app name AMD keys its cache on. Only the shipped AGS 6.3.1 build,
// by SHA-256, as AGS 6.0 to 6.3 on an AMD card, and only a device whose extensions include app registration counts.
pub const AGS_UNSPECIFIED_VERSION: u32 = 0xFFFF_AD00;
pub const AGS_APP_REGISTRATION: u32 = 1 << 3;
const AGS_MAJOR: i32 = 6;
const AGS_LAST_MINOR: i32 = 3;
const AGS_SHA256: &str = "482b241ea855fdd59aaa7687c385ce4165b5340857e6a0e6d15ba27ecb65ee70";

// Tells whether an AGS DLL's SHA-256 digest is the one shipped build's.
pub fn ags_trusted(digest: &[u8]) -> bool {
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex == AGS_SHA256
}

// Unpacks the AGS version number into its major and minor parts.
pub fn ags_version(packed: i32) -> (i32, i32) {
    (packed >> 22, (packed >> 12) & 0x3ff)
}

// Tells whether a packed AGS version is 6.0 to 6.3.
pub fn ags_known(packed: i32) -> bool {
    let (major, minor) = ags_version(packed);
    major == AGS_MAJOR && minor <= AGS_LAST_MINOR
}

// Tells whether a device's AGS extensions include app registration.
pub fn ags_registered(extensions: u32) -> bool {
    extensions & AGS_APP_REGISTRATION != 0
}

// ------------ The States File ------------
// Made by the helper at its full size and mapped, so every store lands in the file at once and stays there if the
// helper dies. The launcher reads it through a mapping of its own, which sees those stores where a plain read may not.
#[cfg(windows)]
pub struct StatesFile {
    mapped: Mapped,
    count: usize,
}

#[cfg(windows)]
impl StatesFile {
    // Creates the states file at its full size, mapped, with its header written.
    pub fn create(path: &Path, pid: u32, count: usize) -> Result<StatesFile, String> {
        let size = HEADER_LEN + count;
        let mapped = Mapped::open(path, true, size)
            .map_err(|code| format!("could not create {} (error {code})", path.display()))?;
        let head = header(pid, count as u32);
        unsafe { core::ptr::copy_nonoverlapping(head.as_ptr(), mapped.view(), HEADER_LEN) };
        Ok(StatesFile { mapped, count })
    }

    // Gives the state byte of an item in the mapped file, or none past the count.
    fn cell(&self, index: usize) -> Option<&AtomicU8> {
        (index < self.count).then(|| unsafe { AtomicU8::from_ptr(self.mapped.view().add(HEADER_LEN + index)) })
    }

    // Sets an item's state only where it may follow the current one, telling whether it did.
    pub fn set(&self, index: usize, to: State) -> bool {
        self.cell(index).is_some_and(|cell| {
            cell.try_update(Ordering::AcqRel, Ordering::Acquire, |from| to.may_follow(from).then_some(to as u8))
                .is_ok()
        })
    }

    // Reads an item's current state byte, or none past the count.
    pub fn get(&self, index: usize) -> Option<u8> {
        self.cell(index).map(|cell| cell.load(Ordering::Acquire))
    }
}

// Copies a states file through a mapping of its exact size, which sees every store the helper made.
#[cfg(windows)]
fn mapped_bytes(path: &Path, count: usize) -> Option<Vec<u8>> {
    let size = HEADER_LEN + count;
    let mapped = Mapped::open(path, false, size).ok()?;
    Some(mapped.bytes().to_vec())
}

// Reads the state bytes of a states file written by the helper with this pid.
#[cfg(windows)]
pub fn read(path: &Path, pid: u32, count: usize) -> Option<Vec<u8>> {
    let bytes = mapped_bytes(path, count)?;
    states_of(&bytes, pid, count).map(<[u8]>::to_vec)
}

// Reads the state bytes of a states file whatever helper wrote it, for a run the launcher didn't see end.
#[cfg(windows)]
pub fn read_left(path: &Path, count: usize) -> Option<Vec<u8>> {
    let bytes = mapped_bytes(path, count)?;
    states_of(&bytes, writer(&bytes)?, count).map(<[u8]>::to_vec)
}

#[cfg(test)]
mod tests;
