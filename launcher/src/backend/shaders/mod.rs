// ------------ Shader Pre-compilation ------------
// Compiles each game's shaders into the GPU driver's cache before the game needs them.
// The service runs one job at a time from the queue and answers updates, launches, settings and the UI.

pub(crate) mod amd;
pub(crate) mod cache;
pub(crate) mod cloud;
pub(crate) mod compile;
pub(crate) mod d3dscache;
pub(crate) mod gpu;
pub(crate) mod jobs;
pub(crate) mod library;
pub(crate) mod plan;
pub(crate) mod recorder;
pub(crate) mod share;
pub(crate) mod status;
pub(crate) mod unity;
pub(crate) mod verdict;
pub(crate) mod warm;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::shaders::amd::{crash_code, CAREFUL_FILE};
use crate::backend::shaders::cache::{profile_api, Listing};
use crate::backend::shaders::compile::shown;
use crate::backend::shaders::d3dscache::When;
use crate::backend::shaders::gpu::Gpu;
use crate::backend::shaders::jobs::{
    finished_entry, ids_arg, keeps_item, leaves_queue, load_queue, takeover, Conditions, ExeWatch, Item, Kind, Launch,
    Outcome, Queue, Ran, Source, Takeover, Trigger, Wait, QUEUE_FILE,
};
use crate::backend::shaders::library::{Library, RECORDING_FILE};
use crate::backend::shaders::share::Arrived;
use crate::backend::shaders::status::{
    after_scan, background_mode, cleared_state, forget_failure, game_changed, game_dir, game_enabled, game_path,
    load_state, precompile_on, shader_game_arg, update_state, Background, Unsupported, CRASHED_FILE, FAILED_FILE,
    PLAN_FILE, WARMED_FILE,
};
use crate::backend::shaders::verdict::put_off_note;
use crate::backend::shaders::warm::{Overall, ADAPTER_CHANGED};
use crate::backend::system::host::{self, App};
use crate::backend::system::window;
use crate::backend::{err_response, ok_response, ok_with};

const EVENT: &str = "shader-progress";
pub(super) const IDLE_START: Duration = Duration::from_secs(180);
pub(super) const QUICK_LIMIT_SECS: f64 = 60.0;
const STALL_AFTER: Duration = Duration::from_secs(60);
const IDLE_WAIT_STEPS: usize = 100;
const IDLE_WAIT_STEP: Duration = Duration::from_millis(50);
const EMIT_EVERY: Duration = Duration::from_millis(250);
const EMIT_EVERY_HIDDEN: Duration = Duration::from_secs(1);
const STARTUP_DELAY: Duration = Duration::from_secs(45);
const RECHECK_EVERY: Duration = Duration::from_secs(30);
const RESTING_RECHECK: Duration = Duration::from_secs(10 * 60);

// ------------ The Service ------------
// One job at a time, in queue order. A launch takes over or restarts its own game's compile at full speed, stopping
// another game's, and waits with progress on Play. A compile that hasn't moved for a minute, unsuspended, has stalled.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    #[default]
    Scanning,
    Compiling,
    Finishing,
    Handing,
}

impl Phase {
    // Returns the phase name the Shaders page reads.
    fn as_str(self) -> &'static str {
        match self {
            Phase::Scanning => "scanning",
            Phase::Compiling => "compiling",
            Phase::Finishing => "finishing",
            Phase::Handing => "handing",
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Progress {
    pub(super) phase: Phase,
    pub(super) done: usize,
    pub(super) total: usize,
    pub(super) rate: f64,
    pub(super) workers: usize,
    pub(super) threads: usize,
    pub(super) refused: usize,
}

impl Progress {
    // Returns the seconds left at the current or fallback rate, zero outside compiling and handing.
    pub(super) fn left_secs(&self, fallback_rate: Option<f64>) -> f64 {
        if !matches!(self.phase, Phase::Compiling | Phase::Handing) || self.total <= self.done {
            return 0.0;
        }
        let fallback_rate = fallback_rate.filter(|_| self.phase == Phase::Compiling);
        let rate = Some(self.rate).filter(|rate| *rate > 0.0).or(fallback_rate);
        rate.map_or(0.0, |rate| (self.total - self.done) as f64 / rate)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Suspended {
    pub(super) yielded: bool,
    pub(super) paused: bool,
    pub(super) disk: bool,
}

impl Suspended {
    // Tells whether the job is held for any reason.
    pub(super) fn any(self) -> bool {
        self.yielded || self.paused || self.disk
    }

    // Returns what the held job waits for, disk space when that is the only reason.
    pub(super) fn wait(self) -> Option<Wait> {
        match self {
            Suspended { disk: true, paused: false, .. } => Some(Wait::Disk),
            _ => self.any().then_some(Wait::Paused),
        }
    }
}

pub(super) struct Active {
    pub(super) game_id: String,
    pub(super) kind: Kind,
    pub(super) source: Source,
    pub(super) prelaunch: bool,
    pub(super) listed: bool,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) stop_event: Option<usize>,
    pub(super) process: Option<usize>,
    pub(super) suspended: Suspended,
    pub(super) requeue: bool,
    pub(super) dropped: bool,
    pub(super) job: u64,
    pub(super) held: Option<(usize, Item)>,
    pub(super) progress: Progress,
    pub(super) visible: bool,
    pub(super) started_at: Instant,
    pub(super) last_emit: Option<Instant>,
    pub(super) background_speed: bool,
    pub(super) expected: Option<f64>,
    pub(super) moved_at: Instant,
    pub(super) skipped: usize,
    pub(super) overall: Overall,
}

// Returns how long a compile has not moved once past a minute, ignoring held jobs.
fn stalled(phase: Phase, held: bool, still: Duration) -> Option<u64> {
    (phase == Phase::Compiling && !held && still >= STALL_AFTER).then(|| still.as_secs())
}

impl Active {
    // Returns how long the job has stalled, or nothing when it is moving or held.
    pub(super) fn stalled_secs(&self) -> Option<u64> {
        stalled(self.progress.phase, self.suspended.any(), self.moved_at.elapsed())
    }

    // Flags the job to stop, putting it back in the queue only when it was not dropped already.
    fn ask_to_stop(&mut self, requeue: bool) {
        self.dropped |= !requeue;
        self.requeue = requeue && !self.dropped;
        self.cancel.store(true, Ordering::Release);
    }

    // Suspends or resumes the compiler process to match the hold, telling whether there is one.
    fn hold_with(&mut self, to: Suspended, os: &mut impl FnMut(usize, bool)) -> bool {
        let Some(handle) = self.process else {
            self.suspended = Suspended::default();
            return false;
        };
        let was = std::mem::replace(&mut self.suspended, to).any();
        if was != to.any() {
            os(handle, to.any());
            self.moved_at = Instant::now();
            self.overall.hold(to.any(), self.moved_at);
        }
        true
    }

    // Suspends or resumes the job's compiler process to match the hold.
    pub(super) fn hold(&mut self, to: Suspended) -> bool {
        self.hold_with(to, &mut warm::suspend_process)
    }

    // Resumes the compiler, flags the job to stop and signals its stop event.
    fn stop_with(&mut self, requeue: bool, os: &mut impl FnMut(usize, bool), signal: impl FnOnce(usize)) {
        self.hold_with(Suspended::default(), os);
        self.ask_to_stop(requeue);
        if let Some(handle) = self.stop_event {
            signal(handle);
        }
    }

    // Stops the job, resuming its compiler first so it can end.
    pub(super) fn stop(&mut self, requeue: bool) {
        self.stop_with(requeue, &mut warm::suspend_process, warm::set_event);
    }

    // Tells whether this background compile runs slowly enough that a launch would restart it.
    pub(super) fn slow(&self) -> bool {
        self.kind == Kind::Compile
            && !self.prelaunch
            && !self.cancel.load(Ordering::Acquire)
            && takeover(self.progress.phase, false, self.background_speed, false, None) == Takeover::Restart
    }
}

#[derive(Default)]
pub(super) struct Inner {
    pub(super) queue: Queue,
    pub(super) active: Option<Active>,
    pub(super) asked: HashMap<String, Option<u64>>,
    pub(super) launching: HashMap<String, Launch>,
    pub(super) exiting: HashMap<String, u32>,
    pub(super) warms: HashSet<u32>,
    pub(super) exit_growth: HashMap<String, u64>,
    pub(super) launch_listing: HashMap<String, Arc<Listing>>,
    pub(super) recording: HashSet<String>,
    pub(super) last_queue: String,
    pub(super) last_saved: String,
    switches: Option<Switches>,
}

pub struct ShaderService {
    pub(super) app: App,
    gpu: Mutex<gpu::Follower>,
    pub(super) inner: Mutex<Inner>,
    pub(super) queue_file: PathBuf,
    pub(super) exe_watch: Mutex<ExeWatch>,
    pub(super) emit_turn: Mutex<()>,
    pub(super) wake: tokio::sync::Notify,
    pub(super) job: tokio::sync::Mutex<()>,
}

impl ShaderService {
    // Creates the service with its saved queue loaded.
    pub fn new(app: App, user_data: &Path) -> Arc<Self> {
        let queue_file = user_data.join("shaders").join(QUEUE_FILE);
        Arc::new(Self {
            app,
            gpu: Mutex::new(gpu::Follower::default()),
            inner: Mutex::new(Inner { queue: load_queue(&queue_file), ..Inner::default() }),
            queue_file,
            exe_watch: Mutex::new(ExeWatch::default()),
            emit_turn: Mutex::new(()),
            wake: tokio::sync::Notify::new(),
            job: tokio::sync::Mutex::new(()),
        })
    }

    // Starts the job loop and, after a delay, rechecks every game.
    pub fn start(self: &Arc<Self>) {
        cloud::start(self.app.clone());
        let looped = Arc::clone(self);
        host::spawn(async move {
            recorder::unregister_layers();
            while looped.app.try_backend().is_none() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let switches = looped.switches();
            looped.inner.lock().switches = Some(switches);
            looped.adopt_leftovers().await;
            looped.fold_at_start().await;
            recorder::adopt_leftover(&looped.app);
            let (mut driver, mut first, mut was_resting) = (None, true, false);
            loop {
                driver = looped.watch_driver(driver).await;
                match looped.run_queued().await {
                    Some(conditions) => looped.emit_queue_with(conditions),
                    None if first => looped.emit_queue(),
                    None => {}
                }
                first = false;
                let resting = looped.resting();
                if resting && !was_resting {
                    looped.trim_statics();
                }
                was_resting = resting;
                let wait = if resting { RESTING_RECHECK } else { RECHECK_EVERY };
                let _ = tokio::time::timeout(wait, looped.wake.notified()).await;
            }
        });
        let starter = Arc::clone(self);
        host::spawn(async move {
            tokio::time::sleep(STARTUP_DELAY).await;
            starter.recheck(game_profiles::shader_game_ids().map(String::from).collect());
        });
    }

    // Returns the followed graphics card, possibly from the cached reading.
    pub(in crate::backend) fn gpu(&self) -> Option<Gpu> {
        self.gpu.lock().get(false)
    }

    // Returns the followed graphics card, read again now.
    pub(super) fn gpu_now(&self) -> Option<Gpu> {
        self.gpu.lock().get(true)
    }

    // Tells whether the followed graphics card is missing.
    pub(super) fn gpu_missing(&self) -> bool {
        self.gpu.lock().missing()
    }

    // Tells whether the driver changed since a compile, true when no card is found.
    pub(super) fn driver_moved(&self, compiled_for: &Gpu) -> bool {
        match self.gpu_now() {
            Some(now) => !now.driver_id.is_empty() && now.driver_id != compiled_for.driver_id,
            None => true,
        }
    }

    // Runs work on a blocking thread with the service and returns its result.
    pub(super) async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&ShaderService) -> T + Send + 'static,
    ) -> Option<T> {
        let service = Arc::clone(self);
        host::spawn_blocking(move || work(&service)).await.ok()
    }

    // Tells whether the game is installed.
    pub(super) fn installed(&self, game_id: &str) -> bool {
        game_path(&self.app, game_id).is_some()
    }

    // Tells whether the game's shaders can be pre-compiled, or why not.
    pub(super) fn support(&self, game_id: &str) -> Result<(), Unsupported> {
        self.support_of(game_id).verdict
    }

    // Tells whether pre-compiling is on for the game and the game supports it.
    pub(super) fn can_compile(&self, game_id: &str) -> bool {
        game_enabled(&self.app, game_id) && self.support(game_id).is_ok()
    }

    // Tells whether the game has shaders waiting to be compiled.
    pub(super) fn has_work(&self, game_id: &str) -> bool {
        self.judge(game_id).wants_compile()
    }

    // Tells whether a download or other launcher job is holding the game.
    pub(super) fn busy(&self, game_id: &str) -> bool {
        self.app.backend().engine.queue.launch_blocker(game_id).is_some()
    }

    // Returns why a queued item cannot start now, or nothing when it can.
    pub(super) fn blocked(&self, game_id: &str, kind: Option<Kind>, card_missing: bool) -> Option<Wait> {
        let enabled = precompile_on(&self.app) && game_enabled(&self.app, game_id);
        blocked_by(enabled, self.busy(game_id), card_missing, kind)
    }

    // Tells whether nothing is queued, running or launching and no game is open.
    fn resting(&self) -> bool {
        let inner = self.inner.lock();
        let idle = inner.queue.is_empty() && inner.active.is_none() && inner.launching.is_empty();
        drop(inner);
        idle && !self.app.backend().game.is_any_game_active()
    }

    // Frees the cached listings and counts once the service is resting.
    fn trim_statics(&self) {
        share::trim_held();
        d3dscache::trim_folders();
        library::trim_counts();
        verdict::trim_counts();
        cache::trim_listings();
    }

    // Takes the next startable item from the queue and makes it the active job.
    fn start_next(&self, conditions: &Conditions) -> Option<(String, Arc<AtomicBool>)> {
        let card_missing = self.gpu_missing();
        let mut inner = self.inner.lock();
        if inner.active.is_some() || !inner.launching.is_empty() {
            return None;
        }
        let blocked = |id: &str| self.blocked(id, inner.queue.get(id).map(|item| item.kind), card_missing);
        let id = inner.queue.next(conditions, blocked)?;
        let item = inner.queue.begin(&id)?;
        let cancel = Arc::new(AtomicBool::new(false));
        inner.active = Some(Active {
            game_id: id.clone(),
            kind: item.kind,
            source: item.source,
            prelaunch: false,
            listed: true,
            cancel: Arc::clone(&cancel),
            stop_event: None,
            process: None,
            suspended: Suspended::default(),
            requeue: false,
            dropped: false,
            job: item.job,
            held: None,
            progress: Progress::default(),
            visible: false,
            started_at: Instant::now(),
            last_emit: None,
            background_speed: false,
            expected: None,
            moved_at: Instant::now(),
            skipped: 0,
            overall: Overall::default(),
        });
        Some((id, cancel))
    }

    // Runs queued jobs one by one, returning the conditions when the next one must wait.
    async fn run_queued(self: &Arc<Self>) -> Option<Conditions> {
        loop {
            let job = self.job.lock().await;
            if !precompile_on(&self.app) || self.inner.lock().queue.is_empty() {
                return None;
            }
            let conditions = self.conditions();
            let Some((game_id, cancel)) = self.start_next(&conditions) else {
                return Some(conditions);
            };
            self.clear_asked(Some(&game_id));
            let id = game_id.clone();
            self.blocking(move |service| {
                service.begin_careful(&id);
                service.note_auto_start(&id);
            })
            .await;
            self.execute(&game_id, cancel, false).await;
            drop(job);
        }
    }

    // Stops the running job, or only the given game's, telling whether one was stopped.
    pub(super) fn stop_active(&self, game_id: Option<&str>, requeue: bool) -> bool {
        let mut inner = self.inner.lock();
        let Some(active) = inner.active.as_mut() else {
            return false;
        };
        if game_id.is_some_and(|id| id != active.game_id) {
            return false;
        }
        active.stop(requeue);
        true
    }

    // ------------ Launcher Hooks ------------
    // Updates, repairs, moves, launches, stops, uninstalls, settings and closing: stale plans are made again, a
    // recorded game reports when it stops, and uninstalling removes the game's whole shader folder.

    // Fingerprints an updated game again and queues its scan and compile in the background.
    pub fn on_game_updated(&self, game_id: &str) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            let service = service(&app);
            let print = service.fingerprint(&id).await.map(|(print, _)| print);
            let mut changed = false;
            let _ = update_state(&game_dir(&app, &id), |state| {
                changed = game_changed(&state.print, print.as_deref());
                forget_failure(state, changed);
            });
            service.fold(&id, When::Start).await;
            service.background_trigger(&id, Trigger::Updated(changed)).await;
            service.scan_trigger(&id).await;
            recorder::after_update(&app, &id).await;
        });
    }

    // Turns recording off for an uninstalled game and removes its shader folder once its job has stopped.
    pub async fn on_game_uninstalled(&self, game_id: &str) {
        if game_profiles::shader_profile(game_profiles::profile(game_id)).is_none() {
            return;
        }
        recorder::forget_opt_in(&self.app, game_id);
        self.forget(game_id);
        if !self.wait_until_idle(game_id).await {
            log::warn!("shaders: {game_id}'s job was still stopping, so its shader folder is kept");
            return;
        }
        let dir = game_dir(&self.app, game_id);
        if !dir.is_dir() {
            return;
        }
        self.clear_d3dscache(game_id, &dir).await;
        match remove_game_folder(game_id, &dir) {
            Ok(()) => log::info!("shaders: {game_id} was uninstalled, so its shader folder was removed"),
            Err(e) => log::warn!("shaders: {game_id} was uninstalled, but its shader folder couldn't be removed: {e}"),
        }
        self.emit_idle(game_id);
        self.refresh_stale();
    }

    // Notes a launch and stops a running background job to resume after the game closes.
    pub fn on_game_started(&self, game_id: &str, pid: Option<u32>) {
        self.note_launched(game_id, pid);
        let running = self.inner.lock().active.as_ref().is_some_and(|a| !a.prelaunch);
        if running && self.stop_active(None, true) {
            log::info!("shaders: a game started, so the running job stops and resumes after it closes");
        }
        self.emit_queue();
    }

    // Saves the queue, stops recorder helpers still waiting for a game and resumes a held compiler as Peebify closes.
    pub fn on_exit(&self) {
        self.save_queue();
        recorder::quit(&self.app);
        d3dscache::quit();
        if let Some(active) = self.inner.lock().active.as_mut() {
            active.hold(Suspended::default());
        }
    }

    // Reports a recorded session, keeps the game's caches and checks what to queue next.
    pub fn on_game_stopped(&self, game_id: &str) {
        d3dscache::game_stopped();
        let recorder_on = recorder::enabled(&self.app, game_id);
        if recorder_on {
            cloud::after_session();
        }
        let recorded = self.inner.lock().recording.remove(game_id);
        if recorded {
            recorder::report_after_session(&self.app, game_id);
        }
        recorder::traversal_after_session(&self.app, game_id);
        self.learn_game_key(game_id);
        self.keep_after_session(game_id);
        self.recheck_caches();
        self.after_session(game_id, recorder_on);
        self.changed();
    }

    // Marks whether the game is being recorded and packs its shaders for the recorder.
    pub(super) async fn note_recording(&self, game_id: &str) {
        let on = recorder::enabled(&self.app, game_id);
        {
            let mut inner = self.inner.lock();
            if on {
                inner.recording.insert(game_id.to_string());
            } else {
                inner.recording.remove(game_id);
            }
        }
        if on {
            let dir = game_dir(&self.app, game_id);
            let _ = host::spawn_blocking(move || Library::pack_shaders(&dir, RECORDING_FILE)).await;
        }
    }

    // Applies changed settings, dropping or stopping jobs now turned off and planning newly enabled games.
    pub fn settings_changed(&self) {
        let now = self.switches();
        let before = self.inner.lock().switches.replace(now.clone());
        let turned_on = before.as_ref().map_or_else(Vec::new, |before| switched_on(before, &now));
        let scans = before.as_ref().map_or_else(Vec::new, |before| newly_on(before, &now));
        let master = precompile_on(&self.app);
        let mode = background_mode(&self.app);
        let idle = |kind: Kind| mode == Background::Idle || kind == Kind::Scan;
        let asked: Vec<(String, bool)> =
            self.inner.lock().asked.iter().map(|(id, held)| (id.clone(), held.is_some())).collect();
        for (id, held) in asked {
            if !game_enabled(&self.app, &id) || mode == Background::Off || (mode == Background::Idle && !held) {
                self.clear_asked(Some(&id));
            }
        }
        let (dropped, stop) = {
            let mut inner = self.inner.lock();
            let started = inner.queue.started();
            let dropped = inner.queue.drop_waiting(|item| {
                let background = item.source == Source::Background;
                leaves_queue(background, master, game_enabled(&self.app, &item.game_id), idle(item.kind), started)
            });
            let stop = inner.active.as_ref().is_some_and(|a| {
                let background = a.source == Source::Background && !a.prelaunch;
                leaves_queue(background, master, game_enabled(&self.app, &a.game_id), idle(a.kind), started)
            });
            (dropped, stop)
        };
        for id in &dropped {
            self.emit_idle(id);
        }
        if stop {
            self.stop_active(None, false);
        }
        cloud::settings_changed(&self.app);
        self.sweep_kept();
        self.changed();
        for id in scans.into_iter().filter(|id| !turned_on.contains(id)) {
            let app = self.app.clone();
            host::spawn(async move { service(&app).scan_trigger(&id).await });
        }
        if !turned_on.is_empty() {
            log::info!("shaders: pre-compiling was turned on for {}, so they are planned again", turned_on.join(", "));
            self.recheck(turned_on);
        }
        self.refresh_stale();
    }

    // Reads which games have pre-compiling on and the background mode for each.
    fn switches(&self) -> Switches {
        let games = game_profiles::shader_game_ids().filter(|id| game_enabled(&self.app, id));
        let mode = background_mode(&self.app);
        Switches { master: precompile_on(&self.app), games: games.map(|id| (id.to_string(), mode)).collect() }
    }

    // ------------ Triggers ------------
    // A new graphics driver and newly shared shaders go to verdict.rs as background triggers; the loop checks
    // the driver every pass, as it installs without a restart, and forgets cache figures and prompts on a change.

    // Plans every game again when the graphics driver changes, returning the driver now seen.
    async fn watch_driver(self: &Arc<Self>, last: Option<String>) -> Option<String> {
        let gpu = self.gpu();
        let now = gpu.as_ref().map(|gpu| gpu.driver_id.clone()).filter(|id| !id.is_empty());
        if driver_changed(last.as_deref(), now.as_deref()) {
            let version = gpu.as_ref().map_or("", |gpu| gpu.driver_version.as_str());
            log::info!("shaders: the graphics driver changed to {version}, so every game is planned again for it");
            cache::forget_cache_used();
            gpu::forget_cache_limit();
            self.clear_asked(None);
            self.sweep_kept();
            for id in game_profiles::shader_game_ids() {
                self.background_trigger(id, Trigger::Driver).await;
            }
        }
        now.or(last)
    }

    // Queues the game when newly shared shaders arrived for the API it runs.
    pub(super) fn shared_arrived(&self, game_id: &str, arrived: Arrived) {
        let api = profile_api(&self.app, game_id, game_profiles::profile(game_id));
        if arrived.fresh(&api) > 0 {
            self.after_shared(game_id);
        }
    }

    // ------------ Running A Job ------------
    // Runs the active item's scan or compile, once more when the card was found again, and binds its compiler.

    // Runs the active job, records how it ended, queues follow-ups and tells the page.
    pub(super) async fn execute(self: &Arc<Self>, game_id: &str, cancel: Arc<AtomicBool>, quick: bool) -> Outcome {
        let kind = self.inner.lock().active.as_ref().map_or(Kind::Compile, |a| a.kind);
        let careful = self.inner.lock().queue.get(game_id).is_some_and(|item| item.running && item.careful);
        let before = self.scan_view(game_id, kind).await;
        self.emit_active(true);
        self.emit_queue();
        let started = Instant::now();
        let outcome = match kind {
            Kind::Compile => match self.compile_job(game_id, &cancel, quick, careful).await {
                outcome if compile_again(&outcome, cancel.load(Ordering::Acquire)) => {
                    log::info!("shaders: {game_id}: Peebify looks for the graphics card again and compiles once more");
                    self.compile_job(game_id, &cancel, quick, careful).await
                }
                outcome => outcome,
            },
            Kind::Scan => self.scan(game_id, &cancel).await,
        };
        let secs = started.elapsed().as_secs_f64();
        let (requeue, dropped, listed, job, mut ran, held) = {
            let mut inner = self.inner.lock();
            let active = inner.active.take();
            (
                active.as_ref().is_some_and(|a| a.requeue),
                active.as_ref().is_some_and(|a| a.dropped),
                active.as_ref().is_some_and(|a| a.listed),
                active.as_ref().map_or(0, |a| a.job),
                ran_of(active.as_ref(), kind, secs),
                active.and_then(|a| a.held),
            )
        };
        if matches!(outcome, Outcome::Done) && !careful {
            let last = load_state(&game_dir(&self.app, game_id)).last.unwrap_or_default();
            (ran.refused, ran.skipped) = (last.refused, last.unbuilt + last.crashed + last.hung);
        }
        if matches!(outcome, Outcome::Nothing) && kind == Kind::Compile {
            let counts = self.judge(game_id).counts;
            (ran.refused, ran.done) = (counts.refused.unwrap_or(0), counts.compiled);
        }
        if kind == Kind::Compile {
            let background = ran.source == Source::Background && !ran.prelaunch;
            let failed = matches!(outcome, Outcome::Failed(_));
            let clears = matches!(outcome, Outcome::Done | Outcome::Nothing) || !background;
            let ended = !matches!(outcome, Outcome::Stopped | Outcome::Deferred);
            let crashed = matches!(&outcome, Outcome::Failed(failure) if crash_code(failure.code));
            let id = game_id.to_string();
            self.blocking(move |service| {
                service.note_compiled(&id, failed, clears);
                service.note_careful(&id, careful, ended, crashed);
            })
            .await;
        }
        let phase = match &outcome {
            Outcome::Done | Outcome::Nothing | Outcome::Scanned(_) => "done",
            Outcome::Deferred | Outcome::Stopped => "stopped",
            Outcome::Unsupported(_) => "idle",
            Outcome::Failed(_) => "error",
        };
        match &outcome {
            Outcome::Done => log::info!("shaders: compiled {game_id} in {secs:.1}s"),
            Outcome::Nothing => log::info!("shaders: {game_id} has nothing new to compile"),
            Outcome::Deferred => {}
            Outcome::Stopped => log::info!("shaders: the {} of {game_id} stopped", kind.as_str()),
            Outcome::Unsupported(u) => log::debug!("shaders: {game_id} can't be compiled ({})", u.code()),
            Outcome::Failed(e) => {
                log::warn!("shaders: the {} of {game_id} failed ({}): {e}", kind.as_str(), e.code.as_str())
            }
            Outcome::Scanned(found) => log::info!(
                "shaders: scanned {game_id}: {} shaders in {} of {} files ({} unreadable)",
                found.blobs,
                found.with_shaders,
                found.files,
                found.unreadable
            ),
        }
        let _ = self.app.emit(
            EVENT,
            json!({
                "gameId": game_id,
                "kind": kind.as_str(),
                "phase": phase,
                "prelaunch": ran.prelaunch,
            }),
        );
        let keep = listed && keeps_item(requeue, &outcome);
        let entry = if keep { None } else { finished_entry(game_id, &outcome, &ran, listed) };
        if listed {
            self.inner.lock().queue.finish(game_id, job, keep, dropped, entry);
        } else if let Some(entry) = entry {
            self.inner.lock().queue.record(entry);
        }
        if !listed && (requeue || matches!(outcome, Outcome::Deferred)) {
            let note = match held {
                Some((at, item)) => {
                    self.inner.lock().queue.restore(at, item);
                    "so it is put back in its queue place"
                }
                None => {
                    let put = self.background_trigger(game_id, Trigger::Interrupted).await;
                    put_off_note(put, background_mode(&self.app))
                }
            };
            if matches!(outcome, Outcome::Deferred) {
                log::info!("shaders: {game_id}'s compile is too long to wait for, {note}");
            }
        }
        let after = self.scan_view(game_id, kind).await;
        if let Some(trigger) = before.zip(after).and_then(|(before, after)| after_scan(&outcome, before, after)) {
            self.background_trigger(game_id, trigger).await;
        }
        self.changed();
        outcome
    }

    // Runs a compile, careful or normal, and keeps the cache aside when it worked.
    async fn compile_job(
        self: &Arc<Self>,
        game_id: &str,
        cancel: &Arc<AtomicBool>,
        quick: bool,
        careful: bool,
    ) -> Outcome {
        self.put_back(game_id).await;
        let outcome = match careful {
            true => self.careful(game_id, cancel).await,
            false => self.compile(game_id, cancel, quick).await,
        };
        if matches!(outcome, Outcome::Done | Outcome::Nothing) {
            self.keep_aside(game_id).await;
        }
        outcome
    }

    // Tells whether the running job is a background one with no user compile started.
    pub(super) fn is_background(&self) -> bool {
        let inner = self.inner.lock();
        inner.active.as_ref().is_some_and(|a| a.source == Source::Background && !a.prelaunch) && !inner.queue.started()
    }

    // Updates the job's skipped count and tells the page when it changed.
    pub(super) fn note_skipped(&self, skipped: usize) {
        let changed = {
            let mut inner = self.inner.lock();
            match inner.active.as_mut().filter(|active| active.skipped != skipped) {
                Some(active) => {
                    active.skipped = skipped;
                    true
                }
                None => false,
            }
        };
        if changed {
            self.emit_active(false);
        }
    }

    // Returns how long the running job has stalled, or nothing when it has not.
    pub(super) fn stalled_secs(&self) -> Option<u64> {
        self.inner.lock().active.as_ref().and_then(Active::stalled_secs)
    }

    // Tells whether the running job was asked to stop.
    pub(super) fn cancel_requested(&self) -> bool {
        self.inner.lock().active.as_ref().is_some_and(|a| a.cancel.load(Ordering::Acquire))
    }

    // Binds the compiler process to the running job, resuming it when the process goes.
    pub(super) fn bind_process(&self, handle: Option<usize>) {
        let resumed = {
            let mut inner = self.inner.lock();
            let Some(active) = inner.active.as_mut() else {
                return;
            };
            let held = active.suspended.any();
            if handle.is_none() {
                active.hold(Suspended::default());
            } else {
                active.moved_at = Instant::now();
            }
            active.process = handle;
            held && handle.is_none()
        };
        if resumed {
            self.emit_queue();
        }
    }

    // Binds the compiler's stop event, signalling it at once when a stop was already asked.
    pub(super) fn bind_stop(&self, handle: Option<usize>) {
        let mut inner = self.inner.lock();
        if let Some(active) = inner.active.as_mut() {
            active.stop_event = handle;
            if let Some(handle) = handle.filter(|_| active.cancel.load(Ordering::Acquire)) {
                warm::set_event(handle);
            }
        }
    }

    // ------------ Progress Events ------------
    // What a running job tells the page: its phase and progress, the finishing note on Play, and waiting for its end; a
    // hand-over with no job of its game (after the game closed or at start) tells it on its own, time left from MB/s.

    // Reports the job's phase, count and rate.
    pub(super) fn progress(&self, phase: Phase, done: usize, total: usize, rate: f64) {
        self.report(Progress { phase, done, total, rate, ..Progress::default() });
    }

    // Updates the running job's progress and tells the page, staying quiet while it finishes before Play.
    pub(super) fn report(&self, mut progress: Progress) {
        let quiet = {
            let mut inner = self.inner.lock();
            let Some(active) = inner.active.as_mut() else {
                return;
            };
            let quiet = progress.phase == Phase::Finishing && active.prelaunch;
            if (progress.phase, progress.done) != (active.progress.phase, active.progress.done) {
                active.moved_at = Instant::now();
            }
            if progress.phase == Phase::Compiling {
                progress.rate = active.overall.note(progress.done, progress.rate, Instant::now());
            }
            active.progress = progress;
            quiet
        };
        if !quiet {
            self.emit_active(false);
        }
    }

    // Shows the finishing note for a game waiting on Play, telling whether there was one to show.
    pub(super) fn show_finishing(&self, game_id: &str) -> bool {
        let waiting_alone = {
            let mut inner = self.inner.lock();
            let launching = inner.launching.contains_key(game_id);
            match inner.active.as_mut().filter(|a| a.game_id == game_id) {
                Some(active) if active.prelaunch => {
                    active.progress.phase = Phase::Finishing;
                    active.visible = true;
                    false
                }
                None if launching => true,
                _ => return false,
            }
        };
        if waiting_alone {
            let _ = self.app.emit(EVENT, finishing_json(game_id));
        } else {
            self.emit_active(true);
        }
        true
    }

    // Sends the running job's progress to the page, throttled unless forced.
    pub(super) fn emit_active(&self, force: bool) {
        let payload = {
            let mut inner = self.inner.lock();
            let Some(active) = inner.active.as_mut() else {
                return;
            };
            if active.prelaunch {
                active.visible = shown(active.visible, active.started_at.elapsed().as_secs_f64(), false);
                if !active.visible {
                    return;
                }
            }
            let every = if window::is_backgrounded() { EMIT_EVERY_HIDDEN } else { EMIT_EVERY };
            if !force && active.last_emit.is_some_and(|t| t.elapsed() < every) {
                return;
            }
            active.last_emit = Some(Instant::now());
            progress_json(active)
        };
        let _ = self.app.emit(EVENT, payload);
    }

    // Tells the page the game has no job.
    pub(super) fn emit_idle(&self, game_id: &str) {
        let _ = self.app.emit(EVENT, json!({ "gameId": game_id, "phase": "idle" }));
    }

    // Tells the page about a hand-over for a game with no job, false when a job is running.
    pub(super) fn emit_handing(&self, game_id: &str, done: usize, total: usize, rate: f64) -> bool {
        if self.inner.lock().active.as_ref().is_some_and(|a| a.game_id == game_id) {
            return false;
        }
        let progress = Progress { phase: Phase::Handing, done, total, rate, ..Progress::default() };
        let _ = self.app.emit(EVENT, handing_json(game_id, &progress));
        true
    }

    // Returns the game's job progress for the page, or null when it has no job running.
    pub(super) fn job_json(&self, game_id: &str) -> Value {
        let inner = self.inner.lock();
        match inner.active.as_ref() {
            Some(active) if active.game_id == game_id => progress_json(active),
            _ => Value::Null,
        }
    }

    // Waits up to five seconds for the game's job to end, telling whether it did.
    pub(super) async fn wait_until_idle(&self, game_id: &str) -> bool {
        for _ in 0..IDLE_WAIT_STEPS {
            if !self.inner.lock().active.as_ref().is_some_and(|a| a.game_id == game_id) {
                return true;
            }
            tokio::time::sleep(IDLE_WAIT_STEP).await;
        }
        false
    }
}

// Tells whether a missing graphics card holds the item, which scans do not need.
fn waits_for_card(card_missing: bool, kind: Option<Kind>) -> bool {
    card_missing && kind != Some(Kind::Scan)
}

// Returns why an item must wait, checking switches, then a busy game, then the card.
fn blocked_by(enabled: bool, busy: bool, card_missing: bool, kind: Option<Kind>) -> Option<Wait> {
    if !enabled {
        Some(Wait::Disabled)
    } else if busy {
        Some(Wait::Busy)
    } else if waits_for_card(card_missing, kind) {
        Some(Wait::NoCard)
    } else {
        None
    }
}

// Tells whether a compile should run once more because the graphics card changed under it.
fn compile_again(outcome: &Outcome, cancelled: bool) -> bool {
    !cancelled && matches!(outcome, Outcome::Failed(failure) if failure.detail == ADAPTER_CHANGED)
}

// Builds the record of a finished job from its source and progress.
fn ran_of(active: Option<&Active>, kind: Kind, secs: f64) -> Ran {
    let (source, prelaunch, progress) = match active {
        Some(active) => (active.source, active.prelaunch, active.progress.clone()),
        None => (Source::Now, false, Progress::default()),
    };
    let (done, total) = match progress.phase {
        Phase::Scanning => (0, 0),
        _ => (progress.done, progress.total),
    };
    Ran { kind, source, prelaunch, done, total, refused: 0, skipped: 0, secs }
}

// Tells whether a known driver id changed to a different known one.
fn driver_changed(before: Option<&str>, now: Option<&str>) -> bool {
    matches!((before, now), (Some(before), Some(now)) if before != now)
}

// Deletes a game's shader folder after clearing what it kept aside.
fn remove_game_folder(game_id: &str, dir: &Path) -> std::io::Result<()> {
    amd::clear_kept(game_id, dir);
    verdict::forget_counts(dir);
    std::fs::remove_dir_all(dir)
}

#[derive(Clone)]
struct Switches {
    master: bool,
    games: Vec<(String, Background)>,
}

// Returns the games that newly got pre-compiling on and need a scan.
fn newly_on(before: &Switches, now: &Switches) -> Vec<String> {
    let new = |id: &str| !before.master || !before.games.iter().any(|(old, _)| old == id);
    now.games.iter().filter(|(id, _)| now.master && new(id)).map(|(id, _)| id.clone()).collect()
}

// Returns the games whose background compiling was just turned on or widened to idle.
fn switched_on(before: &Switches, now: &Switches) -> Vec<String> {
    let was = |id: &str| before.games.iter().find(|(old, _)| old == id).map(|(_, mode)| *mode);
    let on = |(id, mode): &&(String, Background)| match (was(id), *mode) {
        (_, Background::Off) => false,
        (None | Some(Background::Off), _) | (Some(Background::Ask), Background::Idle) => true,
        _ => false,
    };
    now.games.iter().filter(on).map(|(id, _)| id.clone()).collect()
}

// Builds the finishing event for a launch waiting with no job of its own.
fn finishing_json(game_id: &str) -> Value {
    json!({
        "gameId": game_id,
        "kind": Kind::Compile.as_str(),
        "phase": Phase::Finishing.as_str(),
        "done": 0,
        "total": 0,
        "rate": 0.0,
        "eta": 0.0,
        "prelaunch": true,
    })
}

// Returns the rate to show, none while handing.
fn shown_rate(p: &Progress) -> f64 {
    if p.phase == Phase::Handing { 0.0 } else { p.rate }
}

// Builds the hand-over event for a game with no job.
fn handing_json(game_id: &str, p: &Progress) -> Value {
    json!({
        "gameId": game_id,
        "kind": Kind::Compile.as_str(),
        "phase": Phase::Handing.as_str(),
        "done": p.done,
        "total": p.total,
        "rate": shown_rate(p),
        "eta": p.left_secs(None),
        "prelaunch": false,
    })
}

// Builds the running job's progress event for the page.
fn progress_json(active: &Active) -> Value {
    let p = &active.progress;
    let phase = if p.phase == Phase::Finishing && !active.prelaunch { Phase::Compiling } else { p.phase };
    let mut json = json!({
        "gameId": active.game_id,
        "kind": active.kind.as_str(),
        "phase": phase.as_str(),
        "done": p.done,
        "total": p.total,
        "rate": active.overall.recent.filter(|_| p.phase == Phase::Compiling).unwrap_or_else(|| shown_rate(p)),
        "eta": p.left_secs(None),
        "prelaunch": active.prelaunch,
        "refused": p.refused,
    });
    if p.phase == Phase::Compiling && p.workers > 0 && p.threads > 0 {
        json["workers"] = json!(p.workers);
        json["threads"] = json!(p.threads);
    }
    if let Some(secs) = active.stalled_secs() {
        json["stalledSecs"] = json!(secs);
    }
    if active.skipped > 0 {
        json["skipped"] = json!(active.skipped);
    }
    if active.kind == Kind::Compile {
        json["exeName"] = json!(game_profiles::client_process_name(game_profiles::profile(&active.game_id)));
    }
    json
}

// ------------ Shaders Page Channels ------------
// The channels the Shaders page calls for a game: compile, skip, delete the recording and clear what was kept.

// Returns the launcher's shader service.
pub(in crate::backend) fn service(app: &App) -> Arc<ShaderService> {
    Arc::clone(&app.backend().shaders)
}

// Compiles the given known games now.
pub async fn compile(app: &App, args: &[Value]) -> Result<Value, String> {
    let ids: Vec<String> =
        ids_arg(args).into_iter().filter(|id| game_profiles::shader_game_ids().any(|known| known == id)).collect();
    if ids.is_empty() {
        return Ok(err_response("Unknown game"));
    }
    Ok(match service(app).compile_now(&ids) {
        Ok(()) => ok_response(),
        Err(message) => err_response(message),
    })
}

// Skips the game's waiting compile.
pub async fn skip(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    Ok(ok_with(json!({ "skipped": service(app).skip(game_id) })))
}

// Deletes the game's shader recording once the game is closed and its job has stopped.
pub async fn delete_recording(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    if app.backend().game.is_game_active_id(game_id) {
        return Ok(err_response("Close the game before deleting its recording."));
    }
    let service = service(app);
    service.forget(game_id);
    if !service.wait_until_idle(game_id).await {
        return Ok(err_response("The compile is still stopping. Try again in a moment."));
    }
    recorder::delete_recording(&game_dir(app, game_id));
    log::info!("shaders: deleted the recording of {game_id}");
    service.emit_idle(game_id);
    service.refresh_stale();
    Ok(ok_response())
}

// Clears every compiled and kept file for the game once it is closed and idle.
pub async fn clear(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    let service = service(app);
    if service.game_running(game_id, When::Start) {
        return Ok(err_response("Close the game before clearing its compiled shaders."));
    }
    service.forget(game_id);
    if !service.wait_until_idle(game_id).await || service.warm_busy(game_id, false) {
        return Ok(err_response("The compile is still stopping. Try again in a moment."));
    }
    let dir = game_dir(app, game_id);
    service.clear_d3dscache(game_id, &dir).await;
    let _ = update_state(&dir, |state| *state = cleared_state(std::mem::take(state)).unwrap_or_default());
    for file in [WARMED_FILE, PLAN_FILE, FAILED_FILE, CRASHED_FILE, CAREFUL_FILE, unity::PSO_PENDING] {
        let _ = std::fs::remove_file(dir.join(file));
    }
    verdict::forget_counts(&dir);
    amd::clear_kept(game_id, &dir);
    let _ = std::fs::remove_dir_all(dir.join("stage"));
    warm::clear_work(&dir);
    log::info!("shaders: cleared what Peebify kept for {game_id}");
    service.emit_idle(game_id);
    service.refresh_stale();
    Ok(ok_response())
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::shaders::jobs::Code;
    use crate::backend::shaders::status::{PLAN_FILE, STATE_FILE, WARMED_FILE};

    use super::*;

    // ------------ Shader Pre-compilation Tests ------------
    // Held-back reasons and the missing card, stops, suspends and requeues, new drivers and switches turned on, the
    // uninstall's folder, and what progress events, phases, time left and stalls say.

    #[test]
    fn the_queue_holds_compiles_while_the_followed_card_is_missing() {
        assert!(waits_for_card(true, Some(Kind::Compile)));
        assert!(!waits_for_card(true, Some(Kind::Scan)), "reading the game's files needs no card");
        assert!(!waits_for_card(false, Some(Kind::Compile)));
        assert!(waits_for_card(true, None));
    }

    #[test]
    fn a_held_back_game_says_whether_it_is_turned_off_busy_or_waiting_for_its_card() {
        assert_eq!(
            blocked_by(false, true, true, Some(Kind::Compile)),
            Some(Wait::Disabled),
            "turned off is said first"
        );
        assert_eq!(blocked_by(true, true, true, Some(Kind::Compile)), Some(Wait::Busy));
        assert_eq!(blocked_by(true, false, true, Some(Kind::Compile)), Some(Wait::NoCard));
        assert_eq!(blocked_by(true, false, true, Some(Kind::Scan)), None, "reading the game's files needs no card");
        assert_eq!(blocked_by(true, false, false, Some(Kind::Compile)), None);
    }

    #[test]
    fn a_compiler_that_lost_its_graphics_card_runs_once_more_and_then_the_compile_fails() {
        let lost = Outcome::failed(Code::Device, ADAPTER_CHANGED);
        assert!(compile_again(&lost, false), "the card is looked for again and the compile runs once more");
        assert!(!compile_again(&lost, true), "a stopped compile isn't run again");
        assert!(!compile_again(&Outcome::failed(Code::CompilerCrashed, "the shader compiler closed partway"), false));
        assert!(!compile_again(&Outcome::Done, false));
    }

    #[test]
    fn a_finished_job_says_how_far_its_compile_got_but_not_how_many_files_a_scan_read() {
        let compiling = Progress { phase: Phase::Compiling, done: 300, total: 900, ..Progress::default() };
        let ran = ran_of(Some(&Active { progress: compiling, source: Source::Manual, ..active() }), Kind::Compile, 2.0);
        assert_eq!((ran.done, ran.total, ran.source, ran.prelaunch, ran.secs), (300, 900, Source::Manual, false, 2.0));
        let scanning = Progress { phase: Phase::Scanning, done: 3, total: 9, ..Progress::default() };
        let scan = ran_of(Some(&Active { progress: scanning, kind: Kind::Scan, ..active() }), Kind::Scan, 1.0);
        assert_eq!((scan.done, scan.total, scan.kind), (0, 0, Kind::Scan));
        let launch = ran_of(Some(&Active { prelaunch: true, source: Source::Now, ..active() }), Kind::Compile, 1.0);
        assert!(launch.prelaunch);
    }

    #[test]
    fn a_new_driver_is_noticed_only_when_a_known_one_is_replaced() {
        assert!(driver_changed(Some("10de:2684:0:1"), Some("10de:2684:0:2")));
        assert!(!driver_changed(Some("10de:2684:0:1"), Some("10de:2684:0:1")));
        assert!(!driver_changed(None, Some("10de:2684:0:1")), "the first look isn't a change");
        assert!(!driver_changed(Some("10de:2684:0:1"), None), "a card that wasn't found this time isn't one either");
    }

    #[test]
    fn uninstalling_removes_the_whole_shader_folder_recording_and_shared_shaders_included() {
        let dir = std::env::temp_dir().join(format!("peebify-uninstall-{}", std::process::id()));
        let shared = [crate::backend::shaders::library::SHARED_FILE, "shared-index.bin", "shared.json"];
        std::fs::create_dir_all(dir.join("stage")).unwrap();
        for file in [RECORDING_FILE, WARMED_FILE, STATE_FILE, PLAN_FILE].into_iter().chain(shared) {
            std::fs::write(dir.join(file), b"x").unwrap();
        }
        remove_game_folder("uninstall-test", &dir).unwrap();
        assert!(!dir.exists());
    }

    fn switches(games: &[(&str, Background)]) -> Switches {
        Switches { master: true, games: games.iter().map(|(id, mode)| (id.to_string(), *mode)).collect() }
    }

    #[test]
    fn a_game_turned_on_or_pre_compiling_turned_back_on_is_looked_at_for_a_scan_whatever_the_mode() {
        let one = switches(&[("bd2", Background::Off)]);
        let both = switches(&[("bd2", Background::Off), ("hsr", Background::Off)]);
        assert_eq!(newly_on(&one, &both), ["hsr"]);
        assert!(newly_on(&both, &both).is_empty());
        let master_off = Switches { master: false, ..both.clone() };
        assert_eq!(newly_on(&master_off, &both), ["bd2", "hsr"]);
        assert!(newly_on(&both, &master_off).is_empty());
    }

    #[test]
    fn turning_pre_compiling_on_again_plans_the_games_it_turned_on() {
        let both = |mode| switches(&[("bd2", mode), ("hsr", mode)]);
        let (on, off, ask) = (both(Background::Idle), both(Background::Off), both(Background::Ask));
        assert!(switched_on(&on, &off).is_empty());
        assert_eq!(switched_on(&off, &on), ["bd2", "hsr"], "on, off and on again plans them again");
        assert!(switched_on(&on, &on).is_empty(), "nothing changed");
        let one_off = switches(&[("hsr", Background::Idle)]);
        assert_eq!(switched_on(&one_off, &on), ["bd2"], "only the game turned back on");
        assert!(switched_on(&on, &one_off).is_empty());
        assert_eq!(switched_on(&ask, &on), ["bd2", "hsr"], "from asking to compiling when idle");
        assert!(switched_on(&on, &ask).is_empty(), "from compiling when idle to asking prompts for nothing");
        assert_eq!(switched_on(&off, &ask), ["bd2", "hsr"], "from off to asking");
        assert!(switched_on(&on, &switches(&[])).is_empty());
        let own = switches(&[("bd2", Background::Idle), ("hsr", Background::Ask)]);
        assert_eq!(switched_on(&ask, &own), ["bd2"], "a game's own setting turned to when idle");
        assert!(switched_on(&own, &switches(&[("bd2", Background::Off), ("hsr", Background::Ask)])).is_empty());
    }

    fn active() -> Active {
        Active {
            game_id: "bd2".into(),
            kind: Kind::Compile,
            source: Source::Background,
            prelaunch: false,
            listed: true,
            cancel: Arc::new(AtomicBool::new(false)),
            stop_event: None,
            process: None,
            suspended: Suspended::default(),
            requeue: false,
            dropped: false,
            job: 1,
            held: None,
            progress: Progress::default(),
            visible: false,
            started_at: Instant::now(),
            last_emit: None,
            background_speed: false,
            expected: None,
            moved_at: Instant::now(),
            skipped: 0,
            overall: Overall::default(),
        }
    }

    #[test]
    fn a_stop_that_removes_the_item_is_not_turned_into_a_requeue_by_a_later_one() {
        let mut dropping = active();
        dropping.ask_to_stop(false);
        dropping.ask_to_stop(true);
        assert!(!dropping.requeue && dropping.cancel.load(Ordering::Acquire));
        let mut waiting = active();
        waiting.ask_to_stop(true);
        assert!(waiting.requeue);
        waiting.ask_to_stop(false);
        assert!(!waiting.requeue, "a stop that removes the item wins");
        waiting.ask_to_stop(true);
        assert!(!waiting.requeue);
    }

    #[test]
    fn every_stop_resumes_a_suspended_compiler_before_it_signals_the_stop() {
        let calls = std::cell::RefCell::new(Vec::new());
        let mut os = |handle: usize, suspend: bool| calls.borrow_mut().push(format!("{handle} suspend {suspend}"));
        let mut paused = Active { process: Some(7), stop_event: Some(3), ..active() };
        let by_person = Suspended { paused: true, ..Suspended::default() };
        assert!(paused.hold_with(by_person, &mut os));
        assert!(paused.hold_with(Suspended { yielded: true, ..by_person }, &mut os), "already suspended");
        paused.stop_with(true, &mut os, |handle| calls.borrow_mut().push(format!("{handle} stop")));
        assert_eq!(*calls.borrow(), ["7 suspend true", "7 suspend false", "3 stop"]);
        assert_eq!(paused.suspended, Suspended::default());
        assert!(paused.requeue && paused.cancel.load(Ordering::Acquire));

        calls.borrow_mut().clear();
        let mut unbound = active();
        assert!(!unbound.hold_with(by_person, &mut os), "no compiler to suspend yet");
        assert_eq!(unbound.suspended, Suspended::default());
        unbound.stop_with(false, &mut os, |_| calls.borrow_mut().push("stop".into()));
        assert!(calls.borrow().is_empty(), "nothing to resume and no stop signal yet");
    }

    #[test]
    fn a_compile_held_for_disk_space_says_so_unless_the_person_paused_it() {
        let disk = Suspended { disk: true, ..Suspended::default() };
        assert!(disk.any());
        assert_eq!(disk.wait(), Some(Wait::Disk));
        assert_eq!(Suspended { yielded: true, ..disk }.wait(), Some(Wait::Disk), "the drive is what keeps it waiting");
        assert_eq!(Suspended { paused: true, ..disk }.wait(), Some(Wait::Paused));
        assert_eq!(Suspended { yielded: true, ..Suspended::default() }.wait(), Some(Wait::Paused));
        assert_eq!(Suspended::default().wait(), None);
    }

    #[test]
    fn progress_events_say_which_kind_of_job_they_belong_to() {
        let progress = Progress { phase: Phase::Scanning, done: 3, total: 9, ..Progress::default() };
        let scan = progress_json(&Active { kind: Kind::Scan, progress, ..active() });
        assert_eq!((scan["kind"].as_str(), scan["phase"].as_str()), (Some("scan"), Some("scanning")));
        assert_eq!(scan["eta"], 0.0);
        assert_eq!(progress_json(&active())["kind"], "compile");
    }

    #[test]
    fn a_compile_says_how_many_of_its_threads_take_items_and_a_scan_does_not() {
        let compiling =
            Progress { phase: Phase::Compiling, done: 3, total: 9, workers: 4, threads: 32, ..Progress::default() };
        let json = progress_json(&Active { progress: compiling.clone(), ..active() });
        assert_eq!((json["workers"].as_u64(), json["threads"].as_u64()), (Some(4), Some(32)));
        let scanning = Progress { phase: Phase::Scanning, ..compiling.clone() };
        assert!(progress_json(&Active { progress: scanning, ..active() }).get("workers").is_none());
        let unknown = Progress { workers: 0, threads: 0, ..compiling };
        assert!(progress_json(&Active { progress: unknown, ..active() }).get("threads").is_none());
    }

    #[test]
    fn time_left_counts_a_compile_or_hand_over_and_uses_the_fallback_speed_only_for_a_compile() {
        let compiling =
            |done, total, rate| Progress { phase: Phase::Compiling, done, total, rate, ..Progress::default() };
        assert_eq!(compiling(100, 500, 0.0).left_secs(None), 0.0, "no measured speed and no fallback");
        assert_eq!(compiling(100, 500, 0.0).left_secs(Some(400.0)), 1.0);
        assert_eq!(compiling(100, 500, 200.0).left_secs(Some(400.0)), 2.0, "a measured speed wins");
        assert_eq!(compiling(100, 500, 200.0).left_secs(None), 2.0);
        assert_eq!(compiling(500, 500, 200.0).left_secs(Some(400.0)), 0.0);
        let scanning = Progress { phase: Phase::Scanning, done: 1, total: 9, rate: 50.0, ..Progress::default() };
        assert_eq!(scanning.left_secs(Some(400.0)), 0.0);
        let handing = |rate| Progress { phase: Phase::Handing, done: 100, total: 500, rate, ..Progress::default() };
        assert_eq!(handing(40.0).left_secs(None), 10.0, "megabytes left at the hand-over's speed");
        assert_eq!(handing(0.0).left_secs(Some(400.0)), 0.0, "a compile's speed is no hand-over's");
        assert_eq!(shown_rate(&handing(40.0)), 0.0, "the page reads a rate as pipelines");
    }

    #[test]
    fn a_compile_that_has_not_moved_for_a_minute_while_running_has_stalled() {
        let minute = Duration::from_secs(60);
        assert_eq!(stalled(Phase::Compiling, false, minute - Duration::from_secs(1)), None, "59 seconds");
        assert_eq!(stalled(Phase::Compiling, false, minute), Some(60));
        assert_eq!(stalled(Phase::Compiling, true, minute * 5), None, "a paused compile hasn't stalled");
        assert_eq!(stalled(Phase::Finishing, false, minute * 5), None, "the driver saves its cache");
        assert_eq!(stalled(Phase::Scanning, false, minute * 5), None);
        let compiling = Progress { phase: Phase::Compiling, done: 3, total: 9, refused: 2, ..Progress::default() };
        let still = Active { progress: compiling, moved_at: Instant::now() - minute * 2, ..active() };
        let json = progress_json(&still);
        assert_eq!((json["stalledSecs"].as_u64(), json["refused"].as_u64()), (Some(120), Some(2)));
        assert!(progress_json(&Active { moved_at: Instant::now(), ..still }).get("stalledSecs").is_none());
    }

    #[test]
    fn only_a_launch_shows_the_finishing_phase() {
        let finishing = Progress { phase: Phase::Finishing, done: 9, total: 9, ..Progress::default() };
        let queued = progress_json(&Active { progress: finishing.clone(), ..active() });
        assert_eq!(queued["phase"], "compiling");
        let launch = progress_json(&Active { progress: finishing, prelaunch: true, ..active() });
        assert_eq!((launch["phase"].as_str(), launch["eta"].as_f64()), (Some("finishing"), Some(0.0)));
        assert_eq!(
            finishing_json("bd2")["phase"],
            launch["phase"],
            "a launch waiting on a leftover compiler reads the same"
        );
    }

    #[test]
    fn a_background_compile_runs_slow_until_it_has_printed_done() {
        let preparing = active();
        assert!(preparing.slow(), "still preparing");
        let compiling = Progress { phase: Phase::Compiling, done: 1, total: 9, rate: 1.0, ..Progress::default() };
        assert!(Active { progress: compiling.clone(), background_speed: true, ..active() }.slow());
        assert!(!Active { progress: compiling.clone(), ..active() }.slow(), "already at full speed");
        assert!(!Active { progress: compiling.clone(), background_speed: true, prelaunch: true, ..active() }.slow());
        assert!(!Active { kind: Kind::Scan, ..active() }.slow());
        let finishing = Progress { phase: Phase::Finishing, ..compiling };
        assert!(!Active { progress: finishing, background_speed: true, ..active() }.slow());
        let stopping = active();
        stopping.cancel.store(true, Ordering::Release);
        assert!(!stopping.slow());
    }
}
