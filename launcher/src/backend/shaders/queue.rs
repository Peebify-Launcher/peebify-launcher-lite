// ------------ Shader Queue ------------
// The compile queue: games waiting to be scanned or compiled, their sources, the run state and recent results, as plain
// data so every rule tests alone; then what holds it back, how the service changes and saves it, and the page's IPC.

use std::path::Path;
use std::sync::atomic::Ordering;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{err_response, library::game_profiles, ok_response, ok_with, system::process_utils};
use super::cache::CacheSize;
use super::launch::launch_left;
use super::library::write_atomic;
use super::outcome::Finished;
use super::status::{background_mode, game_enabled, precompile_on, shader_game_arg, Background, Unsupported};
use super::{service, Inner, ShaderService, Suspended, IDLE_START};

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
            idle_long: process_utils::idle_time() >= IDLE_START,
            idle_off: idle_off.map(String::from).collect(),
            on_battery: process_utils::on_battery(),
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

#[cfg(test)]
mod tests;
