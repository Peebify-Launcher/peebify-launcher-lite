// ------------ UI Thread ------------
// The one thread that owns every native window: its mailbox, jobs, effects, turns, state slots and delays.
// Delays run on the held clock while a driver holds it, and the stop waits only as long as it is told.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW, RegisterClassExW, SetTimer,
    TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_TIMER, WNDCLASSEXW,
};
use windows::core::{w, PCSTR, PCWSTR};

const THREAD_NAME: &str = "native-ui";
const MAILBOX_CLASS: PCWSTR = w!("PeebifyUiMailbox");
const JOBS_WAITING: u32 = WM_APP + 1;
const SHUT_DOWN: u32 = WM_APP + 2;
const MOST_PASSES: u32 = 64;

type Job = Box<dyn FnOnce(&mut Ui)>;
type Posted = Box<dyn FnOnce(&mut Ui) + Send>;
type Effect = Box<dyn FnOnce() -> Job>;

// ------------ Shared ------------
// What the UI thread and every other thread both hold: the posted jobs, the mailbox's handle and the two signals.

#[derive(Default)]
struct Shared {
    jobs: Mutex<VecDeque<Posted>>,
    waking: AtomicBool,
    stopped: AtomicBool,
    mailbox: AtomicIsize,
    ready: Signal,
    done: Signal,
}

#[derive(Default)]
struct Signal {
    raised: Mutex<bool>,
    changed: Condvar,
}

// Locks a mutex, taking the value anyway when another thread panicked while holding it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Signal {
    // Raises the signal and wakes every thread waiting on it.
    fn raise(&self) {
        *lock(&self.raised) = true;
        self.changed.notify_all();
    }

    // Waits up to the given time for the signal and tells whether it was raised.
    fn wait(&self, within: Duration) -> bool {
        let raised = lock(&self.raised);
        let (raised, _) =
            self.changed.wait_timeout_while(raised, within, |raised| !*raised).unwrap_or_else(PoisonError::into_inner);
        *raised
    }
}

impl Shared {
    // Posts one wake-up to the mailbox, skipping it when one is already on its way or there is no mailbox yet.
    fn wake(&self) {
        if self.waking.swap(true, Ordering::SeqCst) {
            return;
        }
        let mailbox = self.mailbox.load(Ordering::SeqCst);
        if mailbox == 0 {
            return;
        }
        let posted = unsafe { PostMessageW(Some(HWND(mailbox as _)), JOBS_WAITING, WPARAM(0), LPARAM(0)) };
        if posted.is_err() {
            self.waking.store(false, Ordering::SeqCst);
        }
    }

    // Takes every posted job at once and lets the next post wake the thread again.
    fn take_jobs(&self) -> VecDeque<Posted> {
        self.waking.store(false, Ordering::SeqCst);
        std::mem::take(&mut *lock(&self.jobs))
    }
}

// ------------ Heartbeat ------------
// When the UI thread last left its message wait or ended a turn, its Windows thread id and its mailbox, so a watchdog
// on another thread can tell a stuck UI thread from an idle one.

static ORIGIN: OnceLock<Instant> = OnceLock::new();
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static MAILBOX: AtomicIsize = AtomicIsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beat {
    pub thread_id: u32,
    pub mailbox: isize,
    pub since: u64,
    pub busy: Duration,
}

// Returns the milliseconds since the first stamp, plus one so a stamp is never zero.
fn stamp() -> u64 {
    u64::try_from(ORIGIN.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX - 1) + 1
}

// Records that the UI thread is busy from now on, for the watchdog.
fn beat() {
    BUSY_SINCE.store(stamp(), Ordering::SeqCst);
}

// Records that the UI thread is waiting for messages, so the watchdog sees it as idle.
fn idle() {
    BUSY_SINCE.store(0, Ordering::SeqCst);
}

// Returns how long the UI thread has been busy and where it lives, or nothing while it is idle or not up.
pub fn heartbeat() -> Option<Beat> {
    let since = BUSY_SINCE.load(Ordering::SeqCst);
    let thread_id = THREAD_ID.load(Ordering::SeqCst);
    let mailbox = MAILBOX.load(Ordering::SeqCst);
    if since == 0 || thread_id == 0 || mailbox == 0 {
        return None;
    }
    Some(Beat { thread_id, mailbox, since, busy: Duration::from_millis(stamp().saturating_sub(since)) })
}

// ------------ Start And Stop ------------
// Starting the thread, posting to it from anywhere, and the bounded wait for it to come up and to shut down.

#[derive(Clone)]
pub struct Poster(Arc<Shared>);

pub struct Running {
    poster: Poster,
}

// Starts the UI thread with a first job that builds its windows, or nothing if it cannot start.
pub fn start(build: impl FnOnce(&mut Ui) + Send + 'static) -> Option<Running> {
    let shared = Arc::new(Shared::default());
    let poster = Poster(shared.clone());
    let spawned = std::thread::Builder::new().name(THREAD_NAME.to_string()).spawn(move || run(shared, Box::new(build)));
    match spawned {
        Ok(_) => Some(Running { poster }),
        Err(error) => {
            log::error!("The native UI thread could not be started: {error}");
            None
        }
    }
}

impl Running {
    // Returns the poster that hands jobs to the running UI thread.
    pub fn poster(&self) -> &Poster {
        &self.poster
    }

    // Waits up to the given time for the UI thread to finish its first turn and tells whether it did.
    pub fn wait_ready(&self, within: Duration) -> bool {
        self.poster.0.ready.wait(within)
    }

    // Refuses new posts, asks the UI thread to quit and tells whether it finished within the given time.
    pub fn stop(&self, within: Duration) -> bool {
        let shared = &self.poster.0;
        shared.stopped.store(true, Ordering::SeqCst);
        let mailbox = shared.mailbox.load(Ordering::SeqCst);
        if mailbox == 0 {
            return false;
        }
        let posted = unsafe { PostMessageW(Some(HWND(mailbox as _)), SHUT_DOWN, WPARAM(0), LPARAM(0)) };
        posted.is_ok() && shared.done.wait(within)
    }
}

impl Poster {
    // Queues a job for the UI thread from any thread without blocking, dropping it once a stop was asked.
    pub fn post(&self, job: impl FnOnce(&mut Ui) + Send + 'static) {
        if self.0.stopped.load(Ordering::SeqCst) {
            return;
        }
        lock(&self.0.jobs).push_back(Box::new(job));
        self.0.wake();
    }
}

// ------------ The Thread ------------
// The thread's start order, its message loop, and the mailbox: a message-only window that every wake-up goes to.

// Sets up the UI thread and its mailbox, runs the first turn, says it is ready, then pumps messages.
fn run(shared: Arc<Shared>, build: Posted) {
    THREAD_ID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    beat();
    set_thread_awareness();
    let Some(mailbox) = open_mailbox() else {
        shared.stopped.store(true, Ordering::SeqCst);
        lock(&shared.jobs).clear();
        return;
    };
    let mut ui = Ui::new(shared.clone(), mailbox, Box::new(MailboxTimers(mailbox)));
    ui.jobs.push_back(build);
    come_home(Box::new(ui));
    shared.mailbox.store(mailbox, Ordering::SeqCst);
    MAILBOX.store(mailbox, Ordering::SeqCst);
    turn();
    shared.ready.raise();
    if let Err(error) = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) } {
        log::error!("The native UI thread could not start the Windows Runtime: {error}");
    }
    pump();
}

// Pumps Windows messages until the thread's queue says quit, marking the thread idle while it waits.
fn pump() {
    let mut message = MSG::default();
    loop {
        idle();
        let got = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
        beat();
        if got <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

// Makes the UI thread per-monitor DPI aware, or logs that this Windows assumes a scale of 1.
fn set_thread_awareness() {
    type SetThreadDpiAwarenessContext = unsafe extern "system" fn(isize) -> isize;
    const PER_MONITOR_V2: isize = -4;
    match find_function("user32.dll", "SetThreadDpiAwarenessContext") {
        Some(found) => unsafe {
            std::mem::transmute::<usize, SetThreadDpiAwarenessContext>(found)(PER_MONITOR_V2);
        },
        None => log::warn!("This Windows has no per-thread display scaling; the native UI assumes a scale of 1"),
    }
}

// Registers and creates the message-only mailbox window, or returns nothing after logging why it failed.
fn open_mailbox() -> Option<isize> {
    let instance = match unsafe { GetModuleHandleW(None) } {
        Ok(module) => HINSTANCE(module.0),
        Err(error) => {
            log::error!("The native UI thread could not find its module: {error}");
            return None;
        }
    };
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(mailbox_procedure),
        hInstance: instance,
        lpszClassName: MAILBOX_CLASS,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&class) };
    let made = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            MAILBOX_CLASS,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    };
    match made {
        Ok(hwnd) => Some(hwnd.0 as isize),
        Err(error) => {
            log::error!("The native UI thread's mailbox could not be made: {error}");
            None
        }
    }
}

// Records the mailbox's wake-ups, stop and timer messages for the turn, and ignores close requests.
unsafe extern "system" fn mailbox_procedure(hwnd: HWND, id: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match id {
        JOBS_WAITING | SHUT_DOWN | WM_TIMER => {
            record(Message { hwnd: hwnd.0 as isize, id, wparam: wparam.0, lparam: lparam.0, payload: None });
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, id, wparam, lparam) },
    }
}

trait Timers {
    // Sets a one-shot timer with the given id and tells whether it was set.
    fn set(&self, id: u32, ms: u32) -> bool;
    // Kills the timer with the given id.
    fn kill(&self, id: u32);
}

struct MailboxTimers(isize);

impl Timers for MailboxTimers {
    // Sets a timer on the mailbox window and tells whether Windows accepted it.
    fn set(&self, id: u32, ms: u32) -> bool {
        unsafe { SetTimer(Some(HWND(self.0 as _)), id as usize, ms, None) != 0 }
    }

    // Kills the mailbox window's timer with the given id, ignoring one that is already gone.
    fn kill(&self, id: u32) {
        let _ = unsafe { KillTimer(Some(HWND(self.0 as _)), id as usize) };
    }
}

// ------------ The Turn ------------
// A turn takes one item at a time: a job, a recorded message, the turn-end hooks, their re-checks, an effect.
// One that never settles stops after 64 passes and goes on after Windows has had a turn, so the window still answers.

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Message {
    pub hwnd: isize,
    pub id: u32,
    pub wparam: usize,
    pub lparam: isize,
    pub payload: Option<Payload>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Payload {
    Rect(RECT),
    Ime { composition: String, result: String, attrs: Vec<u8>, cursor: i32 },
}

struct Home {
    ui: RefCell<Option<Box<Ui>>>,
    recorded: RefCell<VecDeque<Message>>,
}

thread_local! {
    static HOME: Home = const { Home { ui: RefCell::new(None), recorded: RefCell::new(VecDeque::new()) } };
}

// Takes the UI state out of its resting place, or returns nothing while a turn already holds it.
fn leave_home() -> Option<Box<Ui>> {
    HOME.try_with(|home| home.ui.borrow_mut().take()).ok().flatten()
}

// Puts the UI state back in its resting place between turns.
fn come_home(ui: Box<Ui>) {
    let _ = HOME.try_with(|home| *home.ui.borrow_mut() = Some(ui));
}

// Takes the oldest recorded message, or returns nothing when none is waiting.
fn next_recorded() -> Option<Message> {
    HOME.try_with(|home| home.recorded.borrow_mut().pop_front()).ok().flatten()
}

// Records a window message for the UI and runs a turn, which handles it now unless a turn already runs.
pub(crate) fn record(message: Message) {
    let _ = HOME.try_with(|home| home.recorded.borrow_mut().push_back(message));
    turn();
}

// Runs one turn over the jobs, messages, hooks and effects until nothing is left or it fails to settle.
fn turn() {
    let Some(mut ui) = leave_home() else {
        return;
    };
    ui.turns += 1;
    let mut passes = 0;
    loop {
        if passes >= MOST_PASSES && ui.marked {
            unsettled();
            ui.after(Duration::ZERO, |_| {});
            break;
        }
        if let Some(job) = ui.next_job() {
            job(&mut ui);
        } else if let Some(message) = next_recorded() {
            ui.messages += 1;
            ui.handle(&message);
        } else if ui.marked {
            passes += 1;
            ui.marked = false;
            for hook in ui.turn_end.clone() {
                hook(&mut ui);
            }
        } else if ui.settle.clone().into_iter().any(|wants| wants(&mut ui)) {
            ui.marked = true;
        } else if let Some(effect) = ui.effects.pop_front() {
            come_home(ui);
            let follow_up = effect();
            let Some(back) = leave_home() else {
                return;
            };
            ui = back;
            ui.jobs.push_back(follow_up);
        } else {
            break;
        }
    }
    come_home(ui);
    beat();
}

// Logs once per process that a turn did not settle and was put off.
fn unsettled() {
    static TOLD: AtomicBool = AtomicBool::new(false);
    if !TOLD.swap(true, Ordering::SeqCst) {
        log::warn!("A UI turn did not settle after {MOST_PASSES} passes, so it goes on after Windows has had a turn");
    }
}

// ------------ The State ------------
// Everything the UI thread keeps, reached only through `Ui`: queued work, delays, hooks, counters and one slot per
// type for the files built on top.

pub struct Ui {
    shared: Arc<Shared>,
    mailbox: isize,
    timers: Box<dyn Timers>,
    jobs: VecDeque<Job>,
    effects: VecDeque<Effect>,
    delays: HashMap<u32, Job>,
    held: Vec<(u32, Instant)>,
    last_delay: u32,
    slots: HashMap<TypeId, Box<dyn Any>>,
    handlers: Vec<fn(&mut Ui, &Message)>,
    turn_end: Vec<fn(&mut Ui)>,
    settle: Vec<fn(&mut Ui) -> bool>,
    at_quit: Vec<fn(&mut Ui)>,
    marked: bool,
    turns: u64,
    messages: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delay(u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub turns: u64,
    pub messages: u64,
}

impl Ui {
    // Makes empty UI state around the shared queue, the mailbox and its timers.
    fn new(shared: Arc<Shared>, mailbox: isize, timers: Box<dyn Timers>) -> Self {
        Self {
            shared,
            mailbox,
            timers,
            jobs: VecDeque::new(),
            effects: VecDeque::new(),
            delays: HashMap::new(),
            held: Vec::new(),
            last_delay: 0,
            slots: HashMap::new(),
            handlers: Vec::new(),
            turn_end: Vec::new(),
            settle: Vec::new(),
            at_quit: Vec::new(),
            marked: false,
            turns: 0,
            messages: 0,
        }
    }

    // Returns a poster other threads can use to queue jobs for this UI.
    pub fn poster(&self) -> Poster {
        Poster(self.shared.clone())
    }

    // Returns the UI's one value of the given type, making a default one the first time it is asked for.
    pub fn slot<T: Default + 'static>(&mut self) -> &mut T {
        let kept = self.slots.entry(TypeId::of::<T>()).or_insert_with(|| Box::new(T::default()));
        match kept.downcast_mut::<T>() {
            Some(value) => value,
            None => unreachable!("a slot holds the type it is keyed by"),
        }
    }

    // Runs a job once after the given delay and returns a handle that can cancel it.
    pub fn after(&mut self, delay: Duration, job: impl FnOnce(&mut Ui) + 'static) -> Delay {
        let mut id = self.last_delay.wrapping_add(1);
        while id == 0 || self.delays.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        self.last_delay = id;
        let ms = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
        if crate::clock::held() {
            self.held.push((id, crate::clock::now() + delay));
            self.delays.insert(id, Box::new(job));
        } else if self.timers.set(id, ms) {
            self.delays.insert(id, Box::new(job));
        } else {
            log::error!("A delay of {ms} ms could not be set on the native UI thread");
        }
        Delay(id)
    }

    // Cancels a delay that has not run yet, and does nothing for one that already ran.
    pub fn cancel(&mut self, delay: Delay) {
        self.held.retain(|(id, _)| *id != delay.0);
        if self.delays.remove(&delay.0).is_some() {
            self.timers.kill(delay.0);
        }
    }

    // Queues every held delay that is due on the held clock and tells whether any was.
    pub fn fire_due(&mut self) -> bool {
        let now = crate::clock::now();
        let mut due: Vec<(u32, Instant)> = self.held.iter().filter(|(_, at)| *at <= now).copied().collect();
        due.sort_by_key(|(id, at)| (*at, *id));
        self.held.retain(|(_, at)| *at > now);
        for (id, _) in &due {
            if let Some(job) = self.delays.remove(id) {
                self.jobs.push_back(job);
            }
        }
        !due.is_empty()
    }

    // Returns when the next held delay is due, or nothing when none is held.
    pub fn next_due(&self) -> Option<Instant> {
        self.held.iter().map(|(_, at)| *at).min()
    }

    // Asks for the turn-end hooks to run before this turn ends.
    pub fn mark(&mut self) {
        self.marked = true;
    }

    // Adds a hook that runs at the end of each marked turn, once however often it is added.
    pub fn at_turn_end(&mut self, hook: fn(&mut Ui)) {
        if !self.turn_end.iter().any(|kept| *kept as usize == hook as usize) {
            self.turn_end.push(hook);
        }
    }

    // Adds a check that may ask for one more pass of turn-end hooks before the turn rests.
    pub(crate) fn before_rest(&mut self, wants: fn(&mut Ui) -> bool) {
        if !self.settle.iter().any(|kept| *kept as usize == wants as usize) {
            self.settle.push(wants);
        }
    }

    // Adds a hook that runs once when the UI thread is asked to quit.
    pub fn on_quit(&mut self, hook: fn(&mut Ui)) {
        if !self.at_quit.iter().any(|kept| *kept as usize == hook as usize) {
            self.at_quit.push(hook);
        }
    }

    // Returns how many turns ran and how many messages were handled so far.
    pub fn counters(&self) -> Counters {
        Counters { turns: self.turns, messages: self.messages }
    }

    // Queues a call that runs with the UI state at rest, then hands its result to a follow-up job.
    pub(crate) fn effect<R: 'static>(
        &mut self,
        call: impl FnOnce() -> R + 'static,
        then: impl FnOnce(&mut Ui, R) + 'static,
    ) {
        self.effects.push_back(Box::new(move || {
            let returned = call();
            let follow_up: Job = Box::new(move |ui: &mut Ui| then(ui, returned));
            follow_up
        }));
    }

    // Adds a handler for messages from the kit's windows, once however often it is added.
    pub(crate) fn on_message(&mut self, handler: fn(&mut Ui, &Message)) {
        if !self.handlers.iter().any(|kept| *kept as usize == handler as usize) {
            self.handlers.push(handler);
        }
    }

    // Returns the next queued job, pulling in posted ones when the local queue is empty.
    fn next_job(&mut self) -> Option<Job> {
        if self.jobs.is_empty() {
            for posted in self.shared.take_jobs() {
                self.jobs.push_back(posted);
            }
        }
        self.jobs.pop_front()
    }

    // Sends a window's message to every handler, or runs the mailbox's timer or stop message.
    fn handle(&mut self, message: &Message) {
        if message.hwnd != self.mailbox {
            for handler in self.handlers.clone() {
                handler(self, message);
            }
            return;
        }
        match message.id {
            WM_TIMER => self.fire(message.wparam as u32),
            SHUT_DOWN => self.quit(),
            _ => {}
        }
    }

    // Kills a fired timer and queues its delay's job, ignoring a timer that was already cancelled.
    fn fire(&mut self, id: u32) {
        self.timers.kill(id);
        if let Some(job) = self.delays.remove(&id) {
            self.jobs.push_back(job);
        }
    }

    // Runs the quit hooks, then says the thread is done once the rest of the turn has run.
    fn quit(&mut self) {
        for hook in std::mem::take(&mut self.at_quit) {
            hook(self);
        }
        let shared = self.shared.clone();
        self.effect(|| (), move |_, ()| shared.done.raise());
    }
}

// ------------ Functions Found At Run Time ------------
// Looks a function up by name in a system library, so one that an older Windows lacks costs a feature and never
// stops the process at load.

// Returns the address of a function in a system library, or nothing when this Windows lacks it.
pub(crate) fn find_function(library: &str, name: &str) -> Option<usize> {
    let library: Vec<u16> = library.encode_utf16().chain([0]).collect();
    let name: Vec<u8> = name.bytes().chain([0]).collect();
    let module = unsafe { LoadLibraryExW(PCWSTR(library.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok()?;
    unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) }.map(|found| found as usize)
}

// ------------ Seat For Tests ------------
// Puts a UI on the calling test's thread with a fake mailbox, so the kit's files are tested with no window: the
// test runs jobs and turns by hand and reads the timer calls the fake wrote down.

#[cfg(test)]
pub(crate) mod seat {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    use super::{come_home, leave_home, turn, Message, Poster, Running, Shared, Timers, Ui};

    pub(crate) const MAILBOX: isize = 1;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum TimerCall {
        Set(u32, u32),
        Kill(u32),
    }

    pub(crate) type TimerCalls = Rc<RefCell<Vec<TimerCall>>>;

    struct FakeTimers(TimerCalls);

    impl Timers for FakeTimers {
        fn set(&self, id: u32, ms: u32) -> bool {
            self.0.borrow_mut().push(TimerCall::Set(id, ms));
            true
        }

        fn kill(&self, id: u32) {
            self.0.borrow_mut().push(TimerCall::Kill(id));
        }
    }

    pub(crate) fn take() -> TimerCalls {
        take_for(&Poster(Arc::new(Shared::default())))
    }

    pub(crate) fn take_for(poster: &Poster) -> TimerCalls {
        let calls = TimerCalls::default();
        come_home(Box::new(Ui::new(poster.0.clone(), MAILBOX, Box::new(FakeTimers(calls.clone())))));
        calls
    }

    pub(crate) fn enter<R>(job: impl FnOnce(&mut Ui) -> R) -> R {
        let mut ui = leave_home().expect("the test took a seat first");
        let returned = job(&mut ui);
        come_home(ui);
        turn();
        returned
    }

    pub(crate) fn timer_arrives(id: u32) {
        super::record(Message { hwnd: MAILBOX, id: super::WM_TIMER, wparam: id as usize, lparam: 0, payload: None });
    }

    pub(crate) fn started() -> Running {
        let running = super::start(|_| {}).expect("the UI thread started");
        assert!(running.wait_ready(Duration::from_secs(10)));
        running
    }

    pub(crate) fn ask<R: Send + 'static>(running: &Running, job: impl FnOnce(&mut Ui) -> R + Send + 'static) -> R {
        let (answer, answered) = mpsc::channel();
        running.poster().post(move |ui| {
            let _ = answer.send(job(ui));
        });
        answered.recv_timeout(Duration::from_secs(10)).expect("the UI thread answered")
    }

    pub(crate) fn settled(running: &Running) {
        let (answer, answered) = mpsc::channel();
        running.poster().post(move |ui| {
            ui.effect(
                || (),
                move |_, _| {
                    let _ = answer.send(());
                },
            )
        });
        answered.recv_timeout(Duration::from_secs(10)).expect("the UI thread ran its effects");
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsWindow};
    use windows::core::BOOL;

    use super::*;
    use super::seat::TimerCall;

    // ------------ UI Thread Tests ------------
    // The turn's rules through the fake mailbox, then a real thread and mailbox for the stop, the window kind and load.

    #[derive(Default)]
    struct Seen(Vec<u32>);

    #[derive(Default)]
    struct Count(u32);

    fn note(ui: &mut Ui, message: &Message) {
        ui.slot::<Seen>().0.push(message.id);
    }

    fn count(ui: &mut Ui) {
        ui.slot::<Count>().0 += 1;
    }

    fn other(id: u32) -> Message {
        Message { hwnd: 77, id, wparam: 0, lparam: 0, payload: None }
    }

    #[test]
    fn posts_from_several_threads_arrive_in_each_threads_order() {
        let poster = Poster(Arc::new(Shared::default()));
        seat::take_for(&poster);
        let arrived = Arc::new(Mutex::new(Vec::new()));
        let posting: Vec<_> = (0..4u32)
            .map(|thread| {
                let (poster, arrived) = (poster.clone(), arrived.clone());
                std::thread::spawn(move || {
                    for step in 0..500u32 {
                        let arrived = arrived.clone();
                        poster.post(move |_| lock(&arrived).push((thread, step)));
                    }
                })
            })
            .collect();
        for thread in posting {
            thread.join().unwrap();
        }
        seat::enter(|_| {});
        let arrived = lock(&arrived);
        assert_eq!(arrived.len(), 2000);
        for thread in 0..4u32 {
            let steps: Vec<u32> = arrived.iter().filter(|(from, _)| *from == thread).map(|(_, step)| *step).collect();
            assert_eq!(steps, (0..500).collect::<Vec<u32>>());
        }
    }

    #[test]
    fn a_post_never_blocks_the_posting_thread() {
        seat::take();
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = ran.clone();
        seat::enter(move |ui| {
            let poster = ui.poster();
            let posting = std::thread::spawn(move || {
                for _ in 0..1000 {
                    let counted = counted.clone();
                    poster.post(move |_| {
                        counted.fetch_add(1, Ordering::SeqCst);
                    });
                }
            });
            posting.join().unwrap();
        });
        assert_eq!(ran.load(Ordering::SeqCst), 1000);
    }

    #[test]
    fn a_post_made_before_the_thread_is_up_is_handled_when_it_comes_up() {
        let poster = Poster(Arc::new(Shared::default()));
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        poster.post(move |_| flag.store(true, Ordering::SeqCst));
        assert!(!ran.load(Ordering::SeqCst));
        seat::take_for(&poster);
        turn();
        assert!(ran.load(Ordering::SeqCst));
    }

    #[test]
    fn a_message_recorded_inside_a_job_is_handled_by_the_same_turn_not_dropped() {
        seat::take();
        seat::enter(|ui| ui.on_message(note));
        let before = seat::enter(|ui| ui.counters());
        seat::enter(|ui| {
            ui.poster().post(|ui| {
                record(other(5));
                assert!(ui.slot::<Seen>().0.is_empty());
            });
        });
        let after = seat::enter(|ui| ui.counters());
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Seen>().0)), vec![5]);
        assert_eq!(after.messages - before.messages, 1);
        assert_eq!(after.turns - before.turns, 2);
    }

    #[test]
    fn a_message_recorded_while_no_turn_runs_starts_one() {
        seat::take();
        seat::enter(|ui| ui.on_message(note));
        let before = seat::enter(|ui| ui.counters());
        record(other(9));
        let after = seat::enter(|ui| ui.counters());
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Seen>().0)), vec![9]);
        assert_eq!(after.turns - before.turns, 2);
        assert_eq!(after.messages - before.messages, 1);
    }

    #[test]
    fn the_turn_end_hooks_run_once_however_many_marks_were_set() {
        seat::take();
        seat::enter(|ui| {
            ui.at_turn_end(count);
            ui.at_turn_end(count);
            let poster = ui.poster();
            for _ in 0..3 {
                poster.post(|ui| {
                    ui.mark();
                    ui.mark();
                });
            }
        });
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
        seat::enter(|_| {});
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
    }

    fn count_and_ask_again(ui: &mut Ui) {
        ui.slot::<Count>().0 += 1;
        ui.poster().post(|ui| ui.mark());
    }

    #[test]
    fn a_turn_that_never_settles_hands_windows_a_turn_and_goes_on_from_a_timer() {
        let timers = seat::take();
        seat::enter(|ui| {
            ui.at_turn_end(count_and_ask_again);
            ui.mark();
        });
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), MOST_PASSES);
        let set: Vec<u32> = timers
            .borrow()
            .iter()
            .filter_map(|call| match call {
                TimerCall::Set(id, 0) => Some(*id),
                _ => None,
            })
            .collect();
        assert_eq!(set.len(), 2, "each stopped turn sets one timer");
        seat::timer_arrives(set[1]);
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 3 * MOST_PASSES);
    }

    #[test]
    fn an_effect_runs_with_nothing_borrowed_and_its_result_reaches_the_follow_up() {
        seat::take();
        let handled_inside = Rc::new(Cell::new(false));
        let inside = handled_inside.clone();
        seat::enter(move |ui| {
            ui.on_message(note);
            ui.effect(
                move || {
                    record(other(3));
                    let handled = leave_home().map(|mut ui| {
                        let handled = ui.slot::<Seen>().0 == vec![3];
                        come_home(ui);
                        handled
                    });
                    inside.set(handled == Some(true));
                    42u32
                },
                |ui, returned| ui.slot::<Count>().0 = returned,
            );
        });
        assert!(handled_inside.get());
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 42);
    }

    #[test]
    fn a_turn_started_inside_a_modal_effect_runs_jobs() {
        seat::take();
        let ran_inside = Rc::new(Cell::new(false));
        let inside = ran_inside.clone();
        seat::enter(move |ui| {
            let poster = ui.poster();
            ui.effect(
                move || {
                    let ran = Arc::new(AtomicBool::new(false));
                    let flag = ran.clone();
                    poster.post(move |_| flag.store(true, Ordering::SeqCst));
                    record(Message { hwnd: seat::MAILBOX, id: JOBS_WAITING, wparam: 0, lparam: 0, payload: None });
                    inside.set(ran.load(Ordering::SeqCst));
                },
                |_, ()| {},
            );
        });
        assert!(ran_inside.get());
    }

    #[test]
    fn a_slot_is_made_once_and_kept() {
        seat::take();
        seat::enter(|ui| {
            assert_eq!(ui.slot::<Count>().0, 0);
            ui.slot::<Count>().0 = 7;
            ui.slot::<Seen>().0.push(1);
        });
        seat::enter(|ui| {
            assert_eq!(ui.slot::<Count>().0, 7);
            assert_eq!(ui.slot::<Seen>().0, vec![1]);
        });
    }

    #[test]
    fn a_delay_fires_once_and_the_layer_never_starts_a_periodic_timer() {
        let calls = seat::take();
        let (kept, dropped) = seat::enter(|ui| {
            let kept = ui.after(Duration::from_millis(160), count);
            let dropped = ui.after(Duration::from_millis(2200), count);
            ui.cancel(dropped);
            (kept, dropped)
        });
        assert_eq!(
            *calls.borrow(),
            vec![TimerCall::Set(kept.0, 160), TimerCall::Set(dropped.0, 2200), TimerCall::Kill(dropped.0)]
        );
        seat::timer_arrives(dropped.0);
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 0);
        seat::timer_arrives(kept.0);
        seat::timer_arrives(kept.0);
        assert_eq!(seat::enter(|ui| ui.slot::<Count>().0), 1);
        let calls = calls.borrow();
        for call in calls.iter() {
            if let TimerCall::Set(id, _) = call {
                assert!(calls.contains(&TimerCall::Kill(*id)));
            }
        }
    }

    #[test]
    fn a_function_that_windows_lacks_is_reported_missing_not_called() {
        assert!(find_function("user32.dll", "PostMessageW").is_some());
        assert!(find_function("user32.dll", "PeebifyHasNoSuchFunction").is_none());
        assert!(find_function("peebify-has-no-such-library.dll", "PostMessageW").is_none());
    }

    #[test]
    fn stop_returns_within_its_bound_when_the_thread_is_wedged() {
        let running = seat::started();
        let (release, held) = mpsc::channel::<()>();
        let (entered, wedged) = mpsc::channel::<()>();
        running.poster().post(move |_| {
            entered.send(()).unwrap();
            let _ = held.recv();
        });
        wedged.recv_timeout(Duration::from_secs(10)).unwrap();
        let asked = Instant::now();
        assert!(!running.stop(Duration::from_millis(200)));
        assert!(asked.elapsed() >= Duration::from_millis(150));
        assert!(asked.elapsed() < Duration::from_secs(5));
        release.send(()).unwrap();
        assert!(running.stop(Duration::from_secs(10)));
        let late = Arc::new(AtomicBool::new(false));
        let flag = late.clone();
        running.poster().post(move |_| flag.store(true, Ordering::SeqCst));
        assert!(lock(&running.poster.0.jobs).is_empty());
        assert!(!late.load(Ordering::SeqCst));
    }

    unsafe extern "system" fn collect(hwnd: HWND, found: LPARAM) -> BOOL {
        unsafe { (*(found.0 as *mut Vec<isize>)).push(hwnd.0 as isize) };
        BOOL(1)
    }

    #[test]
    fn the_mailbox_is_not_found_by_enum_windows() {
        let running = seat::started();
        let mailbox = running.poster.0.mailbox.load(Ordering::SeqCst);
        assert!(unsafe { IsWindow(Some(HWND(mailbox as _))) }.as_bool());
        let mut found: Vec<isize> = Vec::new();
        unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut Vec<isize> as isize)) }.unwrap();
        assert!(!found.is_empty());
        assert!(!found.contains(&mailbox));
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn ten_thousand_posts_from_four_threads_all_arrive() {
        let running = seat::started();
        let arrived = Arc::new(AtomicUsize::new(0));
        let posting: Vec<_> = (0..4)
            .map(|_| {
                let (poster, arrived) = (running.poster().clone(), arrived.clone());
                std::thread::spawn(move || {
                    for _ in 0..2500 {
                        let arrived = arrived.clone();
                        poster.post(move |_| {
                            arrived.fetch_add(1, Ordering::SeqCst);
                        });
                    }
                })
            })
            .collect();
        for thread in posting {
            thread.join().unwrap();
        }
        seat::ask(&running, |_| ());
        assert_eq!(arrived.load(Ordering::SeqCst), 10_000);
        assert!(running.stop(Duration::from_secs(10)));
    }
}
