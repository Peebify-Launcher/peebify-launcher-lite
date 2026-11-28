// ------------ Hang Watch ------------
// A watchdog thread that notices when the UI thread has not come back to its message loop for over five seconds and,
// once per hang, writes the stack of every thread in the process to crashes.log and the launch log.

use std::ffi::c_void;
use std::sync::Once;
use std::time::{Duration, Instant};

use peebify_helpers::common::wide;
use peebify_ui::thread::{heartbeat, Beat};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SYMBOL_INFOW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Thread32First, Thread32Next, MODULEENTRY32W,
    TH32CS_SNAPMODULE, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_BLOCK, SMTO_ERRORONEXIT, WM_NULL};

const STALL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(2500);
const IDLE_POLL: Duration = Duration::from_secs(5);
const ANSWER_WAIT_MS: u32 = 2000;
const MAX_FRAMES: usize = 48;
const MAX_SYMBOL_CHARS: u32 = 512;
const SYMBOL_OPTIONS: u32 = 0x2 | 0x4 | 0x10 | 0x200 | 0x80000;

// Starts the hang watch thread once, however often it is called.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("hang-watch".to_string()).spawn(watch) {
            log::warn!("hang: the hang watch could not be started: {e}");
        }
    });
}

// ------------ Watching ------------
// The UI thread's heartbeat is read every few seconds, less often while it waits. A busy stretch over the limit is
// confirmed by a message the thread must answer within two seconds; only then are the stacks written, once a stretch.

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    Ask(Beat),
    Answered,
}

// Decides from the heartbeat whether to wait, ask the UI thread, or note that a reported hang ended.
fn step(beat: Option<Beat>, reported: Option<u64>) -> Step {
    match (beat, reported) {
        (Some(beat), Some(since)) if beat.since == since => Step::Wait,
        (_, Some(_)) => Step::Answered,
        (Some(beat), None) if beat.busy >= STALL => Step::Ask(beat),
        _ => Step::Wait,
    }
}

struct Reported {
    since: u64,
    at: Instant,
    busy: Duration,
}

// Runs the watch loop forever, reporting each confirmed hang once and noting when it ends.
fn watch() {
    let mut reported: Option<Reported> = None;
    let mut busy = false;
    loop {
        std::thread::sleep(if busy { POLL } else { IDLE_POLL });
        let beat = heartbeat();
        busy = beat.is_some() || reported.is_some();
        match step(beat, reported.as_ref().map(|r| r.since)) {
            Step::Wait => {}
            Step::Answered => {
                if let Some(r) = reported.take() {
                    let lasted = (r.busy + r.at.elapsed()).as_secs();
                    tell(format!("hang: the UI thread answers again after about {lasted} s"));
                }
            }
            Step::Ask(beat) => {
                if answers(beat.mailbox) {
                    continue;
                }
                let Some(still) = heartbeat().filter(|now| now.since == beat.since) else {
                    continue;
                };
                report(&still);
                reported = Some(Reported { since: still.since, at: Instant::now(), busy: still.busy });
            }
        }
    }
}

// Tells whether the UI thread's window answers a message within two seconds.
fn answers(mailbox: isize) -> bool {
    let mut result = 0usize;
    let flags = SMTO_BLOCK | SMTO_ERRORONEXIT;
    unsafe { SendMessageTimeoutW(mailbox as _, WM_NULL, 0, 0, flags, ANSWER_WAIT_MS, &mut result) != 0 }
}

// Logs a warning from a fresh thread, so a logger held by a stopped thread cannot block the watch.
fn tell(text: String) {
    let spawned = std::thread::Builder::new().name("hang-log".to_string()).spawn(move || log::warn!("{text}"));
    if let Err(e) = spawned {
        super::logger::append("crash", &format!("hang: the launch log could not be written: {e}"));
    }
}

// Reads every other thread's stack and writes the hang report to the crash log and the launch log.
fn report(beat: &Beat) {
    let started = Instant::now();
    let me = unsafe { GetCurrentThreadId() };
    let modules = modules();
    let mut threads: Vec<u32> = thread_ids().into_iter().filter(|id| *id != me).collect();
    threads.sort_by_key(|id| *id != beat.thread_id);
    let stacks: Vec<Stack> = threads.into_iter().map(|id| capture(id, &modules)).collect();
    let symbols = Symbols::load();
    let text = describe(beat, &stacks, &modules, symbols.as_ref(), started.elapsed());
    drop(symbols);
    super::logger::append("crash", &text);
    tell(text);
}

// ------------ Threads And Modules ------------
// The process's threads and loaded modules, read before any thread is stopped, with each module's table of
// functions found in its own headers so that walking a stopped thread takes no lock.

struct Module {
    base: u64,
    size: u64,
    name: String,
    table: u64,
    count: usize,
}

impl Module {
    // Tells whether an address lies inside this module.
    fn holds(&self, pc: u64) -> bool {
        pc >= self.base && pc - self.base < self.size
    }

    // Finds the function table entry covering an address in this module, or None for code without one.
    fn function(&self, pc: u64) -> Option<*const c_void> {
        if self.table == 0 || !self.holds(pc) {
            return None;
        }
        let rva = u32::try_from(pc - self.base).ok()?;
        let entries = unsafe { std::slice::from_raw_parts(self.table as *const [u32; 3], self.count) };
        let found = entries.get(entries.partition_point(|entry| entry[0] <= rva).checked_sub(1)?)?;
        if rva >= found[1] {
            return None;
        }
        let chained = found[2] & 1 != 0;
        let entry = if chained { self.base + u64::from(found[2] & !1) } else { found as *const [u32; 3] as u64 };
        Some(entry as *const c_void)
    }
}

// Finds a loaded module's function table from its own headers, or None when it has none.
fn exception_table(base: u64, size: u64) -> Option<(u64, usize)> {
    let read = |offset: u64, bytes: u64| -> Option<u32> {
        if offset.checked_add(bytes)? > size {
            return None;
        }
        Some(unsafe {
            match bytes {
                2 => u32::from(((base + offset) as *const u16).read_unaligned()),
                _ => ((base + offset) as *const u32).read_unaligned(),
            }
        })
    };
    let headers = u64::from(read(0x3C, 4)?);
    if read(headers, 4)? != 0x4550 || read(headers + 24, 2)? != 0x20B || read(headers + 24 + 108, 4)? < 4 {
        return None;
    }
    let (rva, length) = (u64::from(read(headers + 24 + 136, 4)?), u64::from(read(headers + 24 + 140, 4)?));
    (rva != 0 && length >= 12 && rva + length <= size).then(|| (base + rva, (length / 12) as usize))
}

// Turns a zero-terminated wide string into text.
fn from_wide(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())])
}

// Lists the process's loaded modules with their function tables, read before any thread is stopped.
fn modules() -> Vec<Module> {
    let mut found = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let mut entry = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Module32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let (base, size) = (entry.modBaseAddr as u64, u64::from(entry.modBaseSize));
        let (table, count) = exception_table(base, size).unwrap_or((0, 0));
        found.push(Module { base, size, name: from_wide(&entry.szModule), table, count });
        more = unsafe { Module32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    found
}

// Lists the ids of every thread in this process.
fn thread_ids() -> Vec<u32> {
    let mut found = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let process = unsafe { GetCurrentProcessId() };
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process {
            found.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    found
}

// Returns a thread's name, or an empty string when it has none.
fn thread_name(handle: HANDLE) -> String {
    let mut text: *mut u16 = std::ptr::null_mut();
    if unsafe { GetThreadDescription(handle, &mut text) } < 0 || text.is_null() {
        return String::new();
    }
    let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    unsafe { LocalFree(text.cast()) };
    name
}

// ------------ Stacks ------------
// Threads are stopped one at a time and unwound into a buffer made beforehand, then let go.
// Nothing in between allocates or locks, so a stopped thread holding the heap or the logger cannot stall the watch.

struct Stack {
    id: u32,
    name: String,
    frames: Vec<u64>,
    problem: Option<&'static str>,
}

// Reads one thread's name and stack, noting why when the stack could not be read.
fn capture(id: u32, modules: &[Module]) -> Stack {
    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
    let handle = unsafe { OpenThread(access, 0, id) };
    if handle.is_null() {
        return Stack { id, name: String::new(), frames: Vec::new(), problem: Some("it could not be opened") };
    }
    let mut frames = [0u64; MAX_FRAMES];
    let walked = walk_stopped(handle, modules, &mut frames);
    let name = thread_name(handle);
    unsafe { CloseHandle(handle) };
    match walked {
        Ok(count) => Stack { id, name, frames: frames[..count].to_vec(), problem: None },
        Err(problem) => Stack { id, name, frames: Vec::new(), problem: Some(problem) },
    }
}

// Stops a thread, unwinds its stack into the buffer and lets it go, returning the frame count.
#[cfg(target_arch = "x86_64")]
fn walk_stopped(handle: HANDLE, modules: &[Module], frames: &mut [u64]) -> Result<usize, &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, CONTEXT, CONTEXT_FULL_AMD64};
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};

    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    if unsafe { SuspendThread(handle) } == u32::MAX {
        return Err("it could not be stopped");
    }
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    let walked = if unsafe { GetThreadContext(handle, &mut context.0) } != 0 {
        Ok(unwind(&mut context.0, modules, frames))
    } else {
        Err("its registers could not be read")
    };
    unsafe { ResumeThread(handle) };
    walked
}

// Reports that stacks cannot be read on anything but x64.
#[cfg(not(target_arch = "x86_64"))]
fn walk_stopped(_: HANDLE, _: &[Module], _: &mut [u64]) -> Result<usize, &'static str> {
    Err("stacks are only read on x64")
}

// Returns the committed memory region holding the stack pointer, or None when it is not committed.
#[cfg(target_arch = "x86_64")]
fn stack_region(sp: u64) -> Option<std::ops::Range<u64>> {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT};
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    if unsafe { VirtualQuery(sp as *const c_void, &mut info, size) } != size || info.State != MEM_COMMIT {
        return None;
    }
    let start = info.BaseAddress as u64;
    Some(start..start + info.RegionSize as u64)
}

// Unwinds a stopped thread's registers frame by frame into the buffer, returning how many it filled.
#[cfg(target_arch = "x86_64")]
fn unwind(
    context: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT,
    modules: &[Module],
    frames: &mut [u64],
) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    let stack = stack_region(context.Rsp);
    let mut count = 0;
    while count < frames.len() {
        let (pc, sp) = (context.Rip, context.Rsp);
        if pc == 0 {
            break;
        }
        frames[count] = pc;
        count += 1;
        let (Some(module), Some(stack)) = (modules.iter().find(|m| m.holds(pc)), stack.as_ref()) else {
            break;
        };
        if !stack.contains(&sp) || !stack.contains(&(sp + 7)) {
            break;
        }
        match module.function(pc) {
            Some(entry) => unsafe {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    module.base,
                    pc,
                    entry.cast(),
                    context,
                    &mut data,
                    &mut frame,
                    std::ptr::null_mut(),
                );
            },
            None => {
                context.Rip = unsafe { (sp as *const u64).read() };
                context.Rsp = sp + 8;
            }
        }
        if context.Rsp <= sp && context.Rip == pc {
            break;
        }
    }
    count
}

// ------------ Symbols ------------
// Names from the PDB beside each module when there is one, through the system's dbghelp loaded only for a report,
// under its own handle so the panic hook's use of it is left alone. Without a PDB a frame is its module and offset.

type SymSetOptions = unsafe extern "system" fn(u32) -> u32;
type SymInitializeW = unsafe extern "system" fn(HANDLE, *const u16, i32) -> i32;
type SymFromAddrW = unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFOW) -> i32;
type SymGetLineFromAddrW64 = unsafe extern "system" fn(HANDLE, u64, *mut u32, *mut IMAGEHLP_LINEW64) -> i32;
type SymCleanup = unsafe extern "system" fn(HANDLE) -> i32;

struct Symbols {
    process: HANDLE,
    from_addr: SymFromAddrW,
    line: SymGetLineFromAddrW64,
    cleanup: SymCleanup,
}

// Looks up an exported function in a loaded library by name.
fn found(library: HMODULE, name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    let name: Vec<u8> = name.bytes().chain([0]).collect();
    unsafe { GetProcAddress(library, name.as_ptr()) }
}

impl Symbols {
    // Loads dbghelp from the system folder under its own process handle, or None when it is unavailable.
    fn load() -> Option<Symbols> {
        let name = wide("dbghelp.dll");
        let library = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if library.is_null() {
            return None;
        }
        let (options, initialize, from_addr, line, cleanup) = unsafe {
            (
                std::mem::transmute::<_, SymSetOptions>(found(library, "SymSetOptions")?),
                std::mem::transmute::<_, SymInitializeW>(found(library, "SymInitializeW")?),
                std::mem::transmute::<_, SymFromAddrW>(found(library, "SymFromAddrW")?),
                std::mem::transmute::<_, SymGetLineFromAddrW64>(found(library, "SymGetLineFromAddrW64")?),
                std::mem::transmute::<_, SymCleanup>(found(library, "SymCleanup")?),
            )
        };
        let mut process: HANDLE = std::ptr::null_mut();
        let me = unsafe { GetCurrentProcess() };
        if unsafe { DuplicateHandle(me, me, me, &mut process, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return None;
        }
        let search = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.display().to_string()));
        let search = wide(&search.unwrap_or_default());
        unsafe { options(SYMBOL_OPTIONS) };
        if unsafe { initialize(process, search.as_ptr(), 1) } == 0 {
            unsafe { CloseHandle(process) };
            return None;
        }
        Some(Symbols { process, from_addr, line, cleanup })
    }

    // Returns the symbol name at an address and the offset into it, or None without a PDB.
    fn name(&self, address: u64) -> Option<(String, u64)> {
        const WORDS: usize = (std::mem::size_of::<SYMBOL_INFOW>() + MAX_SYMBOL_CHARS as usize * 2) / 8 + 1;
        let mut buffer = [0u64; WORDS];
        let info = buffer.as_mut_ptr().cast::<SYMBOL_INFOW>();
        let mut displacement = 0u64;
        unsafe {
            (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX_SYMBOL_CHARS;
            if (self.from_addr)(self.process, address, &mut displacement, info) == 0 {
                return None;
            }
            let length = ((*info).NameLen.min(MAX_SYMBOL_CHARS)) as usize;
            let name = std::slice::from_raw_parts(std::ptr::addr_of!((*info).Name).cast::<u16>(), length);
            Some((String::from_utf16_lossy(name), displacement))
        }
    }

    // Returns the source file and line for an address, or None when unknown.
    fn line(&self, address: u64) -> Option<(String, u32)> {
        let size = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
        let mut line = IMAGEHLP_LINEW64 { SizeOfStruct: size, ..Default::default() };
        let mut displacement = 0u32;
        if unsafe { (self.line)(self.process, address, &mut displacement, &mut line) } == 0 || line.FileName.is_null() {
            return None;
        }
        let length = (0..).take_while(|&i| unsafe { *line.FileName.add(i) } != 0).count();
        let file = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(line.FileName, length) });
        Some((file, line.LineNumber))
    }
}

impl Drop for Symbols {
    // Releases dbghelp's symbols and closes the process handle they were loaded under.
    fn drop(&mut self) {
        unsafe {
            (self.cleanup)(self.process);
            CloseHandle(self.process);
        }
    }
}

// ------------ The Report ------------
// The UI thread first, then every other thread; a stack the same as one already written names that thread instead.

// Formats one stack frame with its module, symbol and source line where known.
fn frame_text(index: usize, address: u64, modules: &[Module], symbols: Option<&Symbols>) -> String {
    let lookup = if index == 0 { address } else { address.saturating_sub(1) };
    let module = modules.iter().find(|m| m.holds(address));
    let module_name = module.map_or("?", |m| m.name.as_str());
    let mut text = format!("    #{index:02} 0x{address:016x} ");
    match symbols.and_then(|s| s.name(lookup)) {
        Some((name, displacement)) => text.push_str(&format!("{module_name}!{name}+0x{displacement:x}")),
        None => match module {
            Some(m) => text.push_str(&format!("{module_name}+0x{:x}", address - m.base)),
            None => text.push('?'),
        },
    }
    if let Some((file, line)) = symbols.and_then(|s| s.line(lookup)) {
        text.push_str(&format!(" ({file}:{line})"));
    }
    text
}

// Builds the hang report text, naming an earlier thread instead of repeating an identical stack.
fn describe(beat: &Beat, stacks: &[Stack], modules: &[Module], symbols: Option<&Symbols>, took: Duration) -> String {
    let mut text = format!(
        "hang: the UI thread (id {}) has not come back to its message loop for {} s; the stacks of all {} other \
         threads follow (read in {} ms{})",
        beat.thread_id,
        beat.busy.as_secs(),
        stacks.len(),
        took.as_millis(),
        if symbols.is_some() { "" } else { ", no symbols" }
    );
    for (at, stack) in stacks.iter().enumerate() {
        let ui = if stack.id == beat.thread_id { " (the UI thread)" } else { "" };
        text.push_str(&format!("\nthread {} \"{}\"{ui}:", stack.id, stack.name));
        if let Some(problem) = stack.problem {
            text.push_str(&format!(" no stack, {problem}"));
            continue;
        }
        let twin = stacks[..at].iter().find(|other| !other.frames.is_empty() && other.frames == stack.frames);
        if let Some(twin) = twin {
            text.push_str(&format!(" the same stack as thread {}", twin.id));
            continue;
        }
        for (index, address) in stack.frames.iter().enumerate() {
            text.push('\n');
            text.push_str(&frame_text(index, *address, modules, symbols));
        }
    }
    text
}

// ------------ Tests ------------
// The watch's steps, the function table of this test exe, and a parked thread's stack read and named from the PDB.

#[cfg(test)]
mod tests {
    use super::*;

    fn beat(since: u64, busy_s: u64) -> Beat {
        Beat { thread_id: 7, mailbox: 1, since, busy: Duration::from_secs(busy_s) }
    }

    #[test]
    fn a_long_busy_stretch_is_asked_about_once_and_its_end_is_noticed() {
        assert_eq!(step(None, None), Step::Wait);
        assert_eq!(step(Some(beat(10, 4)), None), Step::Wait);
        assert_eq!(step(Some(beat(10, 5)), None), Step::Ask(beat(10, 5)));
        assert_eq!(step(Some(beat(10, 30)), Some(10)), Step::Wait);
        assert_eq!(step(Some(beat(99, 0)), Some(10)), Step::Answered);
        assert_eq!(step(None, Some(10)), Step::Answered);
    }

    #[inline(never)]
    fn parked_for_the_hang_watch(id: std::sync::mpsc::Sender<u32>, wake: std::sync::mpsc::Receiver<()>) {
        let _ = id.send(unsafe { GetCurrentThreadId() });
        let _ = wake.recv();
    }

    #[test]
    fn this_exe_has_a_function_table_that_finds_its_own_code() {
        let modules = modules();
        let pc = parked_for_the_hang_watch as *const () as u64;
        let module = modules.iter().find(|m| m.holds(pc)).expect("the test exe is a loaded module");
        assert!(module.count > 100);
        assert!(module.function(pc + 1).is_some());
        assert!(module.function(module.base).is_none());
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn a_parked_thread_is_read_named_and_let_go() {
        let (tell, heard) = std::sync::mpsc::channel();
        let (wake, woken) = std::sync::mpsc::channel();
        let parked = std::thread::Builder::new()
            .name("parked-for-test".to_string())
            .spawn(move || parked_for_the_hang_watch(tell, woken))
            .unwrap();
        let id = heard.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let modules = modules();
        let stack = capture(id, &modules);
        assert_eq!(stack.problem, None);
        assert_eq!(stack.name, "parked-for-test");
        assert!(stack.frames.len() > 3, "{:x?}", stack.frames);
        let symbols = Symbols::load();
        let beat = Beat { thread_id: id, mailbox: 1, since: 1, busy: Duration::from_secs(6) };
        let text = describe(&beat, &[stack], &modules, symbols.as_ref(), Duration::ZERO);
        assert!(text.contains("\"parked-for-test\" (the UI thread)"), "{text}");
        assert!(text.contains("parked_for_the_hang_watch"), "{text}");
        wake.send(()).unwrap();
        parked.join().unwrap();
    }
}
