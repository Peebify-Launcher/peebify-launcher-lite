// ------------ Shader Launch ------------
// A launch keeps its game's running compile (not a careful one) or runs its own unless nothing changed, then waits for
// the warm to exit and puts kept files back; once only that exit is left, a press of Play starts the game.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::backend::library::game_profiles;
use super::d3dscache::When;
use super::outcome::Outcome;
use super::queue::{Item, Kind, Source};
use super::speed::Overall;
use super::status::{before_launch_mode, game_enabled, precompile_on, BeforeLaunch};
use super::{Active, Phase, Progress, ShaderService, Suspended, QUICK_LIMIT_SECS};

const JOB_POLL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(in crate::backend) struct Launch {
    skipped: bool,
    exiting: bool,
    pub(super) released: bool,
}

struct LaunchGuard(Arc<ShaderService>, String);

impl LaunchGuard {
    // Marks the game as launching until the guard is dropped.
    fn new(service: &Arc<ShaderService>, game_id: &str) -> Self {
        service.inner.lock().launching.insert(game_id.to_string(), Launch::default());
        Self(Arc::clone(service), game_id.to_string())
    }
}

impl Drop for LaunchGuard {
    // Forgets the game's launch and wakes the queue so waiting jobs can go on.
    fn drop(&mut self) {
        self.0.inner.lock().launching.remove(&self.1);
        self.0.wake.notify_one();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlayNow {
    Skip,
    Release,
}

// Tells whether Play now starts the game right away or first lets the launch's compile stop.
fn play_now(own: Option<(bool, Phase)>, exiting: bool) -> PlayNow {
    match own {
        Some((true, Phase::Finishing | Phase::Handing)) => PlayNow::Release,
        Some(_) => PlayNow::Skip,
        None if exiting => PlayNow::Release,
        None => PlayNow::Skip,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Takeover {
    Wait,
    Restart,
    Defer,
}

impl Takeover {
    // Returns what the log says a launch does with the compile that is running.
    fn note(self) -> &'static str {
        match self {
            Takeover::Wait => "it waits for the compile already running",
            Takeover::Restart => "its compile starts again at full speed",
            Takeover::Defer => "its compile stops and goes on after the game closes",
        }
    }
}

// Tells whether a launch must wait for a job of its own game, never for another game's.
fn must_wait(mode: BeforeLaunch, active: Option<(&str, Kind)>, game_id: &str) -> bool {
    match active {
        Some((id, kind)) if id == game_id => kind == Kind::Compile || mode != BeforeLaunch::Never,
        _ => false,
    }
}

// Decides whether a launch waits for the running compile, restarts it at full speed, or defers it.
pub(super) fn takeover(phase: Phase, cancelled: bool, background: bool, quick: bool, left: Option<f64>) -> Takeover {
    match phase {
        _ if cancelled => Takeover::Restart,
        Phase::Finishing | Phase::Handing => Takeover::Wait,
        Phase::Scanning => Takeover::Restart,
        Phase::Compiling if background => Takeover::Restart,
        Phase::Compiling if quick && left.is_none_or(|secs| secs > QUICK_LIMIT_SECS) => Takeover::Defer,
        Phase::Compiling => Takeover::Wait,
    }
}

// Returns the seconds a compile has left, or nothing before it compiles or while its speed is unknown.
pub(super) fn launch_left(progress: &Progress, expected: Option<f64>) -> Option<f64> {
    let known = progress.rate > 0.0 || expected.is_some_and(|rate| rate > 0.0);
    (progress.phase == Phase::Compiling && known).then(|| progress.left_secs(expected))
}

impl ShaderService {
    // Runs everything shaders need before the game starts, returning once the game may be launched.
    pub async fn before_launch(self: &Arc<Self>, game_id: &str) {
        self.note_recording(game_id).await;
        if game_profiles::shader_profile(game_profiles::profile(game_id)).is_none() {
            return;
        }
        let mode = match precompile_on(&self.app) && game_enabled(&self.app, game_id) {
            true => before_launch_mode(&self.app),
            false => BeforeLaunch::Never,
        };
        let quick = mode == BeforeLaunch::Quick;
        let _launching = LaunchGuard::new(self, game_id);
        let plan = {
            let mut inner = self.inner.lock();
            let own = must_wait(mode, inner.active.as_ref().map(|a| (a.game_id.as_str(), a.kind)), game_id);
            let careful = inner.queue.get(game_id).is_some_and(|item| item.running && item.careful);
            match inner.active.as_mut() {
                Some(a) if own && mode != BeforeLaunch::Never && a.kind == Kind::Compile && !careful => {
                    let ending = a.cancel.load(Ordering::Acquire) || a.suspended.any();
                    let left = launch_left(&a.progress, a.expected);
                    let plan = takeover(a.progress.phase, ending, a.background_speed, quick, left);
                    a.prelaunch |= plan == Takeover::Wait;
                    Some(plan)
                }
                Some(_) if own => Some(if mode == BeforeLaunch::Never { Takeover::Defer } else { Takeover::Restart }),
                _ => None,
            }
        };
        if let Some(plan) = plan {
            log::info!("shaders: {game_id} is launching, so {}", plan.note());
            if plan == Takeover::Wait {
                self.emit_active(true);
            } else {
                self.stop_active(Some(game_id), true);
            }
            self.wait_for_job(game_id).await;
        }
        let skipped = self.inner.lock().launching.get(game_id).is_some_and(|l| l.skipped);
        let wanted = mode != BeforeLaunch::Never && matches!(plan, None | Some(Takeover::Restart)) && !skipped;
        if wanted && self.launch_unchanged(game_id).await {
            log::debug!("shaders: nothing changed for {game_id} since its last compile, so its launch doesn't compile");
        } else if wanted {
            let held = self.hold_waiting(game_id);
            self.stop_active(None, true);
            if let Outcome::Failed(e) = self.run_launch(game_id, quick, held).await {
                log::warn!("shaders: the compile before launching {game_id} failed, launching anyway: {e}");
            }
        }
        if let Some(launch) = self.inner.lock().launching.get_mut(game_id) {
            launch.exiting = true;
        }
        self.wait_for_warm_exit(game_id, None).await;
        self.put_back(game_id).await;
        self.fold(game_id, When::Launch).await;
        self.list_before_launch(game_id).await;
        self.note_launch(game_id);
    }

    // Waits until the game's own job ends, or until Play now lets the game start.
    async fn wait_for_job(&self, game_id: &str) {
        loop {
            let (running, released) = {
                let inner = self.inner.lock();
                let running = inner.active.as_ref().is_some_and(|a| a.game_id == game_id)
                    || inner.queue.get(game_id).is_some_and(|item| item.running);
                (running, inner.launching.get(game_id).is_some_and(|l| l.released))
            };
            if !running || released {
                return;
            }
            tokio::time::sleep(JOB_POLL).await;
        }
    }

    // Takes the game's waiting queue item out for the launch's own compile, so it can be put back later.
    fn hold_waiting(&self, game_id: &str) -> Option<(usize, Item)> {
        let held = {
            let mut inner = self.inner.lock();
            let waiting = inner.queue.get(game_id).is_some_and(|item| !item.running && !item.careful);
            if waiting { inner.queue.remove(game_id) } else { None }
        };
        if held.is_some() {
            self.emit_idle(game_id);
            self.emit_queue();
        }
        held
    }

    // Runs the compile before a launch at once, unless Play now was already pressed.
    async fn run_launch(self: &Arc<Self>, game_id: &str, quick: bool, held: Option<(usize, Item)>) -> Outcome {
        let _job = self.job.lock().await;
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut inner = self.inner.lock();
            if inner.launching.get(game_id).is_some_and(|l| l.skipped) {
                if let Some((at, item)) = held {
                    inner.queue.restore(at, item);
                }
                drop(inner);
                self.emit_queue();
                log::info!("shaders: Play now was pressed, so the compile before launching {game_id} doesn't run");
                return Outcome::Stopped;
            }
            inner.active = Some(Active {
                game_id: game_id.to_string(),
                kind: Kind::Compile,
                source: Source::Now,
                prelaunch: true,
                listed: false,
                cancel: Arc::clone(&cancel),
                stop_event: None,
                process: None,
                suspended: Suspended::default(),
                requeue: false,
                dropped: false,
                job: 0,
                held,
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
        }
        self.clear_asked(Some(game_id));
        self.execute(game_id, cancel, quick).await
    }

    // Handles Play now for a launching game and tells whether there was anything to skip or stop.
    pub fn skip(&self, game_id: &str) -> bool {
        let (choice, prelaunch) = {
            let mut inner = self.inner.lock();
            let own = inner.active.as_ref().filter(|a| a.game_id == game_id).map(|a| (a.prelaunch, a.progress.phase));
            let choice = inner.launching.get_mut(game_id).map(|launch| {
                let choice = play_now(own, launch.exiting);
                launch.skipped = true;
                launch.released |= choice == PlayNow::Release;
                choice
            });
            (choice, own.is_some_and(|(prelaunch, _)| prelaunch))
        };
        match choice {
            Some(PlayNow::Release) => {
                log::info!("shaders: Play now was pressed, so {game_id} starts while its compiler still saves the cache")
            }
            Some(PlayNow::Skip) => {
                log::info!("shaders: Play now was pressed, so {game_id} skips its compile and starts once it has closed")
            }
            None => {}
        }
        let stopped = prelaunch && self.stop_active(Some(game_id), true);
        choice.is_some() || stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_waits_for_its_own_compile_but_never_for_another_games() {
        let own = Some(("bd2", Kind::Compile));
        assert!(must_wait(BeforeLaunch::Never, own, "bd2"), "never mode still lets its own compile exit");
        assert!(must_wait(BeforeLaunch::Quick, own, "bd2"), "a quick deferral waits too");
        assert!(must_wait(BeforeLaunch::Always, own, "bd2"));
        for mode in [BeforeLaunch::Never, BeforeLaunch::Quick, BeforeLaunch::Always] {
            assert!(!must_wait(mode, Some(("hsr", Kind::Compile)), "bd2"), "another game's compile doesn't block");
            assert!(!must_wait(mode, None, "bd2"));
        }
        assert!(!must_wait(BeforeLaunch::Never, Some(("bd2", Kind::Scan)), "bd2"));
        assert!(must_wait(BeforeLaunch::Always, Some(("bd2", Kind::Scan)), "bd2"));
    }

    #[test]
    fn a_launch_keeps_only_a_full_speed_compile_and_restarts_the_rest() {
        use Phase::{Compiling, Finishing, Scanning};
        for phase in [Scanning, Compiling, Finishing] {
            for (background, quick) in [(false, false), (true, false), (false, true), (true, true)] {
                let plan = takeover(phase, true, background, quick, Some(1.0));
                assert_eq!(plan, Takeover::Restart, "a job already told to stop is never taken over");
            }
        }
        assert_eq!(takeover(Scanning, false, false, false, None), Takeover::Restart, "still preparing");
        assert_eq!(takeover(Compiling, false, true, false, Some(5.0)), Takeover::Restart, "background speed");
        assert_eq!(takeover(Compiling, false, false, false, None), Takeover::Wait);
        assert_eq!(takeover(Compiling, false, false, true, Some(20.0)), Takeover::Wait);
        assert_eq!(takeover(Compiling, false, false, true, Some(QUICK_LIMIT_SECS + 1.0)), Takeover::Defer);
        assert_eq!(takeover(Compiling, false, false, true, None), Takeover::Defer, "unknown counts as too long");
        assert_eq!(takeover(Finishing, false, true, true, None), Takeover::Wait, "it only saves its cache now");
        let started = Progress { phase: Compiling, total: 800, ..Progress::default() };
        assert_eq!(launch_left(&started, None), None, "no speed known yet");
        assert_eq!(launch_left(&started, Some(100.0)), Some(8.0), "the speed expected on its threads");
        let measured = Progress { rate: 400.0, ..started.clone() };
        assert_eq!(launch_left(&measured, Some(100.0)), Some(2.0), "the live speed wins");
        assert_eq!(launch_left(&Progress { phase: Scanning, ..measured }, Some(100.0)), None);
    }

    #[test]
    fn play_now_lets_the_game_start_only_once_the_compile_is_just_closing() {
        use Phase::{Compiling, Finishing, Scanning};
        assert_eq!(play_now(Some((true, Compiling)), false), PlayNow::Skip, "a running launch compile stops first");
        assert_eq!(play_now(Some((true, Scanning)), false), PlayNow::Skip);
        assert_eq!(play_now(Some((false, Compiling)), false), PlayNow::Skip, "a compile being restarted still exits");
        assert_eq!(play_now(Some((false, Finishing)), false), PlayNow::Skip);
        assert_eq!(play_now(Some((true, Finishing)), false), PlayNow::Release, "it only saves the cache now");
        assert_eq!(play_now(None, false), PlayNow::Skip, "the launch hasn't reached its compile yet");
        assert_eq!(play_now(None, true), PlayNow::Release, "only the warm's exit is left");
    }
}
