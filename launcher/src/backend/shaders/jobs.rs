// ------------ Shader Jobs ------------
// The compile queue and its saved order, starting a game for a compile and taking it over, the guards that keep
// a job safe while it runs, and how a finished job is written down.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::shaders::cache::{profile_api, CacheSize};
use crate::backend::shaders::d3dscache::{LaunchLimit, When};
use crate::backend::shaders::library::write_atomic;
use crate::backend::shaders::status::{
    background_mode, before_launch_mode, game_dir, game_enabled, precompile_on, shader_game_arg, Background,
    BeforeLaunch, Unsupported,
};
use crate::backend::shaders::warm::Overall;
use crate::backend::shaders::{
    cache, d3dscache, service, warm, Active, Inner, Phase, Progress, ShaderService, Suspended, IDLE_START,
    QUICK_LIMIT_SECS,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, process};
use crate::backend::{err_response, ok_response, ok_with};

// ------------ Shader Queue ------------
// The compile queue: games waiting to be scanned or compiled, their sources, the run state and recent results, as plain
// data so every rule tests alone; then what holds it back, how the service changes and saves it, and the page's IPC.

pub(super) const QUEUE_FILE: &str = "queue.json";
const FINISHED_KEEP: usize = 50;
const PROMOTED_RESTART_SECS: f64 = 30.0;
const TURNED_OFF: &str = "Pre-compiling is turned off.";
const GAME_TURNED_OFF: &str = "Pre-compiling is turned off for this game.";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::backend) enum Source {
    Background,
    Manual,
    Now,
}

impl Source {
    // Gives the name the page and saved queue use for where an item came from.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Source::Background => "background",
            Source::Manual => "manual",
            Source::Now => "now",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(in crate::backend) enum Kind {
    Compile,
    Scan,
}

impl Kind {
    // Gives the name the page uses for whether an item scans or compiles.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Kind::Compile => "compile",
            Kind::Scan => "scan",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::backend) enum Wait {
    Start,
    Idle,
    Battery,
    Paused,
    Game,
    Disabled,
    Busy,
    NoCard,
    Disk,
    Turn,
}

impl Wait {
    // Gives the name the page shows for what an item is waiting for.
    fn as_str(self) -> &'static str {
        match self {
            Wait::Start => "start",
            Wait::Idle => "idle",
            Wait::Battery => "battery",
            Wait::Paused => "paused",
            Wait::Game => "game",
            Wait::Disabled => "disabled",
            Wait::Busy => "busy",
            Wait::NoCard => "noCard",
            Wait::Disk => "disk",
            Wait::Turn => "turn",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Trigger {
    Updated(bool),
    Recorded,
    Shared,
    Startup,
    Interrupted,
    Driver,
}

pub(super) enum Added {
    New,
    Promoted,
    Same,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::backend) struct Item {
    pub(super) game_id: String,
    pub(super) source: Source,
    pub(super) kind: Kind,
    #[serde(skip)]
    pub(super) running: bool,
    #[serde(skip)]
    pub(super) job: u64,
    #[serde(default)]
    then_compile: bool,
    #[serde(default)]
    pub(super) careful: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Conditions {
    pub(super) game_running: bool,
    pub(super) idle_long: bool,
    pub(super) idle_off: Vec<String>,
    pub(super) on_battery: bool,
}

#[derive(Default, Clone)]
pub(in crate::backend) struct Queue {
    items: Vec<Item>,
    head: Option<String>,
    started: bool,
    paused: bool,
    finished: Vec<Finished>,
    jobs: u64,
}

// ------------ The Rules ------------
// Items run in order, the head first; manual items only in a started run, now items as soon as possible, background
// ones when idle (or in a started run), never on battery; pause and a running game hold everything.
impl Queue {
    // Finds where a game sits in the queue, or none when it is not queued.
    fn position(&self, game_id: &str) -> Option<usize> {
        self.items.iter().position(|i| i.game_id == game_id)
    }

    // Tells whether an item is the head, either running or held there while paused.
    fn is_head(&self, item: &Item) -> bool {
        item.running || self.head.as_deref() == Some(item.game_id.as_str())
    }

    // Returns the index of the first item free to move, which skips the head.
    fn first_waiting(&self) -> usize {
        usize::from(self.items.first().is_some_and(|i| self.is_head(i)))
    }

    // Returns where a new now item goes, after the head and any now items before it.
    fn now_slot(&self) -> usize {
        let base = self.first_waiting();
        base + self.items[base..].iter().take_while(|i| i.source == Source::Now).count()
    }

    // Ends a run with only now items left, clears pause on an empty queue and drops a gone head.
    fn settle(&mut self) {
        if self.started && self.items.iter().all(|i| i.source == Source::Now) {
            self.started = false;
            self.paused = false;
        }
        if self.items.is_empty() {
            self.paused = false;
        }
        if self.head.as_ref().is_some_and(|id| self.position(id).is_none()) {
            self.head = None;
        }
    }

    // Returns the queued item for a game, or none.
    pub(super) fn get(&self, game_id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.game_id == game_id)
    }

    // Tells whether the user has started the queue.
    pub(super) fn started(&self) -> bool {
        self.started
    }

    // Tells whether a waiting item was asked for by the user and is not held by pause.
    pub(super) fn wants_person(&self) -> bool {
        let asked = |i: &&Item| i.source == Source::Now || (self.started && i.source == Source::Manual);
        !self.paused && self.items.iter().filter(|i| !i.running).any(|i| asked(&i))
    }

    // Tells whether any item is running.
    fn is_running(&self) -> bool {
        self.items.iter().any(|i| i.running)
    }

    // Tells whether the queue holds no items.
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    // Tells whether a game's item will compile, now or after its scan.
    fn compiles(&self, game_id: &str) -> bool {
        self.get(game_id).is_some_and(|i| i.kind == Kind::Compile || i.then_compile)
    }

    // Queues a game, or upgrades its kind or source when already queued, moving now items forward.
    fn add(&mut self, game_id: &str, source: Source, kind: Kind) -> Added {
        if let Some(at) = self.position(game_id) {
            if kind == Kind::Scan && self.compiles(game_id) {
                return Added::Same;
            }
            let pinned = self.is_head(&self.items[at]);
            let item = &mut self.items[at];
            let mut changed = false;
            if kind == Kind::Compile && item.kind == Kind::Scan {
                if item.running {
                    changed = !item.then_compile;
                    item.then_compile = true;
                } else {
                    (item.kind, item.then_compile, changed) = (Kind::Compile, false, true);
                }
            }
            if source > item.source {
                item.source = source;
                changed = true;
                if source == Source::Now && !pinned {
                    let item = self.items.remove(at);
                    let to = self.now_slot();
                    self.items.insert(to, item);
                }
            }
            return if changed { Added::Promoted } else { Added::Same };
        }
        self.finished.retain(|f| f.game_id != game_id);
        let item = Item {
            game_id: game_id.to_string(),
            source,
            kind,
            running: false,
            job: 0,
            then_compile: false,
            careful: false,
        };
        if source == Source::Now {
            let to = self.now_slot();
            self.items.insert(to, item);
        } else {
            self.items.push(item);
        }
        Added::New
    }

    // Sets careful mode on a game's running compile and tells whether it changed.
    pub(super) fn set_careful(&mut self, game_id: &str, careful: bool) -> bool {
        let running = |item: &&mut Item| item.game_id == game_id && item.running && item.kind == Kind::Compile;
        let item = self.items.iter_mut().find(running);
        item.is_some_and(|item| std::mem::replace(&mut item.careful, careful) != careful)
    }

    // Takes a game out of the queue and returns where it was along with its item.
    pub(super) fn remove(&mut self, game_id: &str) -> Option<(usize, Item)> {
        let at = self.position(game_id)?;
        let item = self.items.remove(at);
        self.settle();
        Some((at, item))
    }

    // Puts a removed item back near its old place, or merges it when the game is queued again.
    pub(super) fn restore(&mut self, at: usize, item: Item) -> Added {
        if self.position(&item.game_id).is_some() {
            return self.add(&item.game_id, item.source, item.kind);
        }
        self.finished.retain(|f| f.game_id != item.game_id);
        let at = at.max(self.first_waiting()).min(self.items.len());
        self.items.insert(at, Item { running: false, job: 0, ..item });
        Added::New
    }

    // Removes the waiting items that match and returns their game ids, leaving running ones alone.
    pub(super) fn drop_waiting(&mut self, drop: impl Fn(&Item) -> bool) -> Vec<String> {
        let mut dropped = Vec::new();
        self.items.retain(|i| {
            let gone = !i.running && drop(i);
            if gone {
                dropped.push(i.game_id.clone());
            }
            !gone
        });
        self.settle();
        dropped
    }

    // Removes the chosen waiting games, or all but background scans, keeping the head.
    fn clear(&mut self, only: Option<&[String]>) -> Vec<String> {
        let head = self.head.clone();
        self.drop_waiting(|i| {
            head.as_deref() != Some(i.game_id.as_str())
                && match only {
                    Some(ids) => ids.contains(&i.game_id),
                    None => !(i.kind == Kind::Scan && i.source == Source::Background),
                }
        })
    }

    // Puts the waiting items in the given order and tells whether anything moved.
    fn reorder(&mut self, ids: &[String]) -> bool {
        let base = self.first_waiting();
        let mut rest = self.items.split_off(base);
        let before: Vec<String> = rest.iter().map(|i| i.game_id.clone()).collect();
        let mut ordered = Vec::with_capacity(rest.len());
        for id in ids {
            if let Some(at) = rest.iter().position(|i| &i.game_id == id) {
                ordered.push(rest.remove(at));
            }
        }
        ordered.extend(rest);
        let changed = ordered.iter().map(|i| &i.game_id).ne(before.iter());
        self.items.extend(ordered);
        changed
    }

    // Starts the run when it has items besides now ones and tells whether that changed anything.
    fn start(&mut self) -> bool {
        let wanted = self.items.iter().any(|i| i.source != Source::Now);
        let changed = wanted && !self.started;
        self.started |= wanted;
        changed
    }

    // Pauses or resumes the queue, ignoring pause when nothing is started or running.
    fn set_paused(&mut self, paused: bool) -> bool {
        if paused && !(self.started || self.is_running()) {
            return false;
        }
        let changed = self.paused != paused;
        self.paused = paused;
        changed
    }

    // Marks a game's item as running under a new job number and moves it to the front.
    pub(super) fn begin(&mut self, game_id: &str) -> Option<Item> {
        let at = self.position(game_id)?;
        let mut item = self.items.remove(at);
        self.jobs += 1;
        item.running = true;
        item.job = self.jobs;
        self.head = Some(item.game_id.clone());
        self.items.insert(0, item.clone());
        Some(item)
    }

    // Ends a job, keeping, dropping or turning its scan into a compile, and records how it went.
    pub(super) fn finish(&mut self, game_id: &str, job: u64, keep: bool, dropped: bool, entry: Option<Finished>) {
        let mut entry = entry;
        let at = self.position(game_id);
        if at.is_some_and(|at| self.items[at].job != job) {
            return;
        }
        if !(keep && self.paused) && self.head.as_deref() == Some(game_id) {
            self.head = None;
        }
        match at {
            Some(at) if keep => self.items[at].running = false,
            Some(at) if self.items[at].then_compile && !dropped => {
                let item = self.items.remove(at);
                let to = self.first_waiting();
                self.items.insert(to, Item { kind: Kind::Compile, running: false, then_compile: false, ..item });
                entry = None;
            }
            Some(at) => {
                self.items.remove(at);
            }
            None => {}
        }
        if let Some(entry) = entry {
            self.record(entry);
        }
        self.settle();
    }

    // Adds a result to the top of the finished list, keeping one per game and the latest 50.
    pub(super) fn record(&mut self, entry: Finished) {
        self.finished.retain(|f| f.game_id != entry.game_id);
        self.finished.insert(0, entry);
        self.finished.truncate(FINISHED_KEEP);
    }

    // Returns what holds an item back in the queue's own rules, or none when it may run.
    fn blocker(&self, item: &Item, c: &Conditions) -> Option<Wait> {
        if item.running {
            return None;
        }
        if self.paused {
            return Some(Wait::Paused);
        }
        let background = item.source == Source::Background && !self.started;
        let held_off = item.kind == Kind::Compile && c.idle_off.contains(&item.game_id);
        match item.source {
            Source::Manual if !self.started => return Some(Wait::Start),
            _ if background && c.on_battery => return Some(Wait::Battery),
            _ if background && (!c.idle_long || held_off) => return Some(Wait::Idle),
            _ if c.game_running => return Some(Wait::Game),
            _ => None,
        }
    }

    // Returns what a waiting item waits for, its turn when nothing else holds it.
    fn waiting_for(&self, item: &Item, c: &Conditions, blocked: impl Fn(&str) -> Option<Wait>) -> Option<Wait> {
        if item.running {
            return None;
        }
        Some(self.blocker(item, c).or_else(|| blocked(&item.game_id)).unwrap_or(Wait::Turn))
    }

    // Returns the first item free to run, or none while a job is running.
    pub(super) fn next(&self, c: &Conditions, blocked: impl Fn(&str) -> Option<Wait>) -> Option<String> {
        if self.is_running() {
            return None;
        }
        self.items
            .iter()
            .find(|i| self.blocker(i, c).is_none() && blocked(&i.game_id).is_none())
            .map(|i| i.game_id.clone())
    }

    // Builds the queue state the Shaders page shows, with each item's wait, estimate and cache size.
    pub(super) fn state_json(
        &self,
        c: &Conditions,
        suspended: Option<(&str, Wait)>,
        blocked: impl Fn(&str) -> Option<Wait>,
        detail: impl Fn(&Item) -> (Option<f64>, CacheSize),
    ) -> Value {
        let mut total = 0.0;
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|item| {
                let (estimate, cache) = detail(item);
                let estimate = estimate.filter(|secs| secs.is_finite() && *secs >= 0.0);
                total += estimate.unwrap_or(0.0);
                let waiting = match suspended.filter(|(id, _)| item.running && *id == item.game_id) {
                    Some((_, wait)) => Some(wait),
                    None => self.waiting_for(item, c, &blocked),
                };
                json!({
                    "gameId": item.game_id,
                    "source": item.source.as_str(),
                    "kind": item.kind.as_str(),
                    "thenCompile": item.then_compile,
                    "running": item.running,
                    "estimateSecs": estimate,
                    "cacheBytes": cache.bytes,
                    "cacheEstimate": cache.estimate,
                    "cacheGrowth": cache.growth,
                    "cacheCapped": cache.capped,
                    "waitingFor": waiting.map(Wait::as_str),
                })
            })
            .collect();
        let finished: Vec<Value> = self.finished.iter().map(Finished::json).collect();
        let head = self.items.first().filter(|i| self.is_head(i)).map(|i| i.game_id.as_str());
        json!({
            "started": self.started,
            "paused": self.paused,
            "head": head,
            "totalEstimateSecs": total,
            "items": items,
            "finished": finished,
        })
    }
}

// ------------ The Saved Queue ------------
// queue.json, saved on every change: items in order with source, kind and Stop hold, plus the finished list. It loads
// neither started nor paused, with nothing running and without games no longer pre-compiled.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    items: Vec<Item>,
    #[serde(default)]
    finished: Vec<Finished>,
}

impl Queue {
    // Takes the items and finished list that get saved to disk.
    fn saved(&self) -> Saved {
        Saved { items: self.items.clone(), finished: self.finished.clone() }
    }

    // Rebuilds a queue from its saved form, dropping unknown games and duplicates.
    fn from_saved(saved: Saved, known: impl Fn(&str) -> bool) -> Queue {
        let mut queue = Queue::default();
        for item in saved.items.into_iter().filter(|i| known(&i.game_id)) {
            if queue.position(&item.game_id).is_none() {
                queue.items.push(item);
            }
        }
        for entry in saved.finished.into_iter().rev().filter(|f| known(&f.game_id)) {
            queue.record(entry);
        }
        queue
    }
}

// Loads the saved queue, starting empty when the file is missing or damaged.
pub(super) fn load_queue(path: &Path) -> Queue {
    let saved = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            log::warn!("shaders: {} couldn't be read ({e}), so the queue starts empty", path.display());
            Saved::default()
        }),
        Err(_) => Saved::default(),
    };
    Queue::from_saved(saved, |id| game_profiles::shader_game_ids().any(|known| known == id))
}

// ------------ What Holds The Queue Back ------------
// Checked every pass: a running game, idle time, every game's compiles while the setting isn't "when idle" (scans
// still run when idle), and battery.
impl ShaderService {
    // Reads what holds background work back right now: a running game, idle time and battery.
    pub(super) fn conditions(&self) -> Conditions {
        let idle = background_mode(&self.app) == Background::Idle;
        let idle_off = game_profiles::shader_game_ids().filter(|_| !idle);
        Conditions {
            game_running: self.app.backend().game.is_any_game_active() || self.any_exe_running(),
            idle_long: process::idle_time() >= IDLE_START,
            idle_off: idle_off.map(String::from).collect(),
            on_battery: process::on_battery(),
        }
    }
}

// ------------ Background Triggers ------------
// What can set off a background compile (verdict.rs judges it), and which items a settings change takes out: all
// when pre-compiling or the game is off, background ones when its setting leaves "when idle" outside a started run.

// Tells whether a settings change takes an item out of the queue.
pub(super) fn leaves_queue(background: bool, master: bool, enabled: bool, idle_mode: bool, started: bool) -> bool {
    !master || !enabled || (background && !idle_mode && !started)
}

// ------------ Changing The Queue ------------
// Adding, ordering, starting and pausing change and save the queue, tell the page and stop a job it takes out; Pause
// suspends a compiler, and a slow background compile moved up restarts at full speed once.

// Adds a game and, when a slow background compile is moved up, restarts it at full speed.
fn add_to(inner: &mut Inner, game_id: &str, source: Source, kind: Kind) -> Added {
    let added = inner.queue.add(game_id, source, kind);
    if matches!(added, Added::Promoted) {
        let started = inner.queue.started();
        let running = inner.queue.get(game_id).filter(|item| item.running).map(|item| item.source);
        if let (Some(source), Some(active)) = (running, inner.active.as_mut().filter(|a| a.game_id == game_id)) {
            let from = std::mem::replace(&mut active.source, source);
            let left = launch_left(&active.progress, active.expected);
            if promotion_restarts(from, source, started, active.slow(), left) {
                log::info!("shaders: {game_id} was moved up, so its background compile starts again at full speed");
                active.stop(true);
            }
        }
    }
    added
}

// Tells whether a moved-up background compile should restart, only when slow with over 30 s left.
fn promotion_restarts(from: Source, to: Source, started: bool, slow: bool, left: Option<f64>) -> bool {
    from == Source::Background
        && (to == Source::Now || started)
        && slow
        && left.is_none_or(|secs| secs > PROMOTED_RESTART_SECS)
}

// Queues games for a manual compile and returns how many are new compiles and whether anything changed.
fn add_manual(inner: &mut Inner, ids: &[&str]) -> (usize, bool) {
    let (mut added, mut changed) = (0, false);
    for id in ids {
        let compiled = inner.queue.compiles(id);
        match add_to(inner, id, Source::Manual, Kind::Compile) {
            Added::New => {
                added += 1;
                changed = true;
            }
            Added::Promoted => {
                added += usize::from(!compiled);
                changed = true;
            }
            Added::Same => {}
        }
    }
    (added, changed)
}

// Queues games to compile right away and tells whether anything changed.
fn add_now(inner: &mut Inner, ids: &[&str]) -> bool {
    let mut changed = false;
    for id in ids {
        changed |= !matches!(add_to(inner, id, Source::Now, Kind::Compile), Added::Same);
    }
    changed
}

// Saves the queue to disk when it differs from what was last written.
fn save_queue_to(turn: &Mutex<()>, inner: &Mutex<Inner>, file: &Path) {
    let _turn = turn.lock();
    let text = {
        let inner = inner.lock();
        let text = serde_json::to_string_pretty(&inner.queue.saved()).unwrap_or_default();
        if text == inner.last_saved {
            return;
        }
        text
    };
    match write_atomic(file, text.as_bytes()) {
        Ok(()) => inner.lock().last_saved = text,
        Err(e) => log::warn!("shaders: the queue couldn't be saved to {} ({e})", file.display()),
    }
}

impl ShaderService {
    // Saves the queue and tells the page in the background, then wakes the service.
    pub(super) fn changed(&self) {
        let app = self.app.clone();
        host::spawn_blocking(move || {
            if let Some(state) = app.try_backend() {
                state.shaders.save_queue();
                state.shaders.send_queue();
            }
        });
        self.wake.notify_one();
    }

    // Saves the queue to its file now.
    pub(super) fn save_queue(&self) {
        save_queue_to(&self.emit_turn, &self.inner, &self.queue_file);
    }

    // Adds a game to the queue and saves and announces the change when there was one.
    pub(super) fn add_item(&self, game_id: &str, source: Source, kind: Kind) -> Added {
        let added = add_to(&mut self.inner.lock(), game_id, source, kind);
        if !matches!(added, Added::Same) {
            self.changed();
        }
        added
    }

    // Fails with a message when pre-compiling is turned off.
    fn require_enabled(&self) -> Result<(), String> {
        if precompile_on(&self.app) {
            Ok(())
        } else {
            Err(TURNED_OFF.into())
        }
    }

    // Queues the given games that can compile for a manual compile and returns how many were added.
    fn add_games(&self, ids: &[String]) -> Result<usize, String> {
        self.require_enabled()?;
        let ready: Vec<&str> = ids.iter().map(String::as_str).filter(|id| self.can_compile(id)).collect();
        let (added, changed) = add_manual(&mut self.inner.lock(), &ready);
        if changed {
            self.changed();
        }
        Ok(added)
    }

    // Queues every game that can compile and has work waiting.
    fn add_ready(&self) -> Result<usize, String> {
        self.require_enabled()?;
        let ready: Vec<String> = game_profiles::shader_game_ids()
            .filter(|id| self.can_compile(id) && self.has_work(id))
            .map(str::to_string)
            .collect();
        self.add_games(&ready)
    }

    // Queues enabled games to compile right away, recording unsupported ones as finished.
    pub(super) fn compile_now(&self, ids: &[String]) -> Result<(), String> {
        self.require_enabled()?;
        let on: Vec<&str> = ids.iter().map(String::as_str).filter(|id| game_enabled(&self.app, id)).collect();
        if on.is_empty() {
            return Err(GAME_TURNED_OFF.into());
        }
        let mut ready = Vec::new();
        for id in on {
            match self.support(id) {
                Ok(()) => ready.push(id),
                Err(reason) => self.record_unsupported(id, reason, Kind::Compile),
            }
        }
        if add_now(&mut self.inner.lock(), &ready) {
            self.changed();
        }
        Ok(())
    }

    // Records a game as unsupported in the finished list and announces the change.
    fn record_unsupported(&self, game_id: &str, reason: Unsupported, kind: Kind) {
        self.inner.lock().queue.record(Finished::unsupported(game_id, reason, kind));
        self.changed();
    }

    // Reorders the waiting items and announces it when anything moved.
    fn reorder(&self, ids: &[String]) {
        if self.inner.lock().queue.reorder(ids) {
            self.changed();
        }
    }

    // Starts the queue and announces it when that changed anything.
    fn start_queue(&self) {
        if self.inner.lock().queue.start() {
            self.changed();
        }
    }

    // Pauses or resumes the queue, suspending the running compiler or stopping it if it cannot hold.
    fn pause_queue(&self, paused: bool) {
        let stop = {
            let mut inner = self.inner.lock();
            if !inner.queue.set_paused(paused) {
                return;
            }
            match inner.active.as_mut().filter(|a| !a.prelaunch && !a.cancel.load(Ordering::Acquire)) {
                Some(active) => {
                    let suspended = active.hold(Suspended { paused, ..active.suspended });
                    paused && !suspended
                }
                None => false,
            }
        };
        if stop {
            self.stop_active(None, true);
        }
        self.changed();
    }

    // Removes waiting games from the queue and tells the page each is idle again.
    fn clear_queue(&self, only: Option<&[String]>) {
        let removed = self.inner.lock().queue.clear(only);
        if removed.is_empty() {
            return;
        }
        for game_id in &removed {
            self.clear_asked(Some(game_id));
            self.emit_idle(game_id);
        }
        self.changed();
    }

    // Takes a game out of the queue, stopping its job when it is the one running.
    pub(super) fn forget(&self, game_id: &str) {
        self.clear_asked(Some(game_id));
        let active = {
            let mut inner = self.inner.lock();
            inner.queue.remove(game_id);
            inner.active.as_ref().is_some_and(|a| a.game_id == game_id)
        };
        if active {
            self.stop_active(Some(game_id), false);
        } else {
            self.emit_idle(game_id);
        }
        self.changed();
    }
}

// ------------ IPC ------------
// The queue channels the Shaders page calls: add, add all ready, remove, order, start, pause and clear.

// Reads a single game id or a list of ids from the first argument.
pub(super) fn ids_arg(args: &[Value]) -> Vec<String> {
    match args.first() {
        Some(Value::String(id)) => vec![id.clone()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

// Handles the page's add call, queueing known games for a manual compile.
pub async fn add(app: &App, args: &[Value]) -> Result<Value, String> {
    let ids: Vec<String> = ids_arg(args).into_iter().filter(|id| game_profiles::is_known_game_id(id)).collect();
    let added = host::spawn_blocking({
        let app = app.clone();
        move || service(&app).add_games(&ids)
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(added_response(added))
}

// Handles the page's add all ready call.
pub async fn add_ready(app: &App) -> Result<Value, String> {
    let app = app.clone();
    let added = host::spawn_blocking(move || service(&app).add_ready())
        .await
        .map_err(|e| e.to_string())?;
    Ok(added_response(added))
}

// Turns an add result into the reply with the count added, or the error.
fn added_response(added: Result<usize, String>) -> Value {
    match added {
        Ok(added) => ok_with(json!({ "added": added })),
        Err(message) => err_response(message),
    }
}

// Handles the page's remove call, taking one game out of the queue.
pub async fn remove(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    service(app).forget(game_id);
    Ok(ok_response())
}

// Handles the page's order call, putting waiting games in the given order.
pub async fn order(app: &App, args: &[Value]) -> Result<Value, String> {
    service(app).reorder(&ids_arg(args));
    Ok(ok_response())
}

// Handles the page's start call.
pub async fn start(app: &App) -> Result<Value, String> {
    service(app).start_queue();
    Ok(ok_response())
}

// Handles the page's pause call, pausing unless told to resume.
pub async fn pause(app: &App, args: &[Value]) -> Result<Value, String> {
    let paused = args.first().and_then(Value::as_bool).unwrap_or(true);
    service(app).pause_queue(paused);
    Ok(ok_response())
}

// Handles the page's clear call, for the given games or the whole queue.
pub async fn clear(app: &App, args: &[Value]) -> Result<Value, String> {
    let only = args.first().is_some().then(|| ids_arg(args));
    service(app).clear_queue(only.as_deref());
    Ok(ok_response())
}

// ------------ Shader Launch ------------
// A launch keeps its game's running compile (not a careful one) or runs its own unless nothing changed, then waits for
// the warm to exit and puts kept files back; once only that exit is left, a press of Play starts the game.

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
        let _fold_limit = LaunchLimit::new(game_id);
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

// ------------ Shader Job Guards ------------
// What holds a game's job back or stops it: the person coming back, the game's own download, repair or move, its exe
// running outside Peebify, the graphics card missing while its driver installs, and a drive short of space.

const IDLE_STOP: Duration = Duration::from_secs(5);
const SNAPSHOT_FRESH: Duration = Duration::from_secs(2);
const EXE_CHECK_EVERY: Duration = Duration::from_secs(5);
const DISK_CHECK_EVERY: Duration = Duration::from_secs(10);
const DISK_FLOOR: u64 = 4 << 30;
const DISK_ROOM: u64 = 5 << 30;

// ------------ The Game Running Outside Peebify ------------
// The exe is looked for by name in one process snapshot (reused 2s by the queue), so any same-named exe counts;
// Peebify's own warm copies are told apart by pid.
#[derive(Default)]
pub(in crate::backend) struct ExeWatch {
    at: Option<Instant>,
    processes: Vec<(String, u32)>,
    ours: Vec<u32>,
    leftovers: HashSet<u32>,
    checked: Option<Instant>,
    disk_checked: Option<Instant>,
}

pub(super) struct WarmPid<'a>(&'a ShaderService, Option<u32>);

impl<'a> WarmPid<'a> {
    // Marks a warm's pid as Peebify's own so it is not taken for the game, until the guard is dropped.
    pub(super) fn new(service: &'a ShaderService, pid: Option<u32>) -> Self {
        if let Some(pid) = pid {
            service.inner.lock().warms.insert(pid);
        }
        Self(service, pid)
    }
}

impl Drop for WarmPid<'_> {
    // Forgets the warm's pid once the warm is gone.
    fn drop(&mut self) {
        if let Some(pid) = self.1 {
            self.0.inner.lock().warms.remove(&pid);
        }
    }
}

// Tells whether a process with this exe name runs that is not Peebify's own, ignoring case.
fn named_running(processes: &[(String, u32)], name: &str, ours: impl Fn(u32) -> bool) -> bool {
    let name = name.to_lowercase();
    !name.is_empty() && processes.iter().any(|(n, pid)| *n == name && !ours(*pid))
}

// Returns the real path of the game's stage folder, or nothing when it does not exist.
pub(super) fn stage_folder(app: &App, game_id: &str) -> Option<PathBuf> {
    std::fs::canonicalize(game_dir(app, game_id).join("stage")).ok()
}

impl ShaderService {
    // Tells whether the game's exe runs outside Peebify, reusing a process snapshot up to 2s old.
    pub(super) fn exe_running(&self, game_id: &str) -> bool {
        self.look_for_exe(game_id, false)
    }

    // Tells whether the game's exe runs outside Peebify, from a fresh process snapshot.
    pub(in crate::backend) fn exe_running_now(&self, game_id: &str) -> bool {
        self.look_for_exe(game_id, true)
    }

    // Tells whether the game's exe runs outside Peebify, taking a new snapshot when stale, asked or needed.
    fn look_for_exe(&self, game_id: &str, fresh: bool) -> bool {
        let name = game_profiles::client_process_name(game_profiles::profile(game_id));
        let ours: Vec<u32> = {
            let inner = self.inner.lock();
            inner.warms.iter().chain(inner.exiting.values()).copied().collect()
        };
        let now = Instant::now();
        let mut watch = self.exe_watch.lock();
        let ended = watch.ours.iter().any(|pid| !ours.contains(pid));
        if fresh || ended || watch.at.is_none_or(|at| now.saturating_duration_since(at) >= SNAPSHOT_FRESH) {
            match process::snapshot_processes() {
                Some(processes) => {
                    watch.leftovers.retain(|pid| processes.iter().any(|(_, p)| p == pid));
                    watch.processes = processes;
                }
                None => watch.processes.clear(),
            }
            (watch.at, watch.ours) = (Some(now), ours.clone());
        }
        let is_ours = |pid| ours.contains(&pid) || watch.leftovers.contains(&pid);
        named_running(&watch.processes, name, is_ours)
    }

    // Tells whether any shader game's exe runs outside Peebify.
    pub(super) fn any_exe_running(&self) -> bool {
        game_profiles::shader_game_ids().filter(|id| self.exe_running(id)).count() > 0
    }

    // Resumes compilers an earlier run left in stage folders and marks them as Peebify's own, not the game.
    pub(super) async fn adopt_leftovers(&self) {
        for id in game_profiles::shader_game_ids() {
            let Some(stage) = stage_folder(&self.app, id) else {
                continue;
            };
            let name = game_profiles::client_process_name(game_profiles::profile(id));
            if let Some(pid) = process::find_by_name_under(name, &stage).await {
                log::info!("shaders: {id}: a compiler left by an earlier run (pid {pid}) isn't taken for the game");
                warm::resume_pid(pid);
                self.exe_watch.lock().leftovers.insert(pid);
            }
        }
    }

    // Stops the game's job and returns true when its exe runs outside Peebify, keeping its queue place.
    pub(super) fn held_by_game(&self, game_id: &str) -> bool {
        if !self.exe_running(game_id) {
            return false;
        }
        log::info!("shaders: {game_id} is running outside Peebify, so its compile waits until it closes");
        self.stop_active(Some(game_id), true);
        true
    }

    // Stops the game's job and returns true while the graphics card it compiles for is missing.
    pub(super) fn held_for_card(&self, game_id: &str) -> bool {
        if !self.gpu_missing() {
            return false;
        }
        log::info!("shaders: the graphics card Peebify compiles for isn't there, so {game_id}'s compile waits for its driver");
        self.stop_active(Some(game_id), true);
        true
    }
}

// ------------ Low Disk Space ------------
// Every 10s the drives a compile writes are checked, following a moved folder's link to where it really is.
// Under 4 GiB free on any one suspends the compiler until each has 5 GiB, unless a launch waits on it.

// Returns where a folder really is with links followed, using its nearest existing parent if not made yet.
fn real_folder(path: &Path) -> PathBuf {
    let there = fs_util::nearest_existing_dir(path).unwrap_or(path);
    std::fs::canonicalize(there).unwrap_or_else(|_| there.to_path_buf())
}

// Lists the real folders a compile writes, each one once.
fn written_folders(cache: Option<PathBuf>, d3dscache: Option<PathBuf>, work: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> =
        cache.iter().chain(&d3dscache).map(|folder| real_folder(folder)).chain([real_folder(work)]).collect();
    folders.sort();
    folders.dedup();
    folders
}

// Tells whether any drive is short, needing 5 GiB to go on once held and 4 GiB otherwise.
fn short_of_space(held: bool, free: impl IntoIterator<Item = u64>) -> bool {
    let needed = if held { DISK_ROOM } else { DISK_FLOOR };
    free.into_iter().any(|free| free < needed)
}

impl ShaderService {
    // Holds the running compile while a drive it writes is short of space, and resumes it once there is room.
    fn hold_for_disk(&self) {
        let game = {
            let inner = self.inner.lock();
            let active = inner.active.as_ref().filter(|a| a.process.is_some() && !a.prelaunch);
            active.filter(|a| !a.cancel.load(Ordering::Acquire)).map(|a| (a.game_id.clone(), a.suspended.disk))
        };
        let Some((game_id, held)) = game else {
            return;
        };
        {
            let mut watch = self.exe_watch.lock();
            if watch.disk_checked.is_some_and(|at| at.elapsed() < DISK_CHECK_EVERY) {
                return;
            }
            watch.disk_checked = Some(Instant::now());
        }
        let api = profile_api(&self.app, &game_id, game_profiles::profile(&game_id));
        let cache = self.gpu().and_then(|gpu| cache::folder(gpu.vendor, &api)).and_then(|folder| folder.path());
        let folders = written_folders(cache, d3dscache::root(), &game_dir(&self.app, &game_id));
        let free: Vec<(u64, &PathBuf)> =
            folders.iter().filter_map(|folder| Some((fs_util::free_bytes_for(folder)?, folder))).collect();
        let short = short_of_space(held, free.iter().map(|(free, _)| *free));
        if short == held {
            return;
        }
        let changed = {
            let mut inner = self.inner.lock();
            match inner.active.as_mut().filter(|a| a.game_id == game_id && !a.cancel.load(Ordering::Acquire)) {
                Some(active) => active.hold(Suspended { disk: short, ..active.suspended }),
                None => false,
            }
        };
        if !changed {
            return;
        }
        match free.iter().min_by_key(|(free, _)| *free).filter(|_| short) {
            Some((free, folder)) => log::warn!(
                "shaders: {game_id}: the drive of {} has {} MB free, so its compile is suspended until it has room",
                folder.display(),
                free >> 20
            ),
            None => log::info!("shaders: {game_id}: its drives have room again, so the suspended compile carries on"),
        }
        self.emit_queue();
    }
}

// ------------ Checking A Running Job ------------
// Every second a background job yields to the person or battery, and a compile is held while a drive is short.
// Any job stops for its game's download, repair or move, or its exe running, and keeps its queue place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Guard {
    FileOp,
    Outside,
}

// Tells what should stop a running job, and never stops one that is finishing or handing over.
fn guard(phase: Phase, file_op: bool, exe_due: bool, exe_runs: impl FnOnce() -> bool) -> Option<Guard> {
    match phase {
        Phase::Finishing | Phase::Handing => None,
        _ if file_op => Some(Guard::FileOp),
        _ if exe_due && exe_runs() => Some(Guard::Outside),
        _ => None,
    }
}

// Tells whether a background job should give way because the person was active in the last 5 seconds.
fn should_yield(mode: Background, idle: Duration) -> bool {
    mode == Background::Idle && idle < IDLE_STOP
}

// Tells whether a background job with no compiler bound should pause, never once it is finishing.
fn pauses_unbound(phase: Phase, background: bool, yields: bool) -> bool {
    background && yields && phase != Phase::Finishing
}

// Tells whether a background job stays suspended, on battery until plugged in, else until idle again.
fn keeps_yielding(background: bool, mode: Background, idle: Duration, battery: bool, yielded: bool) -> bool {
    match yielded {
        _ if !background => false,
        _ if battery => true,
        true => mode == Background::Idle && idle < IDLE_START,
        false => should_yield(mode, idle),
    }
}

impl ShaderService {
    // Runs the once-a-second checks on the running job and stops it for a file operation or its game running.
    pub(super) fn tick(&self) {
        self.yield_to_user();
        self.hold_for_disk();
        let running = {
            let inner = self.inner.lock();
            let active = inner.active.as_ref().filter(|a| !a.cancel.load(Ordering::Acquire));
            active.map(|a| (a.game_id.clone(), a.kind, a.progress.phase))
        };
        let Some((game_id, kind, phase)) = running else {
            return;
        };
        let file_op = self.app.backend().engine.queue.launch_blocker(&game_id);
        let exe_due = {
            let mut watch = self.exe_watch.lock();
            let due = watch.checked.is_none_or(|at| at.elapsed() >= EXE_CHECK_EVERY);
            if due {
                watch.checked = Some(Instant::now());
            }
            due
        };
        let what = kind.as_str();
        match guard(phase, file_op.is_some(), exe_due, || self.exe_running(&game_id)) {
            Some(Guard::FileOp) => {
                let op = file_op.unwrap_or_default();
                log::info!("shaders: {game_id}'s {op} is queued or running, so its {what} stops and goes on after it");
            }
            Some(Guard::Outside) => {
                log::info!("shaders: {game_id} is running outside Peebify, so its {what} waits until it closes");
            }
            None => return,
        }
        self.stop_active(Some(&game_id), true);
    }

    // Suspends, resumes or pauses the background job as the person comes and goes or the PC goes on battery.
    fn yield_to_user(&self) {
        let background = self.is_background();
        let (mode, idle) = (background_mode(&self.app), process::idle_time());
        let battery = background && process::on_battery();
        let (kind, held) = {
            let mut inner = self.inner.lock();
            let Some(active) = inner.active.as_mut().filter(|a| !a.cancel.load(Ordering::Acquire)) else {
                return;
            };
            let yielded = keeps_yielding(background, mode, idle, battery, active.suspended.yielded);
            let held = match active.process {
                Some(_) if yielded != active.suspended.yielded => {
                    active.hold(Suspended { yielded, ..active.suspended });
                    Some(yielded)
                }
                Some(_) => return,
                None if pauses_unbound(active.progress.phase, background, battery || should_yield(mode, idle)) => None,
                None => return,
            };
            (active.kind, held)
        };
        let (why, until) = match battery {
            true => ("the PC runs on battery", "it is plugged in"),
            false => ("you're back", "the PC is idle again"),
        };
        let note = match held {
            Some(true) => format!("{why}, so the background compile is suspended until {until}"),
            Some(false) => "the suspended background compile carries on".to_string(),
            None => {
                let kind = kind.as_str();
                log::info!("shaders: {why}, so the background {kind} pauses until {until}");
                self.stop_active(None, true);
                return;
            }
        };
        log::info!("shaders: {note}");
        self.emit_queue();
    }
}

// ------------ Shader Job Outcomes ------------
// How a scan or compile ended: the failure codes the Shaders page translates (the English detail goes to the log only),
// what a scan found, and the finished entries the queue lists with their kind, source and counts.

// ------------ Failures ------------
// The codes a failed job ends with, which the Shaders page words; the English detail beside each goes to the log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Code {
    DataFolderMissing,
    CompilerMissing,
    CompilerStart,
    CompilerSilent,
    CompilerCrashed,
    StoppedAtStart,
    LargePages,
    DriverCrashed,
    DriverHung,
    Prepare,
    PackWrite,
    StateWrite,
    ReadFailed,
    Device,
    DriverRejectedAll,
    CantBuildAll,
    PlanTime,
    PlanMemory,
    NothingToCompile,
    NoCacheFile,
    Other,
}

impl Code {
    // Returns the failure code the Shaders page words for the person.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Code::DataFolderMissing => "dataFolderMissing",
            Code::CompilerMissing => "compilerMissing",
            Code::CompilerStart => "compilerStart",
            Code::CompilerSilent => "compilerSilent",
            Code::CompilerCrashed => "compilerCrashed",
            Code::StoppedAtStart => "stoppedAtStart",
            Code::LargePages => "largePages",
            Code::DriverCrashed => "driverCrashed",
            Code::DriverHung => "driverHung",
            Code::Prepare => "prepare",
            Code::PackWrite => "packWrite",
            Code::StateWrite => "stateWrite",
            Code::ReadFailed => "readFailed",
            Code::Device => "device",
            Code::DriverRejectedAll => "driverRejectedAll",
            Code::CantBuildAll => "cantBuildAll",
            Code::PlanTime => "planTime",
            Code::PlanMemory => "planMemory",
            Code::NothingToCompile => "nothingToCompile",
            Code::NoCacheFile => "noCacheFile",
            Code::Other => "other",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::backend) struct Failure {
    pub(super) code: Code,
    pub(super) detail: String,
}

impl Failure {
    // Makes a failure with its code and the English detail for the log.
    pub(super) fn new(code: Code, detail: impl Into<String>) -> Failure {
        Failure { code, detail: detail.into() }
    }
}

impl std::fmt::Display for Failure {
    // Formats the failure as its English detail, for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

// ------------ What A Job Ends As ------------
// How a job finished: a finished entry, and whether the item keeps its place after a stop for a game, the person or a
// pause. A scan ends with the unique shaders read, in how many files, and the unreadable.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(in crate::backend) struct ScanCounts {
    pub(super) files: usize,
    pub(super) with_shaders: usize,
    pub(super) blobs: usize,
    pub(super) unreadable: usize,
}

pub(in crate::backend) enum Outcome {
    Done,
    Nothing,
    Deferred,
    Stopped,
    Unsupported(Unsupported),
    Failed(Failure),
    Scanned(ScanCounts),
}

impl Outcome {
    // Returns a failed outcome with its code and the English detail for the log.
    pub(super) fn failed(code: Code, detail: impl Into<String>) -> Outcome {
        Outcome::Failed(Failure::new(code, detail))
    }
}

// Tells whether the queue item keeps its place, only after a stop or deferral asked to come back.
pub(super) fn keeps_item(requeue: bool, outcome: &Outcome) -> bool {
    requeue && matches!(outcome, Outcome::Stopped | Outcome::Deferred)
}

// ------------ Finished Entries ------------
// One per game, saved with the queue: how it ended and its code, scan or compile, its source and whether a launch ran
// it, what it found, how far it got and what was refused or skipped. An older entry loads with its reason as the code.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Ended {
    Done,
    Nothing,
    Stopped,
    Failed,
    Unsupported,
    Scanned,
}

impl Ended {
    // Returns the name the queue list uses for how a job ended.
    fn as_str(self) -> &'static str {
        match self {
            Ended::Done => "done",
            Ended::Nothing => "nothing",
            Ended::Stopped => "stopped",
            Ended::Failed => "failed",
            Ended::Unsupported => "unsupported",
            Ended::Scanned => "scanned",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Finished {
    pub(super) game_id: String,
    pub(super) ended: Ended,
    #[serde(default, alias = "reason")]
    pub(super) code: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<Kind>,
    #[serde(default)]
    pub(super) source: Option<Source>,
    #[serde(default)]
    pub(super) prelaunch: bool,
    #[serde(default)]
    pub(super) scan: Option<ScanCounts>,
    #[serde(default)]
    pub(super) done: usize,
    #[serde(default)]
    pub(super) total: usize,
    #[serde(default)]
    pub(super) refused: usize,
    #[serde(default)]
    pub(super) skipped: usize,
    pub(super) secs: Option<f64>,
    pub(super) at_ms: i64,
}

pub(super) struct Ran {
    pub(super) kind: Kind,
    pub(super) source: Source,
    pub(super) prelaunch: bool,
    pub(super) done: usize,
    pub(super) total: usize,
    pub(super) refused: usize,
    pub(super) skipped: usize,
    pub(super) secs: f64,
}

impl Finished {
    // Makes a finished entry for the game stamped with the time now and nothing else filled in.
    pub(super) fn now(game_id: &str, ended: Ended) -> Finished {
        Finished {
            game_id: game_id.to_string(),
            ended,
            code: None,
            kind: None,
            source: None,
            prelaunch: false,
            scan: None,
            done: 0,
            total: 0,
            refused: 0,
            skipped: 0,
            secs: None,
            at_ms: crate::backend::now_ms(),
        }
    }

    // Makes the finished entry for a job the game cannot run, with the reason as its code.
    pub(super) fn unsupported(game_id: &str, reason: Unsupported, kind: Kind) -> Finished {
        Finished {
            code: Some(reason.code().to_string()),
            kind: Some(kind),
            source: Some(Source::Now),
            ..Finished::now(game_id, Ended::Unsupported)
        }
    }

    // Returns the finished entry as the Shaders page reads it.
    pub(super) fn json(&self) -> Value {
        json!({
            "gameId": self.game_id,
            "outcome": self.ended.as_str(),
            "code": self.code,
            "kind": self.kind.map(Kind::as_str),
            "source": self.source.map(Source::as_str),
            "prelaunch": self.prelaunch,
            "scan": self.scan,
            "done": self.done,
            "total": self.total,
            "refused": self.refused,
            "skipped": self.skipped,
            "secs": self.secs,
            "atMs": self.at_ms,
        })
    }
}

// Returns the finished entry for a job, or nothing for a deferral or an unlisted launch that did nothing.
pub(super) fn finished_entry(game_id: &str, outcome: &Outcome, ran: &Ran, listed: bool) -> Option<Finished> {
    let (ended, code, scan) = match outcome {
        Outcome::Done => (Ended::Done, None, None),
        Outcome::Nothing => (Ended::Nothing, None, None),
        Outcome::Stopped => (Ended::Stopped, None, None),
        Outcome::Failed(failure) => (Ended::Failed, Some(failure.code.as_str()), None),
        Outcome::Unsupported(reason) => (Ended::Unsupported, Some(reason.code()), None),
        Outcome::Scanned(counts) => (Ended::Scanned, None, Some(*counts)),
        Outcome::Deferred => return None,
    };
    if !listed && !matches!(ended, Ended::Done | Ended::Failed) {
        return None;
    }
    Some(Finished {
        code: code.map(str::to_string),
        kind: Some(ran.kind),
        source: Some(ran.source),
        prelaunch: ran.prelaunch,
        scan,
        done: ran.done,
        total: ran.total,
        refused: ran.refused,
        skipped: ran.skipped,
        secs: Some(ran.secs).filter(|_| ended != Ended::Unsupported),
        ..Finished::now(game_id, ended)
    })
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Ended, *};

    // ------------ Shader Queue Tests ------------
    // Saving the queue, which items run and when (manual, now, background, idle), what holds the run back, reordering,
    // removing and clearing, and the run state and finished list.

    const QUIET: Conditions =
        Conditions { game_running: false, idle_long: false, idle_off: Vec::new(), on_battery: false };
    const IDLE: Conditions =
        Conditions { game_running: false, idle_long: true, idle_off: Vec::new(), on_battery: false };

    fn queue(items: &[(&str, Source)]) -> Queue {
        let mut queue = Queue::default();
        for (id, source) in items {
            queue.add(id, *source, Kind::Compile);
        }
        queue
    }

    fn ids(queue: &Queue) -> Vec<&str> {
        queue.items.iter().map(|i| i.game_id.as_str()).collect()
    }

    fn entry(id: &str, ended: Ended) -> Finished {
        Finished { at_ms: 1, ..Finished::now(id, ended) }
    }

    #[test]
    fn a_save_waiting_its_turn_writes_the_queue_as_it_is_when_it_runs_and_the_last_save_writes_the_last_change() {
        let dir = std::env::temp_dir().join(format!("peebify-queue-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(QUEUE_FILE);
        let (turn, inner) = (Mutex::new(()), Mutex::new(Inner::default()));
        let games: Vec<&str> = game_profiles::shader_game_ids().take(2).collect();
        let saved = |file: &Path| {
            let mut saved: Vec<String> = ids(&load_queue(file)).into_iter().map(String::from).collect();
            saved.sort();
            saved
        };
        std::thread::scope(|scope| {
            let in_flight = turn.lock();
            let waiting = scope.spawn(|| save_queue_to(&turn, &inner, &file));
            add_to(&mut inner.lock(), games[0], Source::Manual, Kind::Compile);
            drop(in_flight);
            waiting.join().unwrap();
        });
        assert_eq!(saved(&file), vec![games[0].to_string()], "it writes the change made while it waited");
        add_to(&mut inner.lock(), games[1], Source::Manual, Kind::Compile);
        save_queue_to(&turn, &inner, &file);
        let mut both: Vec<String> = games.iter().map(|g| g.to_string()).collect();
        both.sort();
        assert_eq!(saved(&file), both, "a change followed at once by the exit save is on disk");
        save_queue_to(&turn, &inner, &file);
        assert_eq!(saved(&file), both, "a later save with nothing new leaves it as it is");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_queue_save_that_failed_is_tried_again_by_the_next_save() {
        let dir = std::env::temp_dir().join(format!("peebify-queue-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blocked = dir.join("not-a-folder");
        std::fs::write(&blocked, b"").unwrap();
        let (turn, inner) = (Mutex::new(()), Mutex::new(Inner::default()));
        let game = game_profiles::shader_game_ids().next().unwrap();
        add_to(&mut inner.lock(), game, Source::Manual, Kind::Compile);
        save_queue_to(&turn, &inner, &blocked.join(QUEUE_FILE));
        assert!(inner.lock().last_saved.is_empty(), "nothing was written");
        let file = dir.join(QUEUE_FILE);
        save_queue_to(&turn, &inner, &file);
        assert_eq!(ids(&load_queue(&file)), vec![game], "the same queue is written once the drive takes it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn free(_: &str) -> Option<Wait> {
        None
    }

    fn plain(_: &Item) -> (Option<f64>, CacheSize) {
        (None, CacheSize::default())
    }

    fn finish(queue: &mut Queue, id: &str, keep: bool, entry: Option<Finished>) {
        let job = queue.get(id).map_or(0, |i| i.job);
        queue.finish(id, job, keep, false, entry);
    }

    #[test]
    fn only_a_running_compile_turns_careful_and_a_stopped_one_stays_careful() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
        assert!(!q.set_careful("a", true), "a waiting compile doesn't");
        q.begin("a");
        assert!(q.set_careful("a", true));
        assert!(!q.set_careful("a", true), "it already is");
        finish(&mut q, "a", true, None);
        assert!(
            q.get("a").is_some_and(|item| item.careful && !item.running),
            "a stopped careful compile stays careful"
        );
        assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
        assert!(q.get("a").is_some_and(|item| item.careful), "a plain compile asked for later doesn't undo it");
        q.begin("a");
        assert!(q.set_careful("a", false), "nothing owed any more, so it runs as a plain compile");
        let mut scans = Queue::default();
        scans.add("s", Source::Background, Kind::Scan);
        scans.begin("s");
        assert!(!scans.set_careful("s", true), "a scan never is");
        let old = r#"{"items":[{"gameId":"a","source":"now","kind":"compile","held":true}]}"#;
        let saved: Saved = serde_json::from_str(old).unwrap();
        assert!(!saved.items[0].careful, "a queue saved by an older Peebify loads as plain compiles");
    }

    #[test]
    fn a_manual_item_runs_only_while_the_queue_is_started() {
        let mut q = queue(&[("a", Source::Manual)]);
        assert_eq!(q.next(&QUIET, free), None);
        assert_eq!(q.next(&IDLE, free), None);
        assert!(q.start());
        assert_eq!(q.next(&QUIET, free), Some("a".into()));
    }

    #[test]
    fn a_now_item_runs_at_once_and_ahead_of_the_waiting_ones() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
        q.add("c", Source::Now, Kind::Compile);
        assert_eq!(ids(&q), ["c", "a", "b"]);
        assert_eq!(q.next(&QUIET, free), Some("c".into()));
        q.begin("a");
        q.add("d", Source::Now, Kind::Compile);
        assert_eq!(ids(&q), ["a", "c", "d", "b"], "now items run in the order they were asked for");
        assert_eq!(q.next(&QUIET, free), None, "only one item runs at a time");
        finish(&mut q, "a", false, None);
        assert_eq!(q.next(&QUIET, free), Some("c".into()));
        q.add("b", Source::Now, Kind::Compile);
        assert_eq!(ids(&q), ["c", "d", "b"], "a promoted item joins the now items at their end");
    }

    #[test]
    fn a_background_item_runs_when_the_pc_is_idle_or_while_the_queue_is_started() {
        let mut q = queue(&[("a", Source::Background)]);
        assert_eq!(q.next(&QUIET, free), None);
        assert_eq!(q.next(&IDLE, free), Some("a".into()));
        assert!(q.start());
        assert_eq!(q.next(&QUIET, free), Some("a".into()));
        let mut scans = Queue::default();
        scans.add("z", Source::Background, Kind::Scan);
        assert_eq!(scans.next(&QUIET, free), None, "a background scan waits for the PC to be idle too");
        assert_eq!(scans.next(&IDLE, free), Some("z".into()));
        let playing = Conditions { game_running: true, ..IDLE };
        assert_eq!(scans.next(&playing, free), None);
        scans.add("m", Source::Manual, Kind::Compile);
        assert!(scans.start());
        assert_eq!(scans.next(&QUIET, free), Some("z".into()), "or for the person's run");
    }

    #[test]
    fn a_waiting_background_scan_says_it_waits_for_idle() {
        let mut q = Queue::default();
        q.add("z", Source::Background, Kind::Scan);
        let z = q.get("z").unwrap().clone();
        assert_eq!(q.blocker(&z, &QUIET), Some(Wait::Idle));
        assert_eq!(q.blocker(&z, &IDLE), None);
        let json = q.state_json(&QUIET, None, free, plain);
        let waiting = &json["items"][0];
        assert_eq!((waiting["kind"].as_str(), waiting["waitingFor"].as_str()), (Some("scan"), Some("idle")));
    }

    #[test]
    fn a_settings_change_takes_out_background_work_unless_the_mode_is_when_idle_or_the_run_is_started() {
        assert!(leaves_queue(true, true, true, false, false), "the mode left when idle");
        assert!(!leaves_queue(true, true, true, true, false));
        assert!(!leaves_queue(true, true, true, false, true), "the person started the run");
        assert!(!leaves_queue(false, true, true, false, false), "a manual item stays");
        assert!(leaves_queue(false, false, true, true, true), "pre-compiling turned off");
        assert!(leaves_queue(false, true, false, true, true), "the game turned off");
        let mut q = Queue::default();
        q.add("scan", Source::Background, Kind::Scan);
        q.add("compile", Source::Background, Kind::Compile);
        q.add("manual", Source::Manual, Kind::Compile);
        let dropped = q.drop_waiting(|item| leaves_queue(item.source == Source::Background, true, true, false, false));
        assert_eq!(dropped, ["scan", "compile"]);
        assert_eq!(ids(&q), ["manual"]);
    }

    #[test]
    fn a_running_game_or_a_pause_holds_everything_back() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
        q.add("n", Source::Now, Kind::Compile);
        q.start();
        let playing = Conditions { game_running: true, ..IDLE };
        assert_eq!(q.next(&playing, free), None);
        assert!(q.set_paused(true));
        assert_eq!(q.next(&IDLE, free), None);
        assert!(q.set_paused(false));
        assert_eq!(q.next(&IDLE, free), Some("n".into()));
    }

    #[test]
    fn a_blocked_game_is_passed_over_for_the_next_one() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
        q.start();
        assert_eq!(q.next(&QUIET, |id| (id == "a").then_some(Wait::Busy)), Some("b".into()));
    }

    #[test]
    fn a_drag_reorder_keeps_unlisted_items_after_the_listed_ones_in_their_own_order() {
        let mut q =
            queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual), ("d", Source::Manual)]);
        let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(q.reorder(&list(&["c", "ghost", "a"])));
        assert_eq!(ids(&q), ["c", "a", "b", "d"]);
        assert!(!q.reorder(&list(&["c", "a"])));
        q.begin("d");
        assert!(q.reorder(&list(&["b", "d", "a"])));
        assert_eq!(ids(&q), ["d", "b", "a", "c"], "the running item stays first");
    }

    #[test]
    fn a_waiting_item_is_removed_and_the_run_ends_when_none_are_left() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
        q.start();
        assert!(q.remove("a").is_some());
        assert!(q.started());
        assert!(q.remove("b").is_some());
        assert!(!q.started(), "the run ends by itself");
        assert!(q.remove("b").is_none());
    }

    #[test]
    fn clear_queue_keeps_the_running_item_a_paused_head_and_background_scans() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background), ("c", Source::Now)]);
        q.add("s", Source::Background, Kind::Scan);
        q.add("m", Source::Manual, Kind::Scan);
        q.start();
        q.begin("a");
        assert_eq!(q.clear(None), ["c", "b", "m"]);
        assert_eq!(ids(&q), ["a", "s"]);
        assert!(q.started(), "the run goes on while its item runs");
        let mut paused = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
        paused.start();
        paused.begin("a");
        paused.set_paused(true);
        finish(&mut paused, "a", true, None);
        assert_eq!(paused.clear(None), ["b"]);
        assert_eq!(ids(&paused), ["a"], "the paused head stays");
        assert!(Queue::default().clear(None).is_empty());
    }

    #[test]
    fn removing_a_list_of_games_skips_the_running_one_and_those_not_listed() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
        q.add("s", Source::Background, Kind::Scan);
        q.begin("a");
        let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(q.clear(Some(&list(&["a", "c", "s", "ghost"]))), ["c", "s"]);
        assert_eq!(ids(&q), ["a", "b"]);
        assert!(q.clear(Some(&[])).is_empty());
    }

    #[test]
    fn pausing_keeps_the_stopped_item_first_and_resuming_lets_it_run_again() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
        q.start();
        q.begin("a");
        assert!(q.set_paused(true));
        finish(&mut q, "a", true, None);
        assert_eq!(ids(&q), ["a", "b"]);
        let a = q.get("a").unwrap().clone();
        assert!(!a.running);
        assert_eq!(q.blocker(&a, &QUIET), Some(Wait::Paused));
        assert_eq!(q.next(&QUIET, free), None);
        q.set_paused(false);
        assert_eq!(q.next(&QUIET, free), Some("a".into()));
    }

    #[test]
    fn nothing_pauses_unless_a_run_is_going() {
        let mut q = queue(&[("a", Source::Manual)]);
        assert!(!q.set_paused(true));
        assert_eq!(q.next(&IDLE, free), None);
    }

    #[test]
    fn an_item_something_else_interrupted_earlier_is_not_kept_first() {
        let mut q = queue(&[("a", Source::Background), ("b", Source::Manual)]);
        q.begin("a");
        finish(&mut q, "a", true, None);
        assert_eq!(q.state_json(&QUIET, None, free, plain)["head"], Value::Null);
        let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(q.reorder(&list(&["b", "a"])));
        assert_eq!(ids(&q), ["b", "a"]);
    }

    #[test]
    fn the_paused_head_stays_first_through_reorders_and_now_requests() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
        q.start();
        q.begin("a");
        q.set_paused(true);
        finish(&mut q, "a", true, None);
        assert_eq!(q.state_json(&QUIET, None, free, plain)["head"], "a");
        let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        q.reorder(&list(&["c", "b"]));
        assert_eq!(ids(&q), ["a", "c", "b"], "the page sends the waiting items without the head");
        assert!(q.reorder(&list(&["b", "c"])));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        q.add("n", Source::Now, Kind::Compile);
        q.add("c", Source::Now, Kind::Compile);
        assert_eq!(ids(&q), ["a", "n", "c", "b"]);
        let (at, item) = q.remove("b").unwrap();
        q.restore(0, item);
        assert_eq!(ids(&q)[0], "a", "an item put back after a launch never goes above the head");
        assert_eq!(at, 3);
        q.set_paused(false);
        assert_eq!(q.next(&QUIET, free), Some("a".into()), "Resume runs the head");
    }

    #[test]
    fn an_item_stopped_for_a_game_stays_queued_and_waits_for_it() {
        let mut q = queue(&[("a", Source::Background)]);
        q.begin("a");
        finish(&mut q, "a", true, None);
        let a = q.get("a").unwrap().clone();
        let playing = Conditions { game_running: true, ..IDLE };
        assert_eq!(q.blocker(&a, &playing), Some(Wait::Game));
        assert_eq!(q.blocker(&a, &QUIET), Some(Wait::Idle));
        assert_eq!(q.blocker(&a, &IDLE), None);
    }

    #[test]
    fn waiting_items_say_why_they_are_not_running() {
        let mut q = queue(&[("m", Source::Manual), ("b", Source::Background)]);
        let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
        assert_eq!(q.blocker(&get(&q, "m"), &IDLE), Some(Wait::Start));
        assert_eq!(q.blocker(&get(&q, "b"), &QUIET), Some(Wait::Idle));
        assert_eq!(q.blocker(&get(&q, "b"), &IDLE), None);
        q.start();
        let playing = Conditions { game_running: true, ..QUIET };
        assert_eq!(q.blocker(&get(&q, "m"), &playing), Some(Wait::Game));
        assert_eq!(q.blocker(&get(&q, "b"), &QUIET), None);
    }

    #[test]
    fn an_item_behind_the_running_one_or_held_by_its_download_says_so() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
        let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
        let downloading = |id: &str| (id == "c").then_some(Wait::Busy);
        assert_eq!(q.waiting_for(&get(&q, "b"), &QUIET, downloading), Some(Wait::Start), "a manual item before Start");
        q.start();
        q.begin("a");
        assert_eq!(q.waiting_for(&get(&q, "a"), &QUIET, downloading), None, "the running item doesn't wait");
        assert_eq!(q.waiting_for(&get(&q, "b"), &QUIET, downloading), Some(Wait::Turn));
        assert_eq!(q.waiting_for(&get(&q, "c"), &QUIET, downloading), Some(Wait::Busy));
        let playing = Conditions { game_running: true, ..QUIET };
        assert_eq!(q.waiting_for(&get(&q, "c"), &playing, downloading), Some(Wait::Game));
        q.set_paused(true);
        assert_eq!(q.waiting_for(&get(&q, "c"), &playing, downloading), Some(Wait::Paused));
        let idle = queue(&[("z", Source::Background)]);
        let z = get(&idle, "z");
        assert_eq!(idle.waiting_for(&z, &QUIET, free), Some(Wait::Idle), "a background compile outside idle");
        assert_eq!(idle.waiting_for(&z, &IDLE, free), Some(Wait::Turn));
    }

    #[test]
    fn an_item_held_back_says_whether_it_is_turned_off_busy_or_waiting_for_a_card() {
        let mut q = queue(&[
            ("off", Source::Manual),
            ("busy", Source::Manual),
            ("card", Source::Manual),
            ("d", Source::Manual),
        ]);
        q.start();
        let held = |id: &str| match id {
            "off" => Some(Wait::Disabled),
            "busy" => Some(Wait::Busy),
            "card" => Some(Wait::NoCard),
            _ => None,
        };
        let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
        assert_eq!(q.waiting_for(&get(&q, "off"), &QUIET, held), Some(Wait::Disabled));
        assert_eq!(q.waiting_for(&get(&q, "busy"), &QUIET, held), Some(Wait::Busy));
        assert_eq!(q.waiting_for(&get(&q, "card"), &QUIET, held), Some(Wait::NoCard));
        assert_eq!(q.next(&QUIET, held), Some("d".into()), "only the item nothing holds back runs");
        let json = q.state_json(&QUIET, None, held, plain);
        let waits: Vec<_> = (0..4).map(|at| json["items"][at]["waitingFor"].as_str().map(str::to_string)).collect();
        assert_eq!(waits, [Some("disabled".into()), Some("busy".into()), Some("noCard".into()), Some("turn".into())]);
        let playing = Conditions { game_running: true, ..QUIET };
        assert_eq!(q.waiting_for(&get(&q, "card"), &playing, held), Some(Wait::Game), "a running game is said first");
    }

    #[test]
    fn the_page_is_told_whether_the_persons_run_is_started_not_whether_something_runs() {
        let mut now = queue(&[("n", Source::Now)]);
        now.begin("n");
        assert_eq!(now.state_json(&QUIET, None, free, plain)["started"], false, "only a now item runs");
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
        q.start();
        q.begin("a");
        finish(&mut q, "a", true, None);
        let playing = Conditions { game_running: true, ..QUIET };
        let waits = |json: &Value| [0, 1].map(|at| json["items"][at]["waitingFor"].as_str().map(str::to_string));
        let json = q.state_json(&playing, None, |id| (id == "b").then_some(Wait::Busy), plain);
        assert_eq!(json["started"], true, "a started run that waits for a game");
        assert_eq!(waits(&json), [Some("game".into()), Some("game".into())]);
        let json = q.state_json(&QUIET, None, |id| (id == "b").then_some(Wait::Busy), plain);
        assert_eq!(waits(&json), [Some("turn".into()), Some("busy".into())]);
    }

    #[test]
    fn the_finished_list_is_newest_first_capped_and_one_entry_per_game() {
        let mut q = Queue::default();
        for n in 0..FINISHED_KEEP + 10 {
            q.record(entry(&format!("g{n}"), Ended::Done));
        }
        assert_eq!(q.finished.len(), FINISHED_KEEP);
        assert_eq!(q.finished[0].game_id, format!("g{}", FINISHED_KEEP + 9));
        q.record(entry("g59", Ended::Failed));
        assert_eq!(q.finished.len(), FINISHED_KEEP);
        assert_eq!(q.finished[0].ended, Ended::Failed);
        q.add("g59", Source::Manual, Kind::Compile);
        assert!(q.finished.iter().all(|f| f.game_id != "g59"), "queueing a game again clears its old entry");
    }

    #[test]
    fn finishing_an_item_records_it_and_removes_it() {
        let mut q = queue(&[("a", Source::Now)]);
        q.begin("a");
        finish(&mut q, "a", false, Some(entry("a", Ended::Unsupported)));
        assert!(ids(&q).is_empty());
        assert_eq!(q.finished[0].ended, Ended::Unsupported);
    }

    #[test]
    fn adding_again_promotes_the_source_and_a_compile_replaces_a_scan() {
        let mut q = Queue::default();
        assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::New));
        assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::Same));
        assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Promoted));
        assert_eq!(q.get("a").map(|i| (i.source, i.kind)), Some((Source::Manual, Kind::Compile)));
        assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::Same));
        assert_eq!(q.get("a").map(|i| i.kind), Some(Kind::Compile));
        q.add("b", Source::Manual, Kind::Compile);
        assert!(matches!(q.add("b", Source::Now, Kind::Compile), Added::Promoted));
        assert_eq!(ids(&q), ["b", "a"]);
        q.begin("b");
        assert!(matches!(q.add("b", Source::Now, Kind::Compile), Added::Same));
    }

    #[test]
    fn a_request_for_a_running_background_item_promotes_it_so_it_is_not_yielded() {
        let mut q = Queue::default();
        q.add("a", Source::Background, Kind::Compile);
        q.begin("a");
        assert!(matches!(q.add("a", Source::Background, Kind::Compile), Added::Same));
        assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Promoted));
        assert_eq!(q.get("a").map(|i| i.source), Some(Source::Manual));
        assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
        assert_eq!(q.get("a").map(|i| i.source), Some(Source::Now));
        assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Same), "a source never goes down");
    }

    #[test]
    fn moving_up_a_running_background_compile_restarts_it_once_at_full_speed() {
        let mut q = Queue::default();
        q.add("a", Source::Background, Kind::Compile);
        let job = q.begin("a").unwrap().job;
        assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
        let (bg, now, manual) = (Source::Background, Source::Now, Source::Manual);
        assert!(promotion_restarts(bg, now, q.started(), true, None), "still preparing, or no speed yet");
        assert!(promotion_restarts(bg, now, false, true, Some(31.0)));
        assert!(!promotion_restarts(bg, now, false, true, Some(20.0)), "it ends soon anyway");
        assert!(!promotion_restarts(bg, now, false, false, None), "already at full speed");
        assert!(!promotion_restarts(bg, manual, false, true, None), "it would wait for Start");
        assert!(promotion_restarts(bg, manual, true, true, None));
        q.finish("a", job, true, false, None);
        assert_eq!(q.next(&QUIET, |_| None).as_deref(), Some("a"), "the kept item runs again straight away");
        q.begin("a");
        let source = q.get("a").map(|i| i.source).unwrap();
        assert_eq!(source, Source::Now);
        assert!(!promotion_restarts(source, Source::Now, true, true, None), "a restart happens once");
    }

    #[test]
    fn a_scan_request_never_touches_an_item_that_compiles() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background), ("c", Source::Manual)]);
        assert!(matches!(q.add("b", Source::Now, Kind::Scan), Added::Same));
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert_eq!(q.get("b").map(|i| (i.source, i.kind)), Some((Source::Background, Kind::Compile)));
        q.begin("c");
        assert!(matches!(q.add("c", Source::Now, Kind::Scan), Added::Same));
        assert_eq!(q.get("c").map(|i| i.source), Some(Source::Manual));
        let mut scans = Queue::default();
        scans.add("s", Source::Background, Kind::Scan);
        assert!(matches!(scans.add("s", Source::Now, Kind::Scan), Added::Promoted));
    }

    #[test]
    fn a_job_that_was_replaced_cannot_remove_the_item_that_took_its_place() {
        let mut q = queue(&[("a", Source::Manual)]);
        let job = q.begin("a").unwrap().job;
        q.remove("a");
        q.add("a", Source::Manual, Kind::Compile);
        q.finish("a", job, false, false, Some(entry("a", Ended::Stopped)));
        assert_eq!(ids(&q), ["a"], "the new item stays");
        assert!(q.finished.is_empty());
        let again = q.begin("a").unwrap().job;
        assert_ne!(again, job);
        q.finish("a", again, true, false, None);
        assert!(!q.get("a").unwrap().running);
        let gone = q.remove("a");
        assert!(gone.is_some());
        q.finish("a", again, false, false, Some(entry("a", Ended::Stopped)));
        assert_eq!(q.finished.len(), 1, "a stopped job whose item was taken out is still listed");
    }

    #[test]
    fn an_item_taken_out_for_a_launch_goes_back_to_its_place_with_its_source() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Background)]);
        let (at, item) = q.remove("b").unwrap();
        assert_eq!(at, 1);
        q.restore(at, item);
        assert_eq!(ids(&q), ["a", "b", "c"]);
        assert_eq!(q.get("b").map(|i| (i.source, i.kind)), Some((Source::Manual, Kind::Compile)));
        let (_, item) = q.remove("a").unwrap();
        q.begin("c");
        q.restore(0, item);
        assert_eq!(ids(&q), ["c", "a", "b"], "never above the running item");
        let (at, item) = q.remove("b").unwrap();
        q.add("b", Source::Now, Kind::Compile);
        assert!(matches!(q.restore(at, item), Added::Same));
    }

    #[test]
    fn a_run_with_only_now_items_left_ends() {
        let mut q = queue(&[("a", Source::Manual)]);
        q.add("n", Source::Now, Kind::Compile);
        q.start();
        q.begin("a");
        finish(&mut q, "a", false, None);
        assert!(!q.started());
        assert_eq!(q.next(&QUIET, free), Some("n".into()));
    }

    #[test]
    fn the_state_the_page_reads_lists_items_with_why_they_wait() {
        let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
        q.begin("a");
        q.record(entry("z", Ended::Scanned));
        let sized = CacheSize { bytes: Some(1), estimate: Some(30), growth: Some(20), capped: true };
        let json = q.state_json(&QUIET, None, free, |item| match item.game_id.as_str() {
            "a" => (Some(10.0), sized),
            _ => plain(item),
        });
        assert_eq!((&json["items"][0]["cacheBytes"], &json["items"][0]["cacheEstimate"]), (&json!(1), &json!(30)));
        assert_eq!((&json["items"][0]["cacheGrowth"], &json["items"][1]["cacheGrowth"]), (&json!(20), &Value::Null));
        assert_eq!((&json["items"][0]["cacheCapped"], &json["items"][1]["cacheCapped"]), (&json!(true), &json!(false)));
        assert_eq!(json["started"], false);
        assert_eq!(json["paused"], false);
        assert_eq!(json["totalEstimateSecs"], 10.0);
        assert_eq!(json["items"][0]["running"], true);
        assert_eq!(json["items"][0]["waitingFor"], Value::Null);
        assert_eq!(json["items"][1]["source"], "background");
        assert_eq!(json["items"][1]["waitingFor"], "idle");
        assert_eq!(json["items"][1]["estimateSecs"], Value::Null);
        assert_eq!(json["finished"][0]["outcome"], "scanned");
        let held = q.state_json(&QUIET, Some(("a", Wait::Paused)), free, plain);
        assert_eq!((&held["items"][0]["running"], &held["items"][0]["waitingFor"]), (&json!(true), &json!("paused")));
        assert_eq!(held["items"][1]["waitingFor"], "idle", "only the suspended item reads as paused");
        assert_eq!(q.state_json(&QUIET, Some(("b", Wait::Paused)), free, plain)["items"][1]["waitingFor"], "idle");
        let short = q.state_json(&QUIET, Some(("a", Wait::Disk)), free, plain);
        assert_eq!(short["items"][0]["waitingFor"], "disk", "a compile held for disk space says so");
    }

    #[test]
    fn an_item_is_picked_exactly_when_nothing_blocks_it() {
        assert!(Source::Background < Source::Manual && Source::Manual < Source::Now, "a source is promoted upwards");
        let flags = [(false, false), (false, true), (true, false), (true, true)];
        for source in [Source::Background, Source::Manual, Source::Now] {
            for kind in [Kind::Compile, Kind::Scan] {
                let triples = flags.iter().flat_map(|a| [false, true].map(|b| (*a, b)));
                for ((game_running, idle_compile), on_battery) in triples {
                    for (started, paused) in flags {
                        let c = Conditions { game_running, idle_long: idle_compile, idle_off: Vec::new(), on_battery };
                        let mut q = Queue::default();
                        q.add("a", source, kind);
                        q.started = started;
                        q.paused = paused;
                        let item = q.get("a").unwrap().clone();
                        let allowed = match source {
                            Source::Now => true,
                            Source::Manual => started,
                            Source::Background => started || (idle_compile && !on_battery),
                        };
                        let runs = allowed && !paused && !game_running;
                        let case = format!("{source:?} {kind:?} {c:?} started {started} paused {paused}");
                        assert_eq!(q.blocker(&item, &c).is_none(), runs, "{case}");
                        assert_eq!(q.next(&c, free).is_some(), runs, "{case}");
                        assert!(q.waiting_for(&item, &c, free).is_some(), "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn items_run_as_soon_as_the_game_closes_and_background_work_waits_while_on_battery() {
        let mut q = queue(&[("bd2", Source::Manual), ("hsr", Source::Manual), ("bg", Source::Background)]);
        q.add("now", Source::Now, Kind::Compile);
        let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
        let playing = Conditions { game_running: true, ..IDLE };
        assert_eq!(q.blocker(&get(&q, "bg"), &playing), Some(Wait::Game));
        assert_eq!(q.blocker(&get(&q, "bg"), &IDLE), None, "nothing to wait for once it closed");
        q.start();
        assert_eq!(q.waiting_for(&get(&q, "bd2"), &playing, free), Some(Wait::Game));
        assert_eq!(q.waiting_for(&get(&q, "hsr"), &IDLE, free), Some(Wait::Turn));
        assert_eq!(q.next(&IDLE, free), Some("now".into()));
        q.remove("now");
        assert_eq!(q.next(&IDLE, free), Some("bd2".into()));
        let battery = Conditions { on_battery: true, ..IDLE };
        assert_eq!(q.blocker(&get(&q, "bg"), &battery), None, "the person's run goes on on battery");
        q.started = false;
        assert_eq!(q.waiting_for(&get(&q, "bg"), &battery, free), Some(Wait::Battery));
        assert_eq!(q.waiting_for(&get(&q, "bg"), &Conditions { on_battery: true, ..QUIET }, free), Some(Wait::Battery));
        assert_eq!(q.state_json(&battery, None, free, plain)["items"][2]["waitingFor"], "battery");
    }

    #[test]
    fn a_background_compile_runs_when_idle_only_while_the_setting_is_when_idle_and_a_scan_runs_either_way() {
        let mut q = queue(&[("bd2", Source::Background), ("hsr", Source::Background)]);
        let others_ask = Conditions { idle_off: vec!["hsr".into()], ..IDLE };
        assert_eq!(q.next(&others_ask, free), Some("bd2".into()));
        let bd2_off = Conditions { idle_off: vec!["bd2".into()], ..IDLE };
        assert_eq!(q.next(&bd2_off, free), Some("hsr".into()));
        assert_eq!(q.blocker(&q.get("bd2").unwrap().clone(), &bd2_off), Some(Wait::Idle));
        assert_eq!(q.next(&Conditions { idle_off: vec!["bd2".into()], ..QUIET }, free), None, "not idle long enough");
        q.start();
        assert_eq!(q.next(&bd2_off, free), Some("bd2".into()), "the person's run takes it anyway");
        let mut scans = Queue::default();
        scans.add("s", Source::Background, Kind::Scan);
        let all_off = Conditions { idle_off: vec!["s".into()], ..IDLE };
        assert_eq!(scans.next(&all_off, free), Some("s".into()), "a scan compiles nothing, so it runs when idle");
        assert_eq!(scans.next(&Conditions { idle_off: vec!["s".into()], ..QUIET }, free), None);
    }

    #[test]
    fn compile_now_for_several_games_queues_them_in_order_behind_the_now_items_already_waiting() {
        let mut inner = Inner::default();
        inner.queue.add("m", Source::Manual, Kind::Compile);
        inner.queue.add("n", Source::Now, Kind::Compile);
        assert!(add_now(&mut inner, &["c", "a", "b"]));
        assert_eq!(ids(&inner.queue), ["n", "c", "a", "b", "m"]);
        assert!(!add_now(&mut inner, &["a"]), "already asked for");
        assert!(add_now(&mut inner, &["m", "z"]));
        assert_eq!(ids(&inner.queue), ["n", "c", "a", "b", "m", "z"], "a promoted item joins the end of the now items");
        inner.queue.add("bg", Source::Background, Kind::Compile);
        assert!(
            matches!(inner.queue.add("bg", Source::Background, Kind::Compile), Added::Same),
            "a trigger adds it once"
        );
    }

    #[test]
    fn a_compile_asked_for_during_the_games_scan_runs_right_after_it() {
        let mut q = queue(&[("a", Source::Manual)]);
        q.add("s", Source::Background, Kind::Scan);
        let job = q.begin("s").unwrap().job;
        assert!(matches!(q.add("s", Source::Background, Kind::Scan), Added::Same), "a scan request changes nothing");
        assert!(matches!(q.add("s", Source::Now, Kind::Compile), Added::Promoted));
        assert!(matches!(q.add("s", Source::Now, Kind::Compile), Added::Same));
        assert!(matches!(q.add("s", Source::Now, Kind::Scan), Added::Same), "it compiles now");
        let json = &q.state_json(&QUIET, None, free, plain)["items"][0];
        assert_eq!((json["kind"].as_str(), json["thenCompile"].as_bool()), (Some("scan"), Some(true)));
        q.finish("s", job, false, false, Some(entry("s", Ended::Scanned)));
        let s = q.get("s").unwrap().clone();
        assert_eq!((s.kind, s.source, s.running, s.then_compile), (Kind::Compile, Source::Now, false, false));
        assert_eq!(ids(&q), ["s", "a"], "first among the waiting items");
        assert!(q.finished.is_empty(), "it is still queued");
        assert_eq!(q.next(&QUIET, free), Some("s".into()));
    }

    #[test]
    fn a_compile_that_follows_a_scan_goes_when_the_scan_is_dropped_or_removed() {
        let mut dropped = Queue::default();
        dropped.add("s", Source::Background, Kind::Scan);
        let job = dropped.begin("s").unwrap().job;
        dropped.add("s", Source::Manual, Kind::Compile);
        dropped.finish("s", job, false, true, Some(entry("s", Ended::Stopped)));
        assert!(dropped.get("s").is_none(), "a settings change took it out");
        let mut removed = Queue::default();
        removed.add("s", Source::Background, Kind::Scan);
        let job = removed.begin("s").unwrap().job;
        removed.add("s", Source::Manual, Kind::Compile);
        removed.remove("s");
        removed.finish("s", job, false, true, Some(entry("s", Ended::Stopped)));
        assert!(removed.get("s").is_none());
        let mut stopped = Queue::default();
        stopped.add("s", Source::Background, Kind::Scan);
        let job = stopped.begin("s").unwrap().job;
        stopped.add("s", Source::Manual, Kind::Compile);
        stopped.finish("s", job, true, false, None);
        let s = stopped.get("s").unwrap();
        assert!(s.then_compile && s.kind == Kind::Scan, "a stop for a game keeps the scan and the compile after it");
    }

    #[test]
    fn the_queue_is_saved_and_loads_without_its_run_state() {
        let mut q = queue(&[("bd2", Source::Manual), ("gone", Source::Background)]);
        q.add("hsr", Source::Now, Kind::Scan);
        q.add("arknights", Source::Manual, Kind::Compile);
        q.record(entry("re1999", Ended::Done));
        q.record(entry("gone", Ended::Failed));
        q.record(entry("hsr", Ended::Scanned));
        q.start();
        q.begin("bd2");
        q.set_paused(true);
        q.add("hsr", Source::Now, Kind::Compile);
        let round_trip = |q: &Queue, known: fn(&str) -> bool| {
            let text = serde_json::to_string(&q.saved()).unwrap();
            Queue::from_saved(serde_json::from_str(&text).unwrap(), known)
        };
        let loaded = round_trip(&q, |id| id != "gone");
        assert_eq!(ids(&loaded), ["bd2", "hsr", "arknights"]);
        assert!(!loaded.started && !loaded.paused && loaded.head.is_none());
        assert!(loaded.items.iter().all(|i| !i.running && i.job == 0));
        assert_eq!(loaded.get("hsr").map(|i| (i.source, i.kind)), Some((Source::Now, Kind::Compile)));
        let finished: Vec<&str> = loaded.finished.iter().map(|f| f.game_id.as_str()).collect();
        assert_eq!(finished, ["hsr", "re1999"]);
        assert_eq!(loaded.finished[0].ended, Ended::Scanned);
        let empty = Queue::from_saved(serde_json::from_str("{}").unwrap(), |_| true);
        assert!(empty.items.is_empty() && empty.finished.is_empty());
    }

    #[test]
    fn adding_games_by_hand_counts_only_the_ones_that_were_not_queued() {
        let mut inner = Inner::default();
        inner.queue.add("c", Source::Background, Kind::Compile);
        assert_eq!(add_manual(&mut inner, &["a", "b", "a"]), (2, true));
        assert_eq!(add_manual(&mut inner, &["a"]), (0, false), "nothing changed");
        assert_eq!(add_manual(&mut inner, &["c"]), (0, true), "a background item is promoted, not added");
        assert_eq!(inner.queue.get("c").map(|i| i.source), Some(Source::Manual));
        assert_eq!(ids(&inner.queue), ["c", "a", "b"]);
        inner.queue.add("s", Source::Background, Kind::Scan);
        inner.queue.begin("s");
        assert_eq!(add_manual(&mut inner, &["s"]), (1, true), "a compile after the running scan counts as added");
        assert_eq!(add_manual(&mut inner, &["s"]), (0, false));
    }

    // ------------ Shader Launch Tests ------------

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

    // ------------ Shader Job Guards Tests ------------

    #[test]
    fn the_game_counts_as_running_by_its_exe_name_unless_the_process_is_peebifys_own_warm_copy() {
        let processes = vec![("explorer.exe".to_string(), 4), ("browndust ii.exe".to_string(), 10)];
        assert!(named_running(&processes, "BrownDust II.EXE", |_| false), "the name match ignores case");
        assert!(!named_running(&processes, "BrownDust II.exe", |pid| pid == 10), "the warm copy is Peebify's");
        assert!(!named_running(&processes, "Arknights.exe", |_| false));
        assert!(!named_running(&processes, "", |_| false));
        let two = vec![("game.exe".to_string(), 10), ("game.exe".to_string(), 20)];
        assert!(named_running(&two, "Game.exe", |pid| pid == 10), "a second copy that isn't the warm still counts");
        assert!(!named_running(&two, "Game.exe", |pid| pid == 10 || pid == 20));
    }

    #[test]
    fn a_running_job_stops_for_its_own_games_file_operation_and_exe_but_not_while_saving_the_cache() {
        let ops = HashMap::from([("hsr", "download"), ("bd2", "repair")]);
        let file_op = |id: &str| ops.get(id).is_some();
        assert_eq!(guard(Phase::Compiling, file_op("bd2"), false, || false), Some(Guard::FileOp));
        assert_eq!(guard(Phase::Scanning, file_op("bd2"), false, || false), Some(Guard::FileOp));
        assert_eq!(guard(Phase::Compiling, file_op("arknights"), false, || true), None, "another game's download");
        assert_eq!(guard(Phase::Compiling, false, true, || true), Some(Guard::Outside));
        assert_eq!(guard(Phase::Compiling, false, true, || false), None);
        assert_eq!(guard(Phase::Compiling, false, false, || panic!("checked only every 5s")), None);
        assert_eq!(guard(Phase::Finishing, true, true, || true), None, "the driver is saving what it compiled");
    }

    #[test]
    fn a_compile_is_held_under_4_gib_free_on_any_drive_it_writes_and_goes_on_at_5() {
        const GIB: u64 = 1 << 30;
        assert!(!short_of_space(false, [4 * GIB, 900 * GIB]), "4 GiB is enough to go on");
        assert!(short_of_space(false, [900 * GIB, 4 * GIB - 1]), "any one drive short holds it");
        assert!(short_of_space(true, [5 * GIB - 1, 900 * GIB]), "held, it waits for a little more than the floor");
        assert!(!short_of_space(true, [5 * GIB, 900 * GIB]));
        assert!(!short_of_space(false, []), "a drive that can't be read holds nothing");
    }

    #[test]
    fn the_drive_checked_is_the_one_a_moved_cache_folder_really_is_on_and_each_folder_is_checked_once() {
        let dir = std::env::temp_dir().join(format!("peebify-guard-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (moved, link, work) = (dir.join("elsewhere").join("DXCache"), dir.join("DXCache"), dir.join("game"));
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let real = |path: &Path| std::fs::canonicalize(path).unwrap();
        assert_eq!(real_folder(&work.join("work").join("warm.pack")), real(&work), "a folder not made yet");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&moved).output();
        if made.is_ok_and(|out| out.status.success()) {
            assert_eq!(real_folder(&link), real(&moved), "the link is followed to where the cache really is");
            let folders = written_folders(Some(link.clone()), Some(moved.clone()), &work);
            assert_eq!(folders, vec![real(&moved), real(&work)], "the same folder reached twice is one");
            let _ = std::fs::remove_dir(&link);
        }
        assert_eq!(written_folders(None, None, &work), vec![real(&work)]);
        assert!(fs_util::free_bytes_for(&real_folder(&work)).is_some_and(|free| free > 0), "and its drive can be read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_background_compile_pauses_as_soon_as_the_person_is_back() {
        assert!(should_yield(Background::Idle, Duration::from_secs(1)));
        assert!(!should_yield(Background::Idle, IDLE_STOP));
        assert!(!should_yield(Background::Ask, Duration::ZERO));
        assert!(!should_yield(Background::Off, Duration::ZERO));
    }

    #[test]
    fn a_background_compile_suspended_for_the_person_carries_on_once_the_pc_is_idle_again() {
        let secs = Duration::from_secs;
        assert!(keeps_yielding(true, Background::Idle, secs(1), false, false), "the person is back");
        assert!(!keeps_yielding(true, Background::Idle, IDLE_STOP, false, false));
        assert!(keeps_yielding(true, Background::Idle, secs(60), false, true), "still not idle long enough");
        assert!(!keeps_yielding(true, Background::Idle, IDLE_START, false, true), "idle again");
        assert!(!keeps_yielding(true, Background::Ask, secs(1), false, true), "the setting changed");
        assert!(!keeps_yielding(false, Background::Idle, secs(1), false, true), "the person started the run");
        assert!(!keeps_yielding(false, Background::Idle, secs(1), false, false));
    }

    #[test]
    fn a_background_compile_that_finished_isnt_paused_while_the_driver_saves_its_cache() {
        assert!(pauses_unbound(Phase::Compiling, true, true), "no compiler bound yet, so it stops and goes on later");
        assert!(!pauses_unbound(Phase::Finishing, true, true), "done, with nothing left to yield");
        assert!(!pauses_unbound(Phase::Compiling, false, true), "the person started the run");
        assert!(!pauses_unbound(Phase::Compiling, true, false));
    }

    #[test]
    fn a_background_compile_gives_way_on_battery_until_the_pc_is_plugged_in_and_idle() {
        let long = IDLE_START + Duration::from_secs(1);
        assert!(keeps_yielding(true, Background::Idle, long, true, false), "the PC switched to battery");
        assert!(keeps_yielding(true, Background::Idle, long, true, true), "still on battery");
        assert!(!keeps_yielding(true, Background::Idle, long, false, true), "plugged in and idle");
        assert!(!keeps_yielding(false, Background::Idle, long, true, false), "the person's own run carries on");
    }

    // ------------ Shader Job Outcomes Tests ------------

    fn ran(kind: Kind, source: Source) -> Ran {
        Ran { kind, source, prelaunch: false, done: 40, total: 100, refused: 3, skipped: 2, secs: 3.0 }
    }

    #[test]
    fn only_a_stopped_job_that_was_asked_to_wait_keeps_its_place_in_the_queue() {
        assert!(keeps_item(true, &Outcome::Stopped));
        assert!(keeps_item(true, &Outcome::Deferred));
        assert!(!keeps_item(false, &Outcome::Stopped));
        assert!(!keeps_item(true, &Outcome::Done));
        assert!(!keeps_item(true, &Outcome::failed(Code::Other, "x")));
    }

    #[test]
    fn every_queued_attempt_leaves_a_finished_entry_with_its_code_kind_and_source() {
        let manual = ran(Kind::Compile, Source::Manual);
        let entry = |outcome: Outcome| finished_entry("zzz", &outcome, &manual, true).map(|f| (f.ended, f.code, f.secs));
        assert_eq!(entry(Outcome::Done), Some((Ended::Done, None, Some(3.0))));
        assert_eq!(entry(Outcome::Nothing), Some((Ended::Nothing, None, Some(3.0))));
        assert_eq!(entry(Outcome::Stopped), Some((Ended::Stopped, None, Some(3.0))));
        let unsupported = entry(Outcome::Unsupported(Unsupported::NeedsRecording));
        assert_eq!(unsupported, Some((Ended::Unsupported, Some("needsRecording".into()), None)));
        let failed = entry(Outcome::failed(Code::CompilerCrashed, "the shader compiler closed partway"));
        assert_eq!(failed, Some((Ended::Failed, Some("compilerCrashed".into()), Some(3.0))), "a code, not the English");
        let blocked = entry(Outcome::failed(Code::StoppedAtStart, "Windows closed the compiler's copy"));
        assert_eq!(blocked.and_then(|entry| entry.1).as_deref(), Some("stoppedAtStart"), "not a compiler crash");
        assert_eq!(Code::LargePages.as_str(), "largePages");
        assert!(entry(Outcome::Deferred).is_none());
        let stopped = finished_entry("zzz", &Outcome::Stopped, &manual, true).unwrap();
        assert_eq!((stopped.kind, stopped.source, stopped.done, stopped.total), (Some(Kind::Compile), Some(Source::Manual), 40, 100));
        assert_eq!((stopped.refused, stopped.skipped, stopped.prelaunch), (3, 2, false));
        let counts = ScanCounts { files: 10, with_shaders: 2, blobs: 759, unreadable: 3 };
        let scan = finished_entry("zzz", &Outcome::Scanned(counts), &ran(Kind::Scan, Source::Background), true).unwrap();
        assert_eq!((scan.ended, scan.scan, scan.kind, scan.source), (Ended::Scanned, Some(counts), Some(Kind::Scan), Some(Source::Background)));
        let json = scan.json();
        assert_eq!((json["kind"].as_str(), json["source"].as_str()), (Some("scan"), Some("background")));
        assert_eq!(json["scan"], json!({ "files": 10, "withShaders": 2, "blobs": 759, "unreadable": 3 }));
        assert!(json.get("reason").is_none());
    }

    #[test]
    fn a_compile_before_launch_only_shows_in_the_list_when_it_did_something() {
        let launch = Ran { prelaunch: true, ..ran(Kind::Compile, Source::Now) };
        assert!(finished_entry("bd2", &Outcome::Done, &launch, false).is_some());
        let failed = finished_entry("bd2", &Outcome::failed(Code::Device, "x"), &launch, false).unwrap();
        assert!(failed.prelaunch && failed.code.as_deref() == Some("device"));
        assert!(finished_entry("bd2", &Outcome::Nothing, &launch, false).is_none());
        assert!(finished_entry("bd2", &Outcome::Unsupported(Unsupported::Gpu), &launch, false).is_none());
        assert!(finished_entry("bd2", &Outcome::Stopped, &launch, false).is_none());
    }

    #[test]
    fn a_failed_state_save_keeps_its_own_code_through_the_saved_finished_list() {
        let outcome = Outcome::failed(Code::StateWrite, "could not save state.json");
        let failed = finished_entry("bd2", &outcome, &ran(Kind::Compile, Source::Manual), true).unwrap();
        assert_eq!(failed.code.as_deref(), Some("stateWrite"));
        assert_ne!(Code::StateWrite.as_str(), Code::PackWrite.as_str());
        let back: Finished = serde_json::from_str(&serde_json::to_string(&failed).unwrap()).unwrap();
        assert_eq!((back.ended, back.code.as_deref()), (Ended::Failed, Some("stateWrite")));
        assert_eq!(back.json()["code"], "stateWrite");
    }

    #[test]
    fn an_entry_saved_before_codes_loads_its_reason_as_the_code() {
        let old: Finished =
            serde_json::from_str(r#"{"gameId":"bd2","ended":"unsupported","reason":"needsRecording","secs":null,"atMs":5}"#)
                .unwrap();
        assert_eq!((old.code.as_deref(), old.kind, old.source, old.scan), (Some("needsRecording"), None, None, None));
        let back: Finished = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(back.code.as_deref(), Some("needsRecording"));
        let entry = Finished::unsupported("bd2", Unsupported::NotDirectX, Kind::Scan);
        assert_eq!((entry.code.as_deref(), entry.kind, entry.source), (Some("notDirectX"), Some(Kind::Scan), Some(Source::Now)));
    }
}
