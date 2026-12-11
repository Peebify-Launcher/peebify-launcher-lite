// ------------ Stores ------------
// The views' state, one store per area, kept together in Stores, and the bits that say which ones a turn changed.
// Seq is the latest-wins order every optimistic write follows.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::BitOr;
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use peebify_ui::Color;
use serde_json::{json, Map, Value};

use crate::backend::system::tray;
use crate::views::actions::{install_ready, is_active_job, warm_install, when_install_ready, GameFilter, PlaytimeRange};
use crate::views::app::{Cx, Screens};
use crate::views::data::{
    base_of, default_value, game_color, GameId, GraphicsApi, ResourceQuality, SettingsCategory, SETTINGS_DEFAULTS,
};
use crate::views::ipc::{
    app_info, apply_active_game, apply_mod_profile, backfill_mod_thumbnails, check_launcher_update, check_mod_updates,
    copy_captures, create_mod_profile, delete_capture, delete_mod_profile, duplicate_mod_profile, get_config_value,
    get_customization, get_game_links, get_game_regions, get_launcher_update_state, get_library, get_loader_settings,
    get_mods_master_enabled, get_mods_status, get_network_status, get_overlay_config, get_overlay_status, get_playtime,
    get_settings, get_wallpaper_media, get_window_maximized, list_captures, list_mod_profiles, list_mods,
    rename_mod_profile, save_game_icon, save_library, save_wallpaper, set_config_value, set_favourite,
    set_mod_profile_members, set_setting, strings, take_whats_new, update_info, updater_auto_install,
    updater_install_and_restart, AppInfo, ApplyProfileResult, AutoInstall, BuildType, CaptureList, CloudStatus,
    Customization, FpsUnlockStatus, GameInfo, GameLinks, GameUpdateVersions, LibraryConfig, LibraryRead, LoaderSetting,
    MediaItem, MediaSlice, ModEntry, ModProfile, ModProfileList, ModProgress, ModSourceKind, ModUpdate, ModsStatus,
    OverlayConfig, OverlayStatus, PendingInstall, PlaytimeData, ProfileCounts, QueueJob, RemoteMedia, ShaderGameStatus,
    ShaderJob, ShaderOverview, ShaderPhase, ShaderQueueState, UpdateInfo, UpdatePhase, UpdateSnapshot,
    VoicePackLanguage, ENDED_PHASES,
};
use crate::views::shader_data::{listed_rates, next_rates, same_queue, RateHistory};
use crate::views::text::{now_ms, t, tv, Arg, TimeFormat};
use crate::views::{assets, text};

// ------------ All Stores ------------
// One per process, shared by every views window, and lent to a turn through `app::with`.

#[derive(Default)]
pub struct Stores {
    pub ui: UiStore,
    pub settings: SettingsStore,
    pub customization: CustomizationStore,
    pub library: LibraryStore,
    pub games: GamesStore,
    pub queue: QueueStore,
    pub downloads: Downloads,
    pub mods: ModsStore,
    pub profiles: ProfilesStore,
    pub modal: ModalStore,
    pub notifications: Notifications,
    pub playtime: PlaytimeStore,
    pub remote: RemoteContent,
    pub media: MediaStore,
    pub session: SessionUiStore,
    pub shaders: ShaderStore,
    pub overlay: OverlayStore,
    pub launcher_update: LauncherUpdateStore,
    pub changed: Changed,
}

// ------------ Changed ------------
// What a turn changed: one bit per store (the launcher update included), plus the loader settings, the FPS unlock state, the language and the shared
// clock. A screen updates when the bits it reads meet these.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed(u32);

impl Changed {
    pub const NONE: Changed = Changed(0);
    pub const UI: Changed = Changed(1);
    pub const SETTINGS: Changed = Changed(1 << 1);
    pub const CUSTOMIZATION: Changed = Changed(1 << 2);
    pub const LIBRARY: Changed = Changed(1 << 3);
    pub const GAMES: Changed = Changed(1 << 4);
    pub const QUEUE: Changed = Changed(1 << 5);
    pub const DOWNLOADS: Changed = Changed(1 << 6);
    pub const MODS: Changed = Changed(1 << 7);
    pub const PROFILES: Changed = Changed(1 << 8);
    pub const LAUNCHER_UPDATE: Changed = Changed(1 << 12);
    pub const MODAL: Changed = Changed(1 << 13);
    pub const NOTIFICATIONS: Changed = Changed(1 << 14);
    pub const PLAYTIME: Changed = Changed(1 << 15);
    pub const REMOTE: Changed = Changed(1 << 16);
    pub const MEDIA: Changed = Changed(1 << 17);
    pub const SESSION: Changed = Changed(1 << 18);
    pub const SHADERS: Changed = Changed(1 << 19);
    pub const OVERLAY: Changed = Changed(1 << 20);
    pub const LOADER: Changed = Changed(1 << 21);
    pub const FPS: Changed = Changed(1 << 22);
    pub const LANGUAGE: Changed = Changed(1 << 23);
    pub const NOW: Changed = Changed(1 << 24);

    // Adds the given change bits to this set.
    pub fn insert(&mut self, other: Changed) {
        self.0 |= other.0;
    }

    // Tells whether this set shares at least one bit with the other.
    pub fn meets(self, other: Changed) -> bool {
        self.0 & other.0 != 0
    }

    // Empties the set so the next turn starts with nothing changed.
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

impl BitOr for Changed {
    type Output = Changed;

    // Returns the union of both sets of change bits.
    fn bitor(self, other: Changed) -> Changed {
        Changed(self.0 | other.0)
    }
}

// ------------ Seq ------------
// Latest-wins writes per key: a write applies at once and takes the next number; its reply rolls back only while it
// is still the newest write of its key, and a success confirms only when it is newer than the last confirmed one.

pub struct Seq<K> {
    writes: u64,
    pending: HashMap<K, u64>,
    confirmed: HashMap<K, u64>,
}

impl<K> Default for Seq<K> {
    // Starts with no writes made, none waiting and none confirmed.
    fn default() -> Self {
        Self { writes: 0, pending: HashMap::new(), confirmed: HashMap::new() }
    }
}

impl<K: Eq + Hash> Seq<K> {
    // Records a new write for the key and returns its number, the newest so far.
    pub fn begin(&mut self, key: K) -> u64 {
        self.writes += 1;
        self.pending.insert(key, self.writes);
        self.writes
    }

    // Tells whether a reply is for the key's newest write, and stops waiting on it if so.
    pub fn settle(&mut self, key: &K, n: u64) -> bool {
        let newest = self.pending.get(key) == Some(&n);
        if newest {
            self.pending.remove(key);
        }
        newest
    }

    // Tells whether the key still has a write waiting for its reply.
    pub fn pending(&self, key: &K) -> bool {
        self.pending.contains_key(key)
    }

    // Confirms a write only when it is newer than the last confirmed one for the key.
    pub fn confirm(&mut self, key: K, n: u64) -> bool {
        let newer = self.confirmed.get(&key).is_none_or(|&last| n > last);
        if newer {
            self.confirmed.insert(key, n);
        }
        newer
    }
}

// ------------ Game Stores ------------
// What each game is doing: installed, running or waiting, the live download queue and finished jobs, the shader
// jobs and overview, and the playtime totals and sessions.

// ------------ Games Store ------------
// Which games are installed, running, launching, waiting on an install, or have an update available, and what the
// FPS unlock is doing in each running game.

// ------------ The Store ------------
// Launching ends once a game runs; a game no longer installed drops its update state. A read of the running games
// answers for the moment it was asked, so a start or stop heard since then wins over it.

#[derive(Default)]
pub struct GamesStore {
    pub running: Vec<GameId>,
    pub launching: Vec<GameId>,
    pub launching_via_steam: Vec<GameId>,
    pub installed: Vec<GameId>,
    pub pending_installs: HashMap<GameId, PendingInstall>,
    pub quality_switches: HashMap<GameId, ResourceQuality>,
    pub updates: Vec<GameId>,
    pub update_versions: HashMap<GameId, GameUpdateVersions>,
    pub fps_unlock: HashMap<GameId, FpsUnlockStatus>,
    running_epoch: u64,
}

impl GamesStore {
    // Sets the running games, ending launching for any now running, and tells whether anything changed.
    pub fn set_running(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.running != ids
            || self.launching.iter().any(|id| ids.contains(id))
            || self.launching_via_steam.iter().any(|id| ids.contains(id));
        self.launching.retain(|id| !ids.contains(id));
        self.launching_via_steam.retain(|id| !ids.contains(id));
        self.running = ids;
        changed
    }

    // Marks a game as launching or not, and whether through Steam, and tells whether that changed.
    pub fn set_launching(&mut self, id: GameId, launching: bool, via_steam: bool) -> bool {
        let before = (self.launching.clone(), self.launching_via_steam.clone());
        if launching {
            if !self.launching.contains(&id) {
                self.launching.push(id);
            }
        } else {
            self.launching.retain(|known| *known != id);
        }
        if launching && via_steam {
            if !self.launching_via_steam.contains(&id) {
                self.launching_via_steam.push(id);
            }
        } else {
            self.launching_via_steam.retain(|known| *known != id);
        }
        before != (self.launching.clone(), self.launching_via_steam.clone())
    }

    // Sets the installed games, dropping the update state of games no longer installed.
    pub fn set_installed(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.installed != ids
            || self.updates.iter().any(|id| !ids.contains(id))
            || self.update_versions.keys().any(|id| !ids.contains(id));
        self.updates.retain(|id| ids.contains(id));
        self.update_versions.retain(|id, _| ids.contains(id));
        self.installed = ids;
        changed
    }

    // Sets whether a game has an update, keeping known versions until the update goes away.
    pub fn set_update(&mut self, id: GameId, available: bool, versions: Option<GameUpdateVersions>) -> bool {
        let before = (self.updates.clone(), self.update_versions.get(&id).cloned());
        match versions {
            Some(versions) => {
                self.update_versions.insert(id, versions);
            }
            None if !available => {
                self.update_versions.remove(&id);
            }
            None => {}
        }
        if available {
            if !self.updates.contains(&id) {
                self.updates.push(id);
            }
        } else {
            self.updates.retain(|known| *known != id);
        }
        before != (self.updates.clone(), self.update_versions.get(&id).cloned())
    }

    // Takes the listed games' installs, pending installs and quality switches, telling if any changed.
    pub fn apply_listed(&mut self, games: &[GameInfo]) -> bool {
        let installed: Vec<GameId> = games.iter().filter(|g| g.installed).map(|g| g.id).collect();
        let pending: HashMap<GameId, PendingInstall> =
            games.iter().filter_map(|g| Some((g.id, g.pending_install.clone()?))).collect();
        let switches: HashMap<GameId, ResourceQuality> =
            games.iter().filter(|g| g.installed).filter_map(|g| Some((g.id, g.quality_switch?))).collect();
        let mut changed = self.set_installed(installed);
        changed |= self.pending_installs != pending || self.quality_switches != switches;
        self.pending_installs = pending;
        self.quality_switches = switches;
        changed
    }

    // Adds a game to the running ones and moves the epoch on so older running reads lose.
    pub fn started(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let mut running = self.running.clone();
        if !running.contains(&id) {
            running.push(id);
        }
        self.set_running(running)
    }

    // Takes one game or every game off the running list and drops its FPS unlock state.
    pub fn stopped(&mut self, id: Option<GameId>) -> bool {
        self.running_epoch += 1;
        let running = match id {
            Some(id) => self.running.iter().copied().filter(|known| *known != id).collect(),
            None => Vec::new(),
        };
        let fps = id.is_some_and(|id| self.fps_unlock.remove(&id).is_some());
        self.set_running(running) | fps
    }

    // Takes a game off both the running and launching lists after its launch failed.
    pub fn launch_failed(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let running = self.running.iter().copied().filter(|known| *known != id).collect();
        self.set_running(running) | self.set_launching(id, false, false)
    }

    // Returns the running epoch to pass along with a read of the running games.
    pub fn seed_epoch(&self) -> u64 {
        self.running_epoch
    }

    // Takes a read of the running games only if no start or stop was heard since it was asked.
    pub fn seeded(&mut self, epoch: u64, ids: Vec<GameId>) -> bool {
        epoch == self.running_epoch && self.set_running(ids)
    }

    // Keeps a running game's FPS unlock status, ignoring an unknown game.
    pub fn set_fps_unlock(&mut self, status: FpsUnlockStatus) -> bool {
        let Ok(id) = status.game_id.parse::<GameId>() else {
            return false;
        };
        let changed = self.fps_unlock.get(&id) != Some(&status);
        self.fps_unlock.insert(id, status);
        changed
    }
}

// ------------ Changes ------------
// The writes the events and the launch button make, each marking the games bit (and the FPS bit) when it changed.

// Marks the games as changed when something changed.
fn mark_games(stores: &mut Stores, changed: bool) {
    if changed {
        stores.changed.insert(Changed::GAMES);
    }
}

// Records that a game started and marks the games changed.
pub fn game_started(stores: &mut Stores, id: GameId) {
    let changed = stores.games.started(id);
    mark_games(stores, changed);
}

// Records that a game or every game stopped, marking the FPS unlock changed when it had one.
pub fn game_stopped(stores: &mut Stores, id: Option<GameId>) {
    let had_fps = id.is_some_and(|id| stores.games.fps_unlock.contains_key(&id));
    let changed = stores.games.stopped(id);
    mark_games(stores, changed);
    if had_fps {
        stores.changed.insert(Changed::FPS);
    }
}

// Records that a game's launch failed and marks the games changed.
pub fn launch_failed(stores: &mut Stores, id: GameId) {
    let changed = stores.games.launch_failed(id);
    mark_games(stores, changed);
}

// Marks a game as launching or not and marks the games changed.
pub fn set_launching(stores: &mut Stores, id: GameId, launching: bool, via_steam: bool) {
    let changed = stores.games.set_launching(id, launching, via_steam);
    mark_games(stores, changed);
}

// Sets whether a game has an update and marks the games changed.
pub fn set_update(stores: &mut Stores, id: GameId, available: bool, versions: Option<GameUpdateVersions>) {
    let changed = stores.games.set_update(id, available, versions);
    mark_games(stores, changed);
}

// Takes the listed games from the backend and marks the games changed.
pub fn apply_listed(stores: &mut Stores, games: &[GameInfo]) {
    let changed = stores.games.apply_listed(games);
    mark_games(stores, changed);
}

// Takes a read of the running games unless a newer start or stop already won.
pub fn seed_running(stores: &mut Stores, epoch: u64, ids: Vec<GameId>) {
    let changed = stores.games.seeded(epoch, ids);
    mark_games(stores, changed);
}

// Keeps a game's FPS unlock status and marks it changed.
pub fn fps_unlock_status(stores: &mut Stores, status: FpsUnlockStatus) {
    if stores.games.set_fps_unlock(status) {
        stores.changed.insert(Changed::FPS);
    }
}

// ------------ Queue Store ------------
// The live download queue as last sent by the backend, minus updates that changed nothing, and the watches that tell
// whether a job a call asked for has reached the queue.

pub type OnQueued = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens)>;

// Tells whether two queue jobs match in every field a screen shows.
pub fn job_equals(a: &QueueJob, b: &QueueJob) -> bool {
    a.id == b.id
        && a.game_id == b.game_id
        && a.kind == b.kind
        && a.base_kind == b.base_kind
        && a.phase == b.phase
        && a.total == b.total
        && a.downloaded == b.downloaded
        && a.percent == b.percent
        && a.speed == b.speed
        && a.network_speed == b.network_speed
        && a.disk_speed == b.disk_speed
        && a.eta_secs == b.eta_secs
        && a.paused == b.paused
        && a.parked == b.parked
        && a.waiting_network == b.waiting_network
        && a.network_parked == b.network_parked
        && a.held_for_game == b.held_for_game
        && a.checking == b.checking
        && a.message == b.message
        && a.warning == b.warning
        && a.error == b.error
        && a.error_code == b.error_code
        && a.freed_bytes == b.freed_bytes
        && a.freed_files == b.freed_files
}

// Tells whether two job lists hold equal jobs in the same order.
fn jobs_equal(a: &[QueueJob], b: &[QueueJob]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| job_equals(a, b))
}

// Tells whether the queue holds an unfinished job of the game and one of the given kinds.
fn ours(jobs: &[QueueJob], game_id: &str, kinds: &[&str]) -> bool {
    jobs.iter().any(|job| {
        job.game_id == game_id
            && kinds.contains(&job.base_kind_or_kind())
            && !ENDED_PHASES.contains(&job.phase.as_str())
    })
}

// ------------ Watches ------------
// Set before a call that queues a job, taken (handing back its callback) when a job of that game and kind first shows
// up unfinished. A job already queued when the watch began is not the call's own, so no watch is kept for it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchId(u64);

struct Watch {
    id: u64,
    game_id: String,
    kinds: &'static [&'static str],
    taken: bool,
    on_queued: Option<OnQueued>,
}

pub struct JobsSet {
    pub changed: bool,
    pub queued: Vec<OnQueued>,
}

#[derive(Default)]
pub struct QueueStore {
    pub jobs: Vec<QueueJob>,
    pub hydrated: bool,
    watches: Vec<Watch>,
    made: u64,
}

impl QueueStore {
    // Stores a new job list unless it changed nothing, and hands back the callbacks of watches it took.
    pub fn set_jobs(&mut self, jobs: Vec<QueueJob>) -> JobsSet {
        if self.hydrated && jobs_equal(&self.jobs, &jobs) {
            return JobsSet { changed: false, queued: Vec::new() };
        }
        self.jobs = jobs;
        self.hydrated = true;
        let mut queued = Vec::new();
        for watch in &mut self.watches {
            if watch.taken || !ours(&self.jobs, &watch.game_id, watch.kinds) {
                continue;
            }
            watch.taken = true;
            queued.extend(watch.on_queued.take());
        }
        JobsSet { changed: true, queued }
    }

    // Starts watching for the game's next job of the given kinds, skipped when one is already queued.
    pub fn watch(&mut self, game_id: &str, kinds: &'static [&'static str], on_queued: Option<OnQueued>) -> WatchId {
        self.made += 1;
        let id = WatchId(self.made);
        if !ours(&self.jobs, game_id, kinds) {
            self.watches.push(Watch { id: id.0, game_id: game_id.to_string(), kinds, taken: false, on_queued });
        }
        id
    }

    // Tells whether the watched job has reached the queue.
    pub fn taken(&self, watch: WatchId) -> bool {
        self.watches.iter().any(|kept| kept.id == watch.0 && kept.taken)
    }

    // Stops a watch and tells whether its job had reached the queue.
    pub fn stop(&mut self, watch: WatchId) -> bool {
        let taken = self.taken(watch);
        self.watches.retain(|kept| kept.id != watch.0);
        taken
    }
}

// ------------ Download Stores ------------
// What the Downloads page shows beyond the live queue: the recent speed of each job and the jobs that finished. The
// queue itself is in the Queue Store above, which the drawer reads too.

// ------------ Speed History ------------
// The last minute of network and disk write speed per job, sampled every second while any job is active, to draw the
// two graphs. A paused, waiting or held job samples zero; a queued one is left out.

pub const SPEED_WINDOW: usize = 60;
const SAMPLE: Duration = Duration::from_millis(1000);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeedSamples {
    pub network: Vec<f64>,
    pub disk: Vec<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedSample {
    pub network: f64,
    pub disk: f64,
}

// Returns the samples with the next one added, keeping only the last minute.
fn push_capped(samples: &[f64], next: f64) -> Vec<f64> {
    let mut out: Vec<f64> = samples.iter().copied().chain(std::iter::once(next)).collect();
    let extra = out.len().saturating_sub(SPEED_WINDOW);
    out.drain(..extra);
    out
}

// Returns this second's speed per active job, with idle jobs at zero and queued ones left out.
pub fn job_speeds(jobs: &[QueueJob]) -> Vec<(String, SpeedSample)> {
    let active = jobs.iter().filter(|job| is_active_job(job) && job.phase != "queued");
    active
        .map(|job| {
            let idle = job.paused || job.waiting_network || job.held_for_game;
            let sample = if idle {
                SpeedSample { network: 0.0, disk: 0.0 }
            } else {
                SpeedSample { network: job.network_speed.max(0.0), disk: job.disk_speed.max(0.0) }
            };
            (job.id.clone(), sample)
        })
        .collect()
}

// ------------ Download History ------------
// The last few finished, cancelled or failed jobs, newest first, so the Downloads page can still show them. Kept in
// the interface state file; an entry from an older build loses its unknown fields and an unknown phase is a failure.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryPhase {
    Done,
    Cancelled,
    Error,
}

impl HistoryPhase {
    // Returns the phase as it is saved in the history.
    fn as_str(self) -> &'static str {
        match self {
            HistoryPhase::Done => "done",
            HistoryPhase::Cancelled => "cancelled",
            HistoryPhase::Error => "error",
        }
    }

    // Reads a saved phase, counting any unknown one as a failure.
    fn of(phase: &str) -> HistoryPhase {
        match phase {
            "done" => HistoryPhase::Done,
            "cancelled" => HistoryPhase::Cancelled,
            _ => HistoryPhase::Error,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub key: String,
    pub game_id: String,
    pub kind: String,
    pub phase: HistoryPhase,
    pub error: Option<String>,
    pub message: Option<String>,
    pub finished_at: f64,
    pub freed_bytes: f64,
}

const HISTORY_KEY: &str = "downloadHistory";
const MAX_ENTRIES: usize = 20;

// Reads the saved download history, skipping entries that are not objects.
pub fn history_from(saved: Option<&Value>) -> Vec<HistoryEntry> {
    let entries = saved.and_then(Value::as_array).into_iter().flatten().filter(|entry| entry.is_object());
    entries
        .map(|e| {
            let text = |name: &str| e.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
            let maybe = |name: &str| e.get(name).and_then(Value::as_str).map(str::to_string);
            HistoryEntry {
                key: text("key"),
                game_id: text("gameId"),
                kind: text("kind"),
                phase: HistoryPhase::of(&text("phase")),
                error: maybe("error"),
                message: maybe("message"),
                finished_at: e.get("finishedAt").and_then(Value::as_f64).unwrap_or(0.0),
                freed_bytes: e.get("freedBytes").and_then(Value::as_f64).unwrap_or(0.0),
            }
        })
        .collect()
}

// Turns the history into the value saved in the interface state file.
pub fn history_value(entries: &[HistoryEntry]) -> Value {
    let saved = entries.iter().map(|e| {
        let mut entry = Map::new();
        entry.insert("key".to_string(), json!(e.key));
        entry.insert("gameId".to_string(), json!(e.game_id));
        entry.insert("kind".to_string(), json!(e.kind));
        entry.insert("phase".to_string(), json!(e.phase.as_str()));
        entry.insert("error".to_string(), json!(e.error));
        entry.insert("message".to_string(), json!(e.message));
        entry.insert("finishedAt".to_string(), json!(e.finished_at));
        if e.freed_bytes > 0.0 {
            entry.insert("freedBytes".to_string(), json!(e.freed_bytes));
        }
        Value::Object(entry)
    });
    Value::Array(saved.collect())
}

// ------------ The Store ------------

#[derive(Default)]
pub struct Downloads {
    pub by_job: HashMap<String, SpeedSamples>,
    pub history: Vec<HistoryEntry>,
    sampler: u64,
    sampling: bool,
}

impl Downloads {
    // Loads the download history saved by an earlier run.
    pub fn restore(&mut self) {
        self.history = history_from(tray::get(HISTORY_KEY).as_ref());
    }

    // Adds a sample per job and drops jobs no longer sampled, telling whether anything changed.
    pub fn sample(&mut self, speeds: &[(String, SpeedSample)]) -> bool {
        if speeds.is_empty() {
            let had = !self.by_job.is_empty();
            self.by_job.clear();
            return had;
        }
        let mut next = HashMap::new();
        for (id, speed) in speeds {
            let prev = self.by_job.get(id).cloned().unwrap_or_default();
            let samples = SpeedSamples {
                network: push_capped(&prev.network, speed.network),
                disk: push_capped(&prev.disk, speed.disk),
            };
            next.insert(id.clone(), samples);
        }
        self.by_job = next;
        true
    }

    // Puts an ended job at the top of the history, keeping only the newest twenty.
    pub fn add(&mut self, job: &QueueJob, now: f64) {
        let entry = HistoryEntry {
            key: format!("{}-{}", job.id, now as u64),
            game_id: job.game_id.clone(),
            kind: job.kind.clone(),
            phase: HistoryPhase::of(&job.phase),
            error: job.error.clone(),
            message: job.message.clone(),
            finished_at: now,
            freed_bytes: if job.phase == "done" { job.freed_bytes.max(0.0) } else { 0.0 },
        };
        self.history.insert(0, entry);
        self.history.truncate(MAX_ENTRIES);
    }
}

// ------------ Changes ------------
// The sampler runs once a second while a job is active and clears the graphs when the last one ends; whoever sees the
// queue change calls `sync_sampler`.

// Adds an ended job to the history and saves it.
pub fn add_history(cx: &mut Cx<'_>, job: &QueueJob) {
    let downloads = &mut cx.stores.downloads;
    downloads.add(job, now_ms());
    tray::put(HISTORY_KEY, history_value(&downloads.history));
    cx.stores.changed.insert(Changed::DOWNLOADS);
}

// Empties the download history and saves it empty.
pub fn clear_history(cx: &mut Cx<'_>) {
    cx.stores.downloads.history.clear();
    tray::put(HISTORY_KEY, json!([]));
    cx.stores.changed.insert(Changed::DOWNLOADS);
}

// Starts the once-a-second sampler while a job is active and clears the graphs once none are.
pub fn sync_sampler(cx: &mut Cx<'_>) {
    let active = cx.stores.queue.jobs.iter().any(is_active_job);
    let downloads = &mut cx.stores.downloads;
    if active == downloads.sampling {
        return;
    }
    downloads.sampling = active;
    downloads.sampler += 1;
    if active {
        let run = downloads.sampler;
        cx.after(SAMPLE, move |cx, _| tick(cx, run));
    } else if downloads.sample(&[]) {
        cx.stores.changed.insert(Changed::DOWNLOADS);
    }
}

// Takes one speed sample and schedules the next, stopping once a newer sampler run took over.
fn tick(cx: &mut Cx<'_>, run: u64) {
    if cx.stores.downloads.sampler != run {
        return;
    }
    let speeds = job_speeds(&cx.stores.queue.jobs);
    if cx.stores.downloads.sample(&speeds) {
        cx.stores.changed.insert(Changed::DOWNLOADS);
    }
    cx.after(SAMPLE, move |cx, _| tick(cx, run));
}

// ------------ Shader Store ------------
// The running jobs and their recent speed, the queue, the last overview and the sharing status as the backend reports
// them, plus the master switch. Every write says whether it changed anything, so Changed::SHADERS is marked only then.

const ENDED: [ShaderPhase; 4] = [ShaderPhase::Idle, ShaderPhase::Done, ShaderPhase::Stopped, ShaderPhase::Error];

// ------------ Unchanged Rows ------------
// A new overview keeps the old one when nothing but the queue or the sharing status moved (the store holds those
// apart), and otherwise names the rows that changed so only those redraw.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shared {
    Same,
    Changed { rows: Vec<String> },
}

// Tells whether a new overview changed anything beyond the queue and sharing status, and which rows moved.
pub fn share_unchanged(previous: Option<&ShaderOverview>, next: &ShaderOverview) -> Shared {
    let Some(previous) = previous else {
        return Shared::Changed { rows: next.games.iter().map(|g| g.game_id.clone()).collect() };
    };
    let rest = |overview: &ShaderOverview| ShaderOverview {
        games: Vec::new(),
        queue: ShaderQueueState::default(),
        cloud: CloudStatus::default(),
        ..overview.clone()
    };
    if next.games == previous.games && rest(next) == rest(previous) {
        return Shared::Same;
    }
    let unchanged = |row: &ShaderGameStatus| previous.games.iter().any(|old| old == row);
    Shared::Changed { rows: next.games.iter().filter(|row| !unchanged(row)).map(|g| g.game_id.clone()).collect() }
}

// ------------ The Store ------------

#[derive(Default)]
pub struct ShaderStore {
    pub jobs: HashMap<String, ShaderJob>,
    pub rates: HashMap<String, RateHistory>,
    pub overview: Option<ShaderOverview>,
    pub queue: ShaderQueueState,
    pub queue_rev: u64,
    pub cloud: Option<CloudStatus>,
    pub cloud_at: f64,
}

impl ShaderStore {
    // Takes a new overview, keeping parts that did not move, and tells whether anything changed.
    pub fn set_overview(&mut self, overview: ShaderOverview, requested_at: f64) -> bool {
        let shared = share_unchanged(self.overview.as_ref(), &overview);
        let queue_moved = !same_queue(&self.queue, &overview.queue);
        let cloud_moved = self.cloud_at < requested_at && self.cloud.as_ref() != Some(&overview.cloud);
        if shared == Shared::Same && !queue_moved && !cloud_moved {
            return false;
        }
        if queue_moved {
            self.queue = overview.queue.clone();
        }
        if cloud_moved {
            self.cloud = Some(overview.cloud.clone());
        }
        if shared != Shared::Same {
            self.overview = Some(overview);
        }
        listed_rates(&mut self.rates, &self.queue);
        true
    }

    // Stores a new compile queue unless it is the same, and tells whether it moved.
    pub fn set_queue(&mut self, queue: ShaderQueueState) -> bool {
        if same_queue(&self.queue, &queue) {
            return false;
        }
        listed_rates(&mut self.rates, &queue);
        self.queue = queue;
        true
    }

    // Stores a queue sent by the backend and counts the event so the page refreshes.
    pub fn set_queue_from_event(&mut self, queue: ShaderQueueState) -> bool {
        let moved = self.set_queue(queue);
        if moved {
            self.queue_rev += 1;
        }
        moved
    }

    // Stores a sharing status event and tells whether it differed from the last one.
    pub fn set_cloud(&mut self, cloud: CloudStatus, now_ms: f64) -> bool {
        self.cloud_at = now_ms;
        if self.cloud.as_ref() == Some(&cloud) {
            return false;
        }
        self.cloud = Some(cloud);
        true
    }

    // Takes a job progress event, dropping the job once it ended, and tells whether anything moved.
    pub fn apply(&mut self, job: ShaderJob, now_ms: f64) -> bool {
        let rates_moved = next_rates(&mut self.rates, &job, now_ms);
        let jobs_moved = if ENDED.contains(&job.phase) {
            self.jobs.remove(&job.game_id).is_some()
        } else if self.jobs.get(&job.game_id) == Some(&job) {
            false
        } else {
            self.jobs.insert(job.game_id.clone(), job);
            true
        };
        rates_moved || jobs_moved
    }
}

// Tells whether shader pre-compilation is on, which it is unless turned off.
pub fn master(values: &HashMap<String, String>) -> bool {
    values.get("shaderPrecompile").map(String::as_str) != Some("false")
}

// ------------ Playtime Store ------------
// Playtime totals and sessions from the backend. Refreshes about once a minute while a game runs and a screen that
// shows it is up.

const LIVE_REFRESH: Duration = Duration::from_secs(60);

// ------------ The Store ------------
// `epoch` counts full refreshes so charts can replay their entrance; the first read runs once however many ask.

#[derive(Default)]
pub struct PlaytimeStore {
    pub data: PlaytimeData,
    pub hydrated: bool,
    pub epoch: u32,
    inflight: bool,
    watchers: u32,
    live: Option<u64>,
    lives: u64,
}

impl PlaytimeStore {
    // Stores fresh playtime data and bumps the epoch when charts should replay their entrance.
    pub fn apply(&mut self, data: PlaytimeData, reset: bool) {
        self.data = data;
        self.hydrated = true;
        if reset {
            self.epoch += 1;
        }
    }

    // Tells whether the live refresh should run: a screen watches, a game runs and power is full.
    fn live_wanted(&self, running: bool, suspended: bool) -> bool {
        self.watchers > 0 && running && !suspended
    }
}

// Reads playtime from the backend, bumping the epoch when it is a full refresh.
fn read_playtime(cx: &mut Cx<'_>, reset: bool) {
    get_playtime(cx, move |cx, _, data| {
        cx.stores.playtime.apply(data, reset);
        cx.stores.changed.insert(Changed::PLAYTIME);
    });
}

// Reads playtime for the first time, once however many screens ask at once.
pub fn hydrate_playtime(cx: &mut Cx<'_>) {
    if std::mem::replace(&mut cx.stores.playtime.inflight, true) {
        return;
    }
    get_playtime(cx, |cx, _, data| {
        cx.stores.playtime.inflight = false;
        cx.stores.playtime.apply(data, false);
        cx.stores.changed.insert(Changed::PLAYTIME);
    });
}

// Reads playtime again and lets charts replay their entrance.
pub fn refresh_playtime(cx: &mut Cx<'_>) {
    read_playtime(cx, true);
}

// Reads playtime again quietly, without replaying chart entrances.
pub fn update(cx: &mut Cx<'_>) {
    read_playtime(cx, false);
}

// ------------ Live Refresh ------------
// While a screen watches, a game runs and power is full, playtime refreshes at once, for each screen that joins, and
// every minute. Whoever sees the games or power state change calls `sync_live`.

// Adds or removes a watching screen, reading at once when one joins a running live refresh.
pub fn watch_live(cx: &mut Cx<'_>, on: bool) {
    let playtime = &mut cx.stores.playtime;
    let already_live = playtime.live.is_some();
    playtime.watchers = if on { playtime.watchers + 1 } else { playtime.watchers.saturating_sub(1) };
    sync_live(cx);
    if on && already_live && cx.stores.playtime.live.is_some() {
        update(cx);
    }
}

// Starts or stops the minute by minute refresh to match the watchers, running games and power state.
pub fn sync_live(cx: &mut Cx<'_>) {
    let (running, suspended) = (!cx.stores.games.running.is_empty(), cx.stores.ui.power_save);
    let playtime = &mut cx.stores.playtime;
    let wanted = playtime.live_wanted(running, suspended);
    if wanted == playtime.live.is_some() {
        return;
    }
    if !wanted {
        playtime.live = None;
        return;
    }
    playtime.lives += 1;
    let run = playtime.lives;
    playtime.live = Some(run);
    live_tick(cx, run);
}

// Reads playtime and schedules the next tick, stopping once a newer live run took over.
fn live_tick(cx: &mut Cx<'_>, run: u64) {
    if cx.stores.playtime.live != Some(run) {
        return;
    }
    update(cx);
    cx.after(LIVE_REFRESH, move |cx, _| live_tick(cx, run));
}

// ------------ Library Stores ------------
// Which games the sidebar shows and in what order, each game's looks and per-game choices, and the launcher's
// settings values; every save is shown at once and rolled back if it fails.

// ------------ Library Store ------------
// Which games are shown in the sidebar and in what order (one entry per game, its main or a regional one), which
// regions are ready, and whether first run setup is done. A failed read is tried once more and never opens setup.

// Keeps the first entry of each game in order and drops any other region of a game already kept.
fn one_per_game(ids: Vec<GameId>) -> Vec<GameId> {
    let mut kept: Vec<GameId> = Vec::new();
    for id in ids {
        if !kept.iter().any(|shown| base_of(*shown) == base_of(id)) {
            kept.push(id);
        }
    }
    kept
}

#[derive(Clone, Debug, PartialEq)]
pub struct LibraryPreview {
    pub source: String,
    pub order: Vec<GameId>,
}

#[derive(Debug, PartialEq)]
pub enum Edit {
    NotReady,
    Nothing,
    Save(u64, LibraryConfig),
}

// ------------ The Store ------------
// Every save applies at once and takes the next number; the last order the backend took is kept, and a failed save
// goes back to it only while it is the newest save and its order still shows.

#[derive(Default)]
pub struct LibraryStore {
    pub visible: Vec<GameId>,
    pub ready_regions: Vec<GameId>,
    pub preview: Option<LibraryPreview>,
    pub setup_complete: bool,
    pub hydrated: bool,
    writes: u64,
    pending: u32,
    saved: LibraryConfig,
    saved_seq: u64,
    read_settled: bool,
    detected: Vec<Vec<GameId>>,
}

impl LibraryStore {
    // Returns the shown games and the setup flag as the config that is saved.
    fn config(&self) -> LibraryConfig {
        LibraryConfig { visible: self.visible.clone(), setup_complete: self.setup_complete }
    }

    // Takes the library read and tells whether a failed first read should be tried once more.
    pub fn take_read(&mut self, read: LibraryRead, retried: bool) -> bool {
        let saved = match read {
            LibraryRead::Failed => return !retried,
            LibraryRead::Empty => LibraryConfig::default(),
            LibraryRead::Saved(saved) => saved,
        };
        self.visible = one_per_game(saved.visible);
        self.setup_complete = saved.setup_complete;
        self.hydrated = true;
        false
    }

    // Returns the entry the sidebar shows for a game's family, its main game or one of its regions.
    pub fn shown_of(&self, id: GameId) -> Option<GameId> {
        self.visible.iter().copied().find(|shown| base_of(*shown) == base_of(id))
    }

    // Applies a change at once, drops the preview and returns the numbered save to send.
    fn persist(&mut self, next: LibraryConfig) -> Edit {
        self.writes += 1;
        if self.pending == 0 {
            self.saved = self.config();
        }
        self.pending += 1;
        self.visible = next.visible.clone();
        self.setup_complete = next.setup_complete;
        self.preview = None;
        Edit::Save(self.writes, next)
    }

    // Shows a game in the sidebar, or reports that the library is not read yet or already shows that game.
    pub fn show(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.shown_of(id).is_some() {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.push(id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Puts a region of a game in the place of the entry the sidebar shows for it, or adds it when none shows.
    pub fn switch_region(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        let mut visible = self.visible.clone();
        match visible.iter().position(|shown| base_of(*shown) == base_of(id)) {
            Some(at) if visible[at] == id => return Edit::Nothing,
            Some(at) => visible[at] = id,
            None => visible.push(id),
        }
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Hides a game from the sidebar, always keeping at least one shown.
    pub fn hide(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.visible.len() <= 1 || !self.visible.contains(&id) {
            return Edit::Nothing;
        }
        let visible = self.visible.iter().copied().filter(|shown| *shown != id).collect();
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Moves a shown game to a new place, clamped to the end of the list.
    pub fn move_to(&mut self, id: GameId, to_index: usize) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        let Some(from) = self.visible.iter().position(|shown| *shown == id) else {
            return Edit::Nothing;
        };
        let target = to_index.min(self.visible.len() - 1);
        if from == target {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.remove(from);
        visible.insert(target, id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Finishes setup with the picked games in game order, or every main game when none were picked.
    pub fn finish_setup(&mut self, ids: &[GameId]) -> Edit {
        let picked = one_per_game(GameId::ALL.into_iter().filter(|id| ids.contains(id)).collect());
        let visible = if picked.is_empty() { GameId::BASE.to_vec() } else { picked };
        self.persist(LibraryConfig { visible, setup_complete: true })
    }

    // Sets a dragged order preview, or clears it only for the source that set it.
    pub fn set_preview(&mut self, source: &str, order: Option<Vec<GameId>>) -> bool {
        match order {
            Some(order) => {
                self.preview = Some(LibraryPreview { source: source.to_string(), order });
                true
            }
            None if self.preview.as_ref().is_some_and(|preview| preview.source == source) => {
                self.preview = None;
                true
            }
            None => false,
        }
    }

    // Records a save's answer and puts the last saved order back if the newest save failed.
    pub fn settle(&mut self, n: u64, sent: &LibraryConfig, ok: bool) -> bool {
        self.pending = self.pending.saturating_sub(1);
        if ok {
            if n > self.saved_seq {
                self.saved = sent.clone();
                self.saved_seq = n;
            }
            return false;
        }
        if n != self.writes || self.config() != *sent {
            return false;
        }
        self.visible = self.saved.visible.clone();
        self.setup_complete = self.saved.setup_complete;
        true
    }
}

// ------------ Reading and Saving ------------
// After each change the active game is kept among the shown games.

// Switches to the first shown game when the active one is no longer shown.
fn keep_active_game_visible(cx: &mut Cx<'_>) {
    let visible = &cx.stores.library.visible;
    let Some(first) = visible.first().copied() else {
        return;
    };
    if !visible.contains(&cx.stores.ui.active_game) {
        set_active_game(cx, first);
    }
}

// Reads the library and the ready regions from the backend at startup.
pub fn hydrate(cx: &mut Cx<'_>) {
    read(cx, false);
    load_regions(cx);
}

// Reads which regions can be picked now, keeping the last list when the read fails.
pub fn load_regions(cx: &mut Cx<'_>) {
    get_game_regions(cx, |cx, _, ready| {
        if let Some(ready) = ready.filter(|ready| *ready != cx.stores.library.ready_regions) {
            cx.stores.library.ready_regions = ready;
            cx.stores.changed.insert(Changed::LIBRARY);
        }
    });
}

// Reads the library, trying once more after a failure, then lets waiting detected games join.
fn read(cx: &mut Cx<'_>, retried: bool) {
    get_library(cx, move |cx, _, read_back| {
        let applied = !matches!(read_back, LibraryRead::Failed);
        if cx.stores.library.take_read(read_back, retried) {
            return read(cx, true);
        }
        if applied {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
        settle_read(cx);
    });
}

// ------------ Detected Games ------------
// Games found on disk join a finished library once the startup read has settled, however long it takes.

// Marks the startup read as settled and adds the games detected while it ran.
fn settle_read(cx: &mut Cx<'_>) {
    cx.stores.library.read_settled = true;
    for ids in std::mem::take(&mut cx.stores.library.detected) {
        add_detected(cx, &ids);
    }
}

// Shows games found on disk in the sidebar once setup is done, never a second entry of a game already shown.
fn add_detected(cx: &mut Cx<'_>, ids: &[GameId]) {
    if !cx.stores.library.setup_complete {
        return;
    }
    for id in GameId::ALL.into_iter().filter(|id| ids.contains(id)) {
        show(cx, id);
    }
}

// Shows games found on disk now, or once the startup read has settled.
pub fn show_detected(cx: &mut Cx<'_>, ids: Vec<GameId>) {
    if cx.stores.library.read_settled {
        add_detected(cx, &ids);
    } else {
        cx.stores.library.detected.push(ids);
    }
}

// Sends a library change to the backend, reading the library first when it was not ready.
fn run(cx: &mut Cx<'_>, edit: Edit) {
    let (n, sent) = match edit {
        Edit::NotReady => return hydrate(cx),
        Edit::Nothing => return,
        Edit::Save(n, sent) => (n, sent),
    };
    cx.stores.changed.insert(Changed::LIBRARY);
    keep_active_game_visible(cx);
    save_library(cx, &sent.clone(), move |cx, _, ok| {
        if cx.stores.library.settle(n, &sent, ok) {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
    });
}

// Shows a game in the sidebar and saves the library.
pub fn show(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.show(id);
    run(cx, edit);
}

// Shows a region of a game in that game's sidebar place, makes it the active game and saves the library.
pub fn switch_region(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.switch_region(id);
    if !matches!(edit, Edit::NotReady) {
        set_active_game(cx, id);
    }
    run(cx, edit);
}

// Hides a game from the sidebar and saves the library.
pub fn hide(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.hide(id);
    run(cx, edit);
}

// Moves a game in the sidebar and saves the new order.
pub fn move_to(cx: &mut Cx<'_>, id: GameId, to_index: usize) {
    let edit = cx.stores.library.move_to(id, to_index);
    run(cx, edit);
}

// Finishes first run setup with the picked games and saves the library.
pub fn finish_setup(cx: &mut Cx<'_>, ids: &[GameId]) {
    let edit = cx.stores.library.finish_setup(ids);
    run(cx, edit);
}

// Sets or clears the sidebar order preview and marks the library changed when it did.
pub fn set_preview(cx: &mut Cx<'_>, source: &str, order: Option<Vec<GameId>>) {
    if cx.stores.library.set_preview(source, order) {
        cx.stores.changed.insert(Changed::LIBRARY);
    }
}

// ------------ Customization Store ------------
// Per-game looks and settings: wallpaper, game icon, graphics API, download quality, voice pack and playtime color.
// Saves to the backend as you change them and puts a value back when its save fails.

const PLAYTIME_COLOR_PERSIST_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaSection {
    Wallpaper,
    GameIcons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigSection {
    GraphicsApi,
    ResourceQuality,
    VoicePack,
}

impl ConfigSection {
    // Returns the per-game config key this section is saved under.
    fn key(self) -> &'static str {
        match self {
            ConfigSection::GraphicsApi => "graphicsApi",
            ConfigSection::ResourceQuality => "resourceQuality",
            ConfigSection::VoicePack => "voicePackLanguage",
        }
    }
}

struct ConfigWrites {
    latest: u64,
    pending: u32,
    saved: Option<String>,
    saved_seq: u64,
}

// ------------ The Store ------------
// A failed media save rolls back only while it is still the newest write of that slice and still shows.
// A failed config save puts back the last value the backend took, and only when no newer write was made.

#[derive(Default)]
pub struct CustomizationStore {
    pub wallpaper: HashMap<GameId, MediaSlice>,
    pub game_icons: HashMap<GameId, MediaSlice>,
    pub graphics_api: HashMap<GameId, GraphicsApi>,
    pub resource_quality: HashMap<GameId, ResourceQuality>,
    pub voice_pack: HashMap<GameId, VoicePackLanguage>,
    pub playtime_color: HashMap<GameId, String>,
    pub hydrated: bool,
    media_writes: HashMap<(MediaSection, GameId), u64>,
    config_writes: HashMap<(ConfigSection, GameId), ConfigWrites>,
    seq: u64,
    color_timers: HashMap<GameId, u64>,
}

pub struct MediaWrite {
    pub n: u64,
    pub previous: Option<MediaSlice>,
}

impl CustomizationStore {
    // Takes the customization read from the backend, keeping what the store had when the read failed.
    pub fn apply(&mut self, read: Option<Customization>) {
        if let Some(read) = read {
            self.wallpaper = read.wallpaper;
            self.game_icons = read.game_icons;
            self.graphics_api = read.graphics_api;
            self.resource_quality = read.resource_quality;
            self.voice_pack = read.voice_pack;
            self.playtime_color = read.playtime_color;
        }
        self.hydrated = true;
    }

    // Returns the game's playtime colour, using the custom one when set.
    pub fn game_color(&self, id: &str) -> Color {
        let custom = id.parse::<GameId>().ok().and_then(|known| self.playtime_color.get(&known));
        game_color(id, custom.map(String::as_str))
    }

    // Returns the wallpaper or game icon map for a media section.
    fn media(&mut self, section: MediaSection) -> &mut HashMap<GameId, MediaSlice> {
        match section {
            MediaSection::Wallpaper => &mut self.wallpaper,
            MediaSection::GameIcons => &mut self.game_icons,
        }
    }

    // Shows a new media slice at once and returns the write number with the slice it replaced.
    pub fn begin_media(&mut self, section: MediaSection, id: GameId, slice: MediaSlice) -> MediaWrite {
        self.seq += 1;
        let n = self.seq;
        self.media_writes.insert((section, id), n);
        let previous = self.media(section).insert(id, slice);
        MediaWrite { n, previous }
    }

    // Puts the previous slice back after a failed save if this write is still newest and shown.
    pub fn settle_media(
        &mut self,
        section: MediaSection,
        id: GameId,
        slice: &MediaSlice,
        write: MediaWrite,
        saved: bool,
    ) -> bool {
        let newest = self.media_writes.get(&(section, id)) == Some(&write.n);
        if newest {
            self.media_writes.remove(&(section, id));
        }
        if saved || !newest || self.media(section).get(&id) != Some(slice) {
            return false;
        }
        match write.previous {
            Some(previous) => self.media(section).insert(id, previous),
            None => self.media(section).remove(&id),
        };
        true
    }

    // Returns a config section's current value for a game as saved text.
    fn config_value(&self, section: ConfigSection, id: GameId) -> Option<String> {
        match section {
            ConfigSection::GraphicsApi => self.graphics_api.get(&id).map(|api| api.as_str().to_string()),
            ConfigSection::ResourceQuality => self.resource_quality.get(&id).map(|q| q.as_str().to_string()),
            ConfigSection::VoicePack => self.voice_pack.get(&id).map(|language| language.as_str().to_string()),
        }
    }

    // Sets or clears a config section's value for a game from its saved text.
    fn put_config(&mut self, section: ConfigSection, id: GameId, value: Option<&str>) {
        fn put<T>(map: &mut HashMap<GameId, T>, id: GameId, value: Option<T>) {
            match value {
                Some(value) => map.insert(id, value),
                None => map.remove(&id),
            };
        }
        match section {
            ConfigSection::GraphicsApi => put(&mut self.graphics_api, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::ResourceQuality => put(&mut self.resource_quality, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::VoicePack => put(&mut self.voice_pack, id, value.and_then(|v| v.parse().ok())),
        }
    }

    // Shows a new config value at once and returns its write number, remembering the last saved one.
    pub fn begin_config(&mut self, section: ConfigSection, id: GameId, value: &str) -> u64 {
        self.seq += 1;
        let n = self.seq;
        let saved = self.config_value(section, id);
        let writes = self.config_writes.entry((section, id)).or_insert(ConfigWrites {
            latest: n,
            pending: 0,
            saved,
            saved_seq: 0,
        });
        writes.latest = n;
        writes.pending += 1;
        self.put_config(section, id, Some(value));
        n
    }

    // Puts the last value the backend took back after a failed save, unless a newer write was made.
    pub fn settle_config(&mut self, section: ConfigSection, id: GameId, value: &str, n: u64, saved: bool) -> bool {
        let Some(writes) = self.config_writes.get_mut(&(section, id)) else {
            return false;
        };
        writes.pending = writes.pending.saturating_sub(1);
        let (latest, back) = (writes.latest, writes.saved.clone());
        if saved && n > writes.saved_seq {
            writes.saved = Some(value.to_string());
            writes.saved_seq = n;
        }
        if writes.pending == 0 {
            self.config_writes.remove(&(section, id));
        }
        if saved || latest != n || self.config_value(section, id).as_deref() != Some(value) {
            return false;
        }
        self.put_config(section, id, back.as_deref());
        true
    }

    // Shows a new playtime colour at once and returns the number that its delayed save waits on.
    pub fn begin_color(&mut self, id: GameId, color: Option<&str>) -> u64 {
        match color.filter(|color| !color.is_empty()) {
            Some(color) => self.playtime_color.insert(id, color.to_string()),
            None => self.playtime_color.remove(&id),
        };
        self.seq += 1;
        self.color_timers.insert(id, self.seq);
        self.seq
    }

    // Tells whether this colour change is still the newest, so its save should go ahead.
    pub fn color_due(&mut self, id: GameId, n: u64) -> bool {
        let due = self.color_timers.get(&id) == Some(&n);
        if due {
            self.color_timers.remove(&id);
        }
        due
    }
}

// ------------ Reading and Saving ------------

// Reads every game's customization from the backend, then runs the follow-up.
pub fn hydrate_customization(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_customization(cx, move |cx, screens, read| {
        cx.stores.customization.apply(read);
        cx.stores.changed.insert(Changed::CUSTOMIZATION);
        then(cx, screens);
    });
}

// Marks the customization as changed.
fn mark_library(stores: &mut Stores) {
    stores.changed.insert(Changed::CUSTOMIZATION);
}

// Shows a wallpaper or game icon at once and saves it, rolling it back if the save fails.
fn set_media(cx: &mut Cx<'_>, section: MediaSection, id: GameId, slice: MediaSlice) {
    let sent = slice.clone();
    let write = cx.stores.customization.begin_media(section, id, slice.clone());
    mark_library(cx.stores);
    let settle = move |cx: &mut Cx<'_>, _: &mut Screens, saved: bool| {
        if cx.stores.customization.settle_media(section, id, &slice, write, saved) {
            mark_library(cx.stores);
        }
    };
    match section {
        MediaSection::Wallpaper => save_wallpaper(cx, id, &sent, settle),
        MediaSection::GameIcons => save_game_icon(cx, id, &sent, settle),
    }
}

// Sets a game's wallpaper and saves it.
pub fn set_wallpaper(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::Wallpaper, id, slice);
}

// Sets a game's icon and saves it.
pub fn set_game_icon(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::GameIcons, id, slice);
}

// Shows a per-game config value at once and saves it, putting the old one back on failure.
fn save_config(cx: &mut Cx<'_>, section: ConfigSection, id: GameId, value: &str) {
    let n = cx.stores.customization.begin_config(section, id, value);
    mark_library(cx.stores);
    let key = format!("games.{}.{}", id.as_str(), section.key());
    let value = value.to_string();
    set_config_value(cx, &key, json!(value), move |cx, _, saved| {
        if cx.stores.customization.settle_config(section, id, &value, n, saved) {
            mark_library(cx.stores);
        }
    });
}

// Sets a game's graphics API and saves it.
pub fn set_graphics_api(cx: &mut Cx<'_>, id: GameId, api: GraphicsApi) {
    save_config(cx, ConfigSection::GraphicsApi, id, api.as_str());
}

// Sets a game's download quality and saves it.
pub fn set_resource_quality(cx: &mut Cx<'_>, id: GameId, quality: ResourceQuality) {
    save_config(cx, ConfigSection::ResourceQuality, id, quality.as_str());
}

// Sets a game's voice pack language and saves it.
pub fn set_voice_pack(cx: &mut Cx<'_>, id: GameId, language: VoicePackLanguage) {
    save_config(cx, ConfigSection::VoicePack, id, language.as_str());
}

// Sets a game's playtime colour, saving only the last change after a short pause.
pub fn set_playtime_color(cx: &mut Cx<'_>, id: GameId, color: Option<&str>) {
    let n = cx.stores.customization.begin_color(id, color);
    mark_library(cx.stores);
    let key = format!("games.{}.playtimeColor", id.as_str());
    let Some(color) = color.filter(|color| !color.is_empty()).map(str::to_string) else {
        cx.stores.customization.color_due(id, n);
        set_config_value(cx, &key, json!(""), |_, _, _| {});
        return;
    };
    cx.after(PLAYTIME_COLOR_PERSIST_DELAY, move |cx, _| {
        if cx.stores.customization.color_due(id, n) {
            set_config_value(cx, &key, json!(color), |_, _, _| {});
        }
    });
}

// ------------ Settings Store ------------
// The launcher's settings values, shown at once, saved to the backend and rolled back if saving fails.
// A new language marks its own bit, and a new Interface size closes the pop-outs before the window rescales.

const LANGUAGE: &str = "language";
const UI_SCALE: &str = "uiScale";

// Returns the setting key a change event names, or nothing when it names none.
pub fn changed_setting_key(payload: &Value) -> Option<&str> {
    payload.get("key").and_then(Value::as_str).filter(|key| !key.is_empty())
}

// Tells whether a change event concerns the launcher settings rather than a game's own settings.
pub fn change_touches_settings(payload: &Value) -> bool {
    changed_setting_key(payload).is_none_or(|key| !key.contains('.') || key.starts_with("behavior."))
}

// ------------ The Store ------------
// A failed save rolls back only while it is the newest write and its value still shows.
// A read merges only keys with no write waiting or saved since it began, and repeat asks rerun it once.

pub struct SettingsStore {
    pub values: HashMap<String, String>,
    pub hydrated: bool,
    seq: Seq<String>,
    confirmed: HashMap<String, String>,
    written: HashSet<String>,
    hydrating: bool,
    rerun: bool,
}

impl Default for SettingsStore {
    // Starts with every setting at its default value, before the first read.
    fn default() -> SettingsStore {
        SettingsStore {
            values: SETTINGS_DEFAULTS.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
            hydrated: false,
            seq: Seq::default(),
            confirmed: HashMap::new(),
            written: HashSet::new(),
            hydrating: false,
            rerun: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulled {
    Done { changed: bool },
    Again { changed: bool },
}

impl SettingsStore {
    // Returns a setting's shown value, or an empty string when it has none.
    pub fn value(&self, id: &str) -> &str {
        self.values.get(id).map_or("", String::as_str)
    }

    // Returns the clock format the time format setting asks for.
    pub fn time_format(&self) -> TimeFormat {
        TimeFormat::parse(self.value("timeFormat"))
    }

    // Shows a new value at once and returns the write's number.
    pub fn begin_write(&mut self, id: &str, value: &str) -> u64 {
        self.values.insert(id.to_string(), value.to_string());
        self.seq.begin(id.to_string())
    }

    // Settles a save reply, rolling a failed newest write back, and tells whether the shown value changed.
    pub fn settle_write(&mut self, id: &str, value: &str, n: u64, saved: bool) -> bool {
        let newest = self.seq.settle(&id.to_string(), n);
        if saved {
            self.written.insert(id.to_string());
            if self.seq.confirm(id.to_string(), n) {
                self.confirmed.insert(id.to_string(), value.to_string());
            }
            return false;
        }
        if !newest || self.values.get(id).map(String::as_str) != Some(value) {
            return false;
        }
        match self.confirmed.get(id).cloned().or_else(|| default_value(id).map(str::to_string)) {
            Some(back) => self.values.insert(id.to_string(), back),
            None => self.values.remove(id),
        };
        true
    }

    // Starts a read of the settings, or marks one more run and returns false while one is running.
    pub fn begin_pull(&mut self) -> bool {
        if self.hydrating {
            self.rerun = true;
            return false;
        }
        self.hydrating = true;
        self.rerun = false;
        self.written.clear();
        true
    }

    // Merges a read's values without undoing newer writes, and says whether to read once more.
    pub fn pulled(&mut self, remote: HashMap<String, String>) -> Pulled {
        let mut changed = false;
        for (id, value) in remote {
            if self.written.contains(&id) {
                continue;
            }
            self.confirmed.insert(id.clone(), value.clone());
            if self.seq.pending(&id) || self.values.get(&id) == Some(&value) {
                continue;
            }
            self.values.insert(id, value);
            changed = true;
        }
        if self.rerun {
            self.rerun = false;
            self.written.clear();
            return Pulled::Again { changed };
        }
        self.hydrating = false;
        if !self.hydrated {
            self.hydrated = true;
            changed = true;
        }
        Pulled::Done { changed }
    }
}

// ------------ Language ------------
// After any change the store compares the language with what it was before it; the first read applies the language
// even when it did not change, as the web did when the store loaded.

struct Before {
    language: String,
}

// Notes the language before a change so the change can tell whether it moved.
fn before(stores: &Stores) -> Before {
    Before { language: stores.settings.value(LANGUAGE).to_string() }
}

// Applies the language when it changed, or on the first read, and refreshes the menu words.
fn after(cx: &mut Cx<'_>, was: Before, first_read: bool) {
    let language = cx.stores.settings.value(LANGUAGE).to_string();
    if (first_read || language != was.language) && text::set_language(&language) {
        cx.stores.changed.insert(Changed::LANGUAGE);
        peebify_ui::clipboard::set_menu_words(cx.ui, text::menu_words());
    }
}

// ------------ Saving and Reading ------------
// A value can show at once and be held back from the backend until its dropdown has poured back in, so a new
// Interface size rescales the window only once nothing is left sliding in the old one.

pub struct Held {
    id: String,
    value: String,
    n: u64,
    rescale: bool,
}

// Tells whether saving this value would change the Interface size.
pub fn rescales(stores: &Stores, id: &str, value: &str) -> bool {
    id == UI_SCALE && stores.settings.value(UI_SCALE) != value
}

// Shows a setting's new value and saves it to the backend straight away.
pub fn set(cx: &mut Cx<'_>, id: &str, value: &str) {
    let held = hold(cx, id, value);
    save(cx, held);
}

// Shows a setting's new value at once and returns it held, not yet saved to the backend.
pub fn hold(cx: &mut Cx<'_>, id: &str, value: &str) -> Held {
    let rescale = rescales(cx.stores, id, value);
    let was = before(cx.stores);
    let n = cx.stores.settings.begin_write(id, value);
    cx.stores.changed.insert(Changed::SETTINGS);
    after(cx, was, false);
    Held { id: id.to_string(), value: value.to_string(), n, rescale }
}

// Saves a held value to the backend, bracing for a rescale first, and rolls back if it fails.
pub fn save(cx: &mut Cx<'_>, held: Held) {
    let Held { id, value, n, rescale } = held;
    if rescale {
        assets::brace(cx);
    }
    let (key, written) = (id.clone(), value.clone());
    set_setting(cx, &id, &value, move |cx, _, saved| {
        let was = before(cx.stores);
        if cx.stores.settings.settle_write(&key, &written, n, saved) {
            cx.stores.changed.insert(Changed::SETTINGS);
            after(cx, was, false);
        }
    });
}

// Reads the settings from the backend, or reruns the running read once it lands.
pub fn hydrate_settings(cx: &mut Cx<'_>) {
    if cx.stores.settings.begin_pull() {
        pull(cx);
    }
}

// Reads the settings once and reads again when more reads were asked for meanwhile.
fn pull(cx: &mut Cx<'_>) {
    get_settings(cx, |cx, _, reply| {
        let was = before(cx.stores);
        let first_read = !cx.stores.settings.hydrated;
        let pulled = cx.stores.settings.pulled(reply.settings);
        let (Pulled::Done { changed } | Pulled::Again { changed }) = pulled;
        if changed {
            cx.stores.changed.insert(Changed::SETTINGS);
        }
        after(cx, was, first_read && cx.stores.settings.hydrated);
        if matches!(pulled, Pulled::Again { .. }) {
            pull(cx);
        }
    });
}

// Reloads the settings, mods switch, customization or library a backend change event touches.
pub fn settings_changed(cx: &mut Cx<'_>, payload: &Value) {
    let key = changed_setting_key(payload).map(str::to_string);
    if change_touches_settings(payload) {
        hydrate_settings(cx);
    }
    if matches!(key.as_deref(), None | Some("modsEnabled" | "behavior.modsEnabled")) {
        hydrate_master_enabled(cx);
    }
    match key.as_deref() {
        None => {
            hydrate_customization(cx, |_, _| {});
            hydrate(cx);
        }
        Some(key) if key.starts_with("games.") && key.ends_with(".voicePackLanguage") => {
            hydrate_customization(cx, |_, _| {});
        }
        Some(_) => {}
    }
}

// ------------ Session Stores ------------
// What this run of the window shows: the page, game and window state, the tabs left open on each page, the open
// dialog, the notifications and toasts, and the overlay's status and config.

// ------------ UI Store ------------
// The current page, the active game, the app version, the online state and the window's state. Every start opens on
// Home; the game is kept across restarts in the interface state file and the backend's config settles it after boot.

const GAME_KEY: &str = "activeGame";
const ACTIVE_GAME_KEY: &str = "behavior.activeGameId";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum View {
    #[default]
    Home,
    Playtime,
    Gallery,
    Mods,
    Settings,
    Downloads,
}

impl View {
    pub const ALL: [View; 6] = [View::Home, View::Playtime, View::Gallery, View::Mods, View::Settings, View::Downloads];

    // Returns the name a page is saved and linked under.
    pub fn as_str(self) -> &'static str {
        match self {
            View::Home => "home",
            View::Playtime => "playtime",
            View::Gallery => "gallery",
            View::Mods => "mods",
            View::Settings => "settings",
            View::Downloads => "downloads",
        }
    }
}

impl FromStr for View {
    type Err = ();

    // Reads a page from its saved name, failing on names no page has.
    fn from_str(value: &str) -> Result<View, ()> {
        View::ALL.into_iter().find(|view| view.as_str() == value).ok_or(())
    }
}

// Returns the saved active game, or the first game when none or an unknown one was saved.
pub fn game_of(saved: Option<&Value>) -> GameId {
    saved.and_then(Value::as_str).and_then(|id| id.parse().ok()).unwrap_or(GameId::ALL[0])
}

// ------------ The Store ------------
// The facts every page reads. A network or maximize event that arrives before the first read wins over it.

pub struct UiStore {
    pub active_game: GameId,
    pub active_view: View,
    pub app_version: String,
    pub build_type: BuildType,
    pub online: bool,
    pub maximized: bool,
    pub covered: bool,
    pub away: bool,
    pub power_save: bool,
    pub focused: bool,
    online_heard: bool,
    maximized_heard: bool,
}

impl Default for UiStore {
    // Starts on Home with the first game, online and the window not maximized.
    fn default() -> UiStore {
        UiStore {
            active_game: GameId::ALL[0],
            active_view: View::Home,
            app_version: String::new(),
            build_type: BuildType::Stable,
            online: true,
            maximized: false,
            covered: false,
            away: false,
            power_save: false,
            focused: false,
            online_heard: false,
            maximized_heard: false,
        }
    }
}

impl UiStore {
    // Opens on Home with the active game saved in the interface state file.
    pub fn restore(&mut self) {
        self.active_view = View::Home;
        self.active_game = game_of(tray::get(GAME_KEY).as_ref());
    }
}

// Sets one UI field, marking the UI changed only when the value differs.
fn put<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut UiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.ui);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::UI);
    }
}

// ------------ Changes ------------
// Each write marks the UI bit when it changed something. A page switch lasts for this run only; the page dissolve
// belongs to the shell.

// Switches to another page for this run only.
pub fn set_view(cx: &mut Cx<'_>, view: View) {
    put(cx.stores, |ui| &mut ui.active_view, view);
}

// Makes a game active, saves it and moves the settings page with it, returning false when already active.
fn follow_active_game(stores: &mut Stores, id: GameId) -> bool {
    if stores.ui.active_game == id {
        return false;
    }
    tray::put(GAME_KEY, json!(id.as_str()));
    put(stores, |ui| &mut ui.active_game, id);
    stores.session.settings_game = id;
    stores.changed.insert(Changed::SESSION);
    true
}

// Makes a game active and tells the backend, doing nothing when it already is.
pub fn set_active_game(cx: &mut Cx<'_>, id: GameId) {
    if follow_active_game(cx.stores, id) {
        apply_active_game(cx, id);
    }
}

// Points the settings page at the restored game, then follows the backend's saved active game.
pub fn hydrate_active_game(cx: &mut Cx<'_>) {
    let restored = cx.stores.ui.active_game;
    if cx.stores.session.settings_game != restored {
        cx.stores.session.settings_game = restored;
        cx.stores.changed.insert(Changed::SESSION);
    }
    get_config_value(cx, ACTIVE_GAME_KEY, |cx, _, value| {
        if let Some(id) = value.as_ref().and_then(Value::as_str).and_then(|id| id.parse::<GameId>().ok()) {
            follow_active_game(cx.stores, id);
        }
    });
}

// Stores the app version and build type.
pub fn set_app_info(stores: &mut Stores, info: AppInfo) {
    put(stores, |ui| &mut ui.app_version, info.version);
    put(stores, |ui| &mut ui.build_type, info.build_type);
}

// Reads the app version and build type from the backend.
pub fn hydrate_app_info(cx: &mut Cx<'_>) {
    app_info(cx, |cx, _, info| set_app_info(cx.stores, info));
}

// Records an online or offline event, which then wins over any read still answering.
pub fn network_changed(stores: &mut Stores, online: bool) {
    stores.ui.online_heard = true;
    put(stores, |ui| &mut ui.online, online);
}

// Reads the network state unless an online event already arrived.
pub fn hydrate_online(cx: &mut Cx<'_>) {
    get_network_status(cx, |cx, _, online| {
        if let Some(online) = online.filter(|_| !cx.stores.ui.online_heard) {
            put(cx.stores, |ui| &mut ui.online, online);
        }
    });
}

// Records a maximize event, which then wins over any read still answering.
pub fn maximized_changed(stores: &mut Stores, maximized: bool) {
    stores.ui.maximized_heard = true;
    put(stores, |ui| &mut ui.maximized, maximized);
}

// Reads whether the window is maximized unless a maximize event already arrived.
pub fn hydrate_maximized(cx: &mut Cx<'_>) {
    get_window_maximized(cx, |cx, _, maximized| {
        if !cx.stores.ui.maximized_heard {
            put(cx.stores, |ui| &mut ui.maximized, maximized);
        }
    });
}

// Records whether other windows cover the launcher window.
pub fn set_covered(stores: &mut Stores, covered: bool) {
    put(stores, |ui| &mut ui.covered, covered);
}

// Records whether the display is off, so nobody can see the window.
pub fn set_away(stores: &mut Stores, away: bool) {
    put(stores, |ui| &mut ui.away, away);
}

// Tells whether someone can see the window: the display is on and it is focused or uncovered.
pub fn seen(ui: &UiStore, focused: bool) -> bool {
    !ui.away && (focused || !ui.covered)
}

// Records whether the launcher is saving power.
pub fn set_power_save(stores: &mut Stores, power_save: bool) {
    put(stores, |ui| &mut ui.power_save, power_save);
}

// Records whether the launcher window has the focus.
pub fn set_focused(stores: &mut Stores, focused: bool) {
    put(stores, |ui| &mut ui.focused, focused);
}

// ------------ Session UI Store ------------
// Remembers the tab, view, range and game open on the Settings, Shaders, Mods and Playtime pages while running.
// A link to one game's shaders leaves its id here for the Shaders page to pick.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadersView {
    #[default]
    Overview,
    Options,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModsTab {
    #[default]
    Installed,
    Browse,
}

pub struct SessionUiStore {
    pub settings_cat: SettingsCategory,
    pub settings_game: GameId,
    pub shaders_view: ShadersView,
    pub shaders_game: Option<String>,
    pub mods_tab: ModsTab,
    pub playtime_range: PlaytimeRange,
    pub playtime_game: GameFilter,
}

impl Default for SessionUiStore {
    // Starts on General settings, the shaders overview, installed mods and a month of every game.
    fn default() -> SessionUiStore {
        SessionUiStore {
            settings_cat: SettingsCategory::General,
            settings_game: GameId::ALL[0],
            shaders_view: ShadersView::Overview,
            shaders_game: None,
            mods_tab: ModsTab::Installed,
            playtime_range: PlaytimeRange::Month,
            playtime_game: GameFilter::All,
        }
    }
}

// Sets one remembered field, marking the session changed only when the value differs.
fn put_session<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut SessionUiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.session);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::SESSION);
    }
}

// Remembers the settings category last open.
pub fn set_settings_cat(stores: &mut Stores, cat: SettingsCategory) {
    put_session(stores, |s| &mut s.settings_cat, cat);
}

// Remembers the game whose settings were last open.
pub fn set_settings_game(stores: &mut Stores, id: GameId) {
    put_session(stores, |s| &mut s.settings_game, id);
}

// Remembers whether the Shaders page shows the overview or the options.
pub fn set_shaders_view(stores: &mut Stores, view: ShadersView) {
    put_session(stores, |s| &mut s.shaders_view, view);
}

// Points the Shaders page at one game on its overview.
pub fn show_shaders_game(stores: &mut Stores, game_id: &str) {
    put_session(stores, |s| &mut s.shaders_view, ShadersView::Overview);
    put_session(stores, |s| &mut s.shaders_game, Some(game_id.to_string()));
}

// Remembers whether the Mods page shows installed mods or the browser.
pub fn set_mods_tab(stores: &mut Stores, tab: ModsTab) {
    put_session(stores, |s| &mut s.mods_tab, tab);
}

// Remembers the time range the Playtime page shows.
pub fn set_playtime_range(stores: &mut Stores, range: PlaytimeRange) {
    put_session(stores, |s| &mut s.playtime_range, range);
}

// Remembers which game the Playtime page is filtered to.
pub fn set_playtime_game(stores: &mut Stores, game: GameFilter) {
    put_session(stores, |s| &mut s.playtime_game, game);
}

// ------------ Modal Store ------------
// Which dialog is open: a confirm box or the install dialog for a game. Only one is open at a time.

#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<Option<String>>,
    pub danger: bool,
    pub on_confirm: Run,
}

#[derive(Clone)]
pub struct ConfirmExtra {
    pub label: String,
    pub run: Run,
    pub on_cancel: Run,
}

#[derive(Clone)]
pub enum Modal {
    Confirm(Confirm),
    Install(GameId),
}

#[derive(Default)]
pub struct ModalStore {
    pub modal: Option<Modal>,
    pub listed: Vec<String>,
    pub extra: Option<ConfirmExtra>,
    install_token: u64,
}

// Opens the dialog, replacing whichever one was open.
pub fn open(stores: &mut Stores, modal: Modal) {
    stores.modal.modal = Some(modal);
    stores.modal.listed.clear();
    stores.modal.extra = None;
    stores.changed.insert(Changed::MODAL);
}

// Opens a confirm box in place of any open dialog.
pub fn open_confirm(stores: &mut Stores, confirm: Confirm) {
    open(stores, Modal::Confirm(confirm));
}

// Opens a confirm box with a second choice beside its confirm button and a run for closing it without a choice.
pub fn open_extra_confirm(stores: &mut Stores, confirm: Confirm, extra: ConfirmExtra) {
    open(stores, Modal::Confirm(confirm));
    stores.modal.extra = Some(extra);
}

// Opens a confirm box that shows a scrolling list of lines under its message.
pub fn open_listed_confirm(stores: &mut Stores, confirm: Confirm, listed: Vec<String>) {
    open(stores, Modal::Confirm(confirm));
    stores.modal.listed = listed;
}

// Closes the open dialog, doing nothing when none is open.
pub fn close(stores: &mut Stores) {
    if stores.modal.modal.take().is_none() {
        return;
    }
    stores.changed.insert(Changed::MODAL);
}

// ------------ The Install Dialog ------------
// A game whose dialog data (a managed game's) or pictures are not ready yet waits up to a second for them, then opens
// only if no other dialog opened meanwhile and no newer install was asked for; a ready one opens at once.

// Opens a game's install dialog at once when ready, else after its data loads if nothing else opened.
pub fn open_install(cx: &mut Cx<'_>, id: GameId) {
    cx.stores.modal.install_token += 1;
    let token = cx.stores.modal.install_token;
    if install_ready(cx, id) {
        warm_install(cx, id);
        open(cx.stores, Modal::Install(id));
        return;
    }
    when_install_ready(cx, id, move |cx, _| {
        if token == cx.stores.modal.install_token && cx.stores.modal.modal.is_none() {
            open(cx.stores, Modal::Install(id));
        }
    });
}

// ------------ Notifications ------------
// The notification list and toasts, and the icon and colors each notification type is drawn with. The main window and
// the drawer each keep one.

// ------------ Notification Store ------------
// The notification list and the short lived toasts. Repeated errors in a row are collapsed so they don't flood the
// screen. Every rule takes the time it runs at, in milliseconds since the epoch.

const ERROR_DEDUPE_MS: f64 = 5000.0;
const MAX_ITEMS: usize = 50;
const MAX_TOASTS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NotifType {
    #[default]
    Info,
    Progress,
    Success,
    Warning,
    Error,
}

pub type Run = Rc<dyn Fn(&mut Cx<'_>, &mut Screens)>;

#[derive(Clone)]
pub struct NotifAction {
    pub label: String,
    pub run: Run,
}

#[derive(Clone)]
pub struct Notification {
    pub id: u64,
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub time: f64,
    pub read: bool,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
    pub target: Option<Target>,
}

#[derive(Clone)]
pub struct Notice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub action: Option<NotifAction>,
    pub key: Option<String>,
    pub target: Option<Target>,
}

impl Notice {
    // Makes a notice of the given type with no action and no key.
    pub fn new(kind: NotifType, title: String, text: String) -> Notice {
        Notice { kind, title, text, action: None, key: None, target: None }
    }

    // Sets the key under which a newer notice replaces an older one of any kind.
    pub fn key(mut self, key: Option<String>) -> Notice {
        self.key = key;
        self
    }

    // Adds a button with this label that runs the given action.
    pub fn action(mut self, label: String, run: Run) -> Notice {
        self.action = Some(NotifAction { label, run });
        self
    }

    // Sets the page, and maybe the game, a click on the notice's row opens.
    pub fn target(mut self, view: View, game: Option<GameId>) -> Notice {
        self.target = Some(Target { view, game });
        self
    }
}

// Builds the notification key a game's job work and outcome share, so each replaces the one before.
pub fn job_key(game_id: &str) -> String {
    format!("job:{game_id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub view: View,
    pub game: Option<GameId>,
}

// Adds the notice for a game's job under way, which the job's outcome replaces later.
pub fn job_working(stores: &mut Stores, id: GameId, title: String, text: String) {
    let key = Some(job_key(id.as_str()));
    let notice = Notice::new(NotifType::Progress, title, text).key(key).target(View::Downloads, Some(id));
    stores.notifications.push(notice, now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

#[derive(Default)]
pub struct Notifications {
    pub items: Vec<Notification>,
    pub toasts: Vec<Notification>,
    pub open: bool,
    made: u64,
    pub rev: u64,
    saved: u64,
}

impl Notifications {
    // Hands out the next notification id, never reused.
    fn next_id(&mut self) -> u64 {
        self.made += 1;
        self.made
    }

    // Marks the list changed, so the next turn keeps it on disk.
    fn touch(&mut self) {
        self.rev += 1;
    }

    // Adds a toast and drops the oldest ones past the toast limit.
    fn add_toast(&mut self, item: Notification) {
        self.toasts.push(item);
        let over = self.toasts.len().saturating_sub(MAX_TOASTS);
        self.toasts.drain(..over);
    }

    // Adds a notice with a toast while the panel is shut, replacing one under its key and skipping repeated errors.
    pub fn push(&mut self, notice: Notice, now_ms: f64) {
        let repeated = |item: &Notification| {
            item.kind == NotifType::Error
                && (item.text == notice.text || (notice.key.is_some() && item.key == notice.key))
                && now_ms - item.time < ERROR_DEDUPE_MS
        };
        if notice.kind == NotifType::Error && self.items.iter().any(repeated) {
            return;
        }
        if notice.key.is_some() {
            self.items.retain(|item| item.key != notice.key);
            self.toasts.retain(|item| item.key != notice.key);
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: self.open,
            action: notice.action,
            key: notice.key,
            target: notice.target,
        };
        if !self.open {
            self.add_toast(item.clone());
        }
        self.items.insert(0, item);
        self.items.truncate(MAX_ITEMS);
        self.touch();
    }

    // Shows a toast only, never kept in the list, and nothing while the panel is open.
    pub fn toast(&mut self, notice: Notice, now_ms: f64) {
        if self.open {
            return;
        }
        let item = Notification {
            id: self.next_id(),
            kind: notice.kind,
            title: notice.title,
            text: notice.text,
            time: now_ms,
            read: true,
            action: notice.action,
            key: None,
            target: notice.target,
        };
        self.add_toast(item);
    }

    // Removes a notification from the list and from the toasts.
    pub fn dismiss(&mut self, id: u64) {
        self.items.retain(|item| item.id != id);
        self.toasts.retain(|item| item.id != id);
        self.touch();
    }

    // Removes a toast while keeping its notification in the list.
    pub fn dismiss_toast(&mut self, id: u64) {
        self.toasts.retain(|item| item.id != id);
    }

    // Empties the notification list and the toasts.
    pub fn clear_all(&mut self) {
        self.items.clear();
        self.toasts.clear();
        self.touch();
    }

    // Opens the panel when closed and closes it when open.
    pub fn toggle_panel(&mut self) {
        let open = !self.open;
        self.set_open(open);
    }

    // Opens or closes the panel, and opening marks every notification read and clears the toasts.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if open {
            for item in &mut self.items {
                item.read = true;
            }
            self.toasts.clear();
            self.touch();
        }
    }

    // Gives the list to keep on disk when it changed since the last save, leaving out work still under way.
    pub fn unsaved(&mut self) -> Option<Value> {
        if self.rev == self.saved {
            return None;
        }
        self.saved = self.rev;
        let kept = self.items.iter().filter(|item| item.kind != NotifType::Progress).map(|item| {
            json!({
                "kind": kind_name(item.kind),
                "title": item.title,
                "text": item.text,
                "time": item.time,
                "read": item.read,
                "key": item.key,
                "view": item.target.map(|target| target.view.as_str()),
                "game": item.target.and_then(|target| target.game).map(GameId::as_str),
            })
        });
        Some(Value::Array(kept.collect()))
    }

    // Reads the kept list back, dropping notices older than a week and anything that does not read.
    pub fn restore(&mut self, kept: &Value, now_ms: f64) {
        let Some(kept) = kept.as_array() else {
            return;
        };
        let fresh = |item: &&Value| item["time"].as_f64().is_some_and(|time| now_ms - time < KEEP_FOR_MS);
        for item in kept.iter().filter(fresh).take(MAX_ITEMS) {
            let (Some(kind), Some(title)) = (item["kind"].as_str().and_then(kind_of), item["title"].as_str()) else {
                continue;
            };
            let target = item["view"].as_str().and_then(|view| view.parse::<View>().ok()).map(|view| Target {
                view,
                game: item["game"].as_str().and_then(|game| game.parse().ok()),
            });
            let id = self.next_id();
            self.items.push(Notification {
                id,
                kind,
                title: title.to_string(),
                text: item["text"].as_str().unwrap_or_default().to_string(),
                time: item["time"].as_f64().unwrap_or(now_ms),
                read: item["read"].as_bool().unwrap_or(true),
                action: None,
                key: item["key"].as_str().map(str::to_string),
                target,
            });
        }
        self.saved = self.rev;
    }
}

const KEEP_FOR_MS: f64 = 7.0 * 24.0 * 60.0 * 60.0 * 1000.0;
const KIND_NAMES: [(NotifType, &str); 5] = [
    (NotifType::Info, "info"),
    (NotifType::Progress, "progress"),
    (NotifType::Success, "success"),
    (NotifType::Warning, "warning"),
    (NotifType::Error, "error"),
];

// Returns the name a notification type is kept under.
fn kind_name(kind: NotifType) -> &'static str {
    KIND_NAMES.iter().find(|(known, _)| *known == kind).map_or("info", |(_, name)| name)
}

// Reads a notification type from its kept name.
fn kind_of(name: &str) -> Option<NotifType> {
    KIND_NAMES.iter().find(|(_, known)| *known == name).map(|(kind, _)| *kind)
}

const NOTIFICATIONS_KEY: &str = "notifications";

// Reads the notifications the last run kept.
pub fn restore_notifications(stores: &mut Stores) {
    if let Some(kept) = tray::get(NOTIFICATIONS_KEY) {
        stores.notifications.restore(&kept, now_ms());
    }
}

// Keeps the notification list on disk when it changed in this turn.
pub fn keep_notifications(stores: &mut Stores) {
    if let Some(list) = stores.notifications.unsaved() {
        tray::put(NOTIFICATIONS_KEY, list);
    }
}

// ------------ Notification Icons ------------
// Blue for information, violet for work under way, green when done, amber when it needs a look, red when it failed,
// each with its own icon so the color is never the only difference; `tint` and `edge` color an unread panel row.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotifColors {
    pub bg: Color,
    pub fg: Color,
    pub tint: Color,
    pub edge: Color,
}

// Builds a color from red, green, blue and an opacity.
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r, g, b, a }
}

// Builds an opaque color from a hex value like 0x93c5fd.
const fn hex(value: u32) -> Color {
    rgba((value >> 16) as u8, (value >> 8) as u8, value as u8, 1.0)
}

// Builds a type's badge, icon, row tint and edge colors from one base color.
const fn colors(r: u8, g: u8, b: u8, fg: u32, edge: f32) -> NotifColors {
    NotifColors { bg: rgba(r, g, b, 0.18), fg: hex(fg), tint: rgba(r, g, b, 0.07), edge: rgba(r, g, b, edge) }
}

// Returns the icon drawn for a notification type.
pub fn notif_icon(kind: NotifType) -> &'static [&'static str] {
    match kind {
        NotifType::Info => assets::INFO,
        NotifType::Progress => assets::ACTIVITY,
        NotifType::Success => assets::CHECK_CIRCLE_2,
        NotifType::Warning => assets::ALERT_TRIANGLE,
        NotifType::Error => assets::X_CIRCLE,
    }
}

// Returns the badge, icon, row tint and edge colors of a notification type.
pub const fn notif_icon_colors(kind: NotifType) -> NotifColors {
    match kind {
        NotifType::Info => colors(96, 165, 250, 0x93c5fd, 0.2),
        NotifType::Progress => colors(167, 139, 250, 0xc4b5fd, 0.2),
        NotifType::Success => colors(52, 211, 153, 0x6ee7b7, 0.2),
        NotifType::Warning => colors(250, 204, 21, 0xfcd34d, 0.2),
        NotifType::Error => colors(239, 68, 68, 0xfca5a5, 0.22),
    }
}

// ------------ Overlay Store ------------
// The overlay's status and config, each game's loader settings, the recording phase and whether the drawer shows.
// It is filled from the overlay events and from reads made when the backend says something changed.

#[derive(Clone, Debug, PartialEq)]
pub enum RecordPhase {
    Idle { reason: Option<String> },
    Starting,
    Recording { audio_warnings: Vec<String> },
    Failed(String),
}

impl Default for RecordPhase {
    // Starts idle with no reason given.
    fn default() -> RecordPhase {
        RecordPhase::Idle { reason: None }
    }
}

// Returns the recording phase an overlay record event moves to, or nothing for other events.
pub fn record_phase(name: &str, payload: &Value) -> Option<RecordPhase> {
    Some(match name {
        "overlay-record-starting" => RecordPhase::Starting,
        "overlay-record-started" => {
            RecordPhase::Recording { audio_warnings: payload.get("audioWarnings").map(strings).unwrap_or_default() }
        }
        "overlay-record-stopped" => {
            let reason = payload.get("reason").and_then(Value::as_str).filter(|reason| !reason.is_empty());
            RecordPhase::Idle { reason: reason.map(str::to_string) }
        }
        "overlay-record-cancelled" => RecordPhase::Idle { reason: None },
        "overlay-record-failed" => RecordPhase::Failed(
            payload
                .get("error")
                .and_then(Value::as_str)
                .map_or_else(|| t("overlay.captures.recordingFailed"), str::to_string),
        ),
        _ => return None,
    })
}

#[derive(Default)]
pub struct OverlayStore {
    pub status: Option<OverlayStatus>,
    pub config: Option<OverlayConfig>,
    pub loader: HashMap<GameId, Vec<LoaderSetting>>,
    pub record: RecordPhase,
    pub shown: bool,
}

// ------------ Changes ------------
// The events land here: a record event moves the phase, opening and closing the drawer flips `shown`, and the status,
// config and loader settings are read again when the backend says they changed.

// Marks the given change bit only when something actually changed.
fn mark_session(stores: &mut Stores, bit: Changed, changed: bool) {
    if changed {
        stores.changed.insert(bit);
    }
}

// Sets the recording phase, marking the overlay changed only when it differs.
pub fn set_record(stores: &mut Stores, phase: RecordPhase) {
    let changed = stores.overlay.record != phase;
    stores.overlay.record = phase;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Moves the recording phase when the event is a record event and ignores the rest.
pub fn record_event(stores: &mut Stores, name: &str, payload: &Value) {
    if let Some(phase) = record_phase(name, payload) {
        set_record(stores, phase);
    }
}

// Records whether the drawer is showing, marking the overlay changed only when it flips.
pub fn set_shown(stores: &mut Stores, shown: bool) {
    let changed = stores.overlay.shown != shown;
    stores.overlay.shown = shown;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores the overlay status, marking the overlay changed only when it differs.
pub fn set_status(stores: &mut Stores, status: Option<OverlayStatus>) {
    let changed = stores.overlay.status != status;
    stores.overlay.status = status;
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores a newly read overlay config, keeping the old one when the read failed.
pub fn set_config(stores: &mut Stores, config: Option<OverlayConfig>) {
    let changed = config.is_some() && stores.overlay.config != config;
    if changed {
        stores.overlay.config = config;
    }
    mark_session(stores, Changed::OVERLAY, changed);
}

// Stores a game's loader settings, marking the loader bit only when they differ.
pub fn set_loader(stores: &mut Stores, id: GameId, rows: Vec<LoaderSetting>) {
    let changed = stores.overlay.loader.get(&id) != Some(&rows);
    stores.overlay.loader.insert(id, rows);
    mark_session(stores, Changed::LOADER, changed);
}

// Reads the overlay status from the backend again.
pub fn reload_status(cx: &mut Cx<'_>) {
    get_overlay_status(cx, |cx, _, status| set_status(cx.stores, status));
}

// Reads the overlay config from the backend again.
pub fn reload_config(cx: &mut Cx<'_>) {
    get_overlay_config(cx, |cx, _, config| set_config(cx.stores, config));
}

// Reads a game's loader settings again, filed under the game the backend answered for.
pub fn reload_loader(cx: &mut Cx<'_>, id: GameId) {
    get_loader_settings(cx, Some(id), move |cx, _, read| {
        let game = read.game_id.as_deref().and_then(|game| game.parse::<GameId>().ok()).unwrap_or(id);
        set_loader(cx.stores, game, read.rows);
    });
}

// ------------ Content Stores ------------
// What the pages list: each game's links and official wallpaper media, the screenshots and clips for the
// gallery, and the installed mods and profiles the Mods page and the drawer share.

// ------------ Remote Content Store ------------
// Things fetched from the network rather than set by the user: each game's links and its official wallpaper media.

#[derive(Default)]
pub struct RemoteContent {
    pub links: HashMap<String, GameLinks>,
    pub media: HashMap<GameId, RemoteMedia>,
    pub media_hydrated: bool,
}

// Reads every game's links from the backend and stores them.
pub fn hydrate_links(cx: &mut Cx<'_>) {
    get_game_links(cx, |cx, _, links| {
        cx.stores.remote.links = links;
        cx.stores.changed.insert(Changed::REMOTE);
    });
}

// Replaces the stored wallpaper media wholesale and marks it as read.
pub fn apply_media(stores: &mut Stores, media: HashMap<GameId, RemoteMedia>) {
    stores.remote.media = media;
    stores.remote.media_hydrated = true;
    stores.changed.insert(Changed::REMOTE);
}

// Reads the official wallpaper media from the backend, then runs the given follow-up.
pub fn hydrate_media(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_wallpaper_media(cx, move |cx, screens, media| {
        apply_media(cx.stores, media);
        then(cx, screens);
    });
}

// ------------ Captures Store ------------
// The list of screenshots and clips for the gallery, with its filters, selection, favourites, copying and deleting.

const REFRESH_DELAY: Duration = Duration::from_millis(150);
const DELETE_CONCURRENCY: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    All,
    Screenshot,
    Clip,
}

// ------------ The Store ------------
// Only the newest list read lands, keeping just the selections that still exist; a failed read shows its error
// instead of loading forever. Selecting lasts while anything is selected, and a filter change clears the selection.

#[derive(Default)]
pub struct MediaStore {
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub hydrated: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub kind: KindFilter,
    pub game: Option<String>,
    pub favourites: bool,
    pub selected: HashSet<String>,
    pub missed: bool,
    pub truncated: bool,
    list_token: u64,
    refresh_token: u64,
}

impl MediaStore {
    // Starts a list read, clearing any error, and returns its number so only the newest one lands.
    pub fn begin_load(&mut self) -> u64 {
        self.list_token += 1;
        self.loading = true;
        self.error = None;
        self.list_token
    }

    // Takes the newest list read, or its error, keeping only selections that still exist.
    pub fn loaded(&mut self, token: u64, list: CaptureList) -> bool {
        if token != self.list_token {
            return false;
        }
        self.loading = false;
        self.hydrated = true;
        if !list.ok {
            self.error = Some(list.error.unwrap_or_else(|| t("ipc.captures.readFailed")));
            return true;
        }
        let known: HashSet<&str> = list.items.iter().map(|item| item.path.as_str()).collect();
        self.selected.retain(|path| known.contains(path.as_str()));
        self.items = list.items;
        self.folder = list.folder;
        self.truncated = list.truncated;
        true
    }

    // Adds a capture saved just now in its place by date, replacing the entry with the same path.
    pub fn insert(&mut self, item: MediaItem) {
        self.items.retain(|kept| kept.path != item.path);
        let at = self.items.iter().position(|kept| kept.taken_at < item.taken_at).unwrap_or(self.items.len());
        self.items.insert(at, item);
    }

    // Drops a deleted capture from the list and the selection.
    pub fn remove(&mut self, path: &str) {
        self.items.retain(|kept| kept.path != path);
        self.selected.remove(path);
    }

    // Sets the screenshot or clip filter and clears the selection.
    pub fn set_kind(&mut self, kind: KindFilter) {
        self.kind = kind;
        self.selected.clear();
    }

    // Sets the game filter and clears the selection.
    pub fn set_game(&mut self, game: Option<String>) {
        self.game = game;
        self.selected.clear();
    }

    // Turns the favourites filter on or off and clears the selection.
    pub fn set_favourites(&mut self, on: bool) {
        self.favourites = on;
        self.selected.clear();
    }

    // Selects a capture, or unselects it when it was already selected.
    pub fn toggle_selected(&mut self, path: &str) {
        if !self.selected.remove(path) {
            self.selected.insert(path.to_string());
        }
    }

    // Adds several captures to the selection.
    pub fn select_many(&mut self, paths: &[String]) {
        self.selected.extend(paths.iter().cloned());
    }

    // Marks the listed captures as favourites or not in the list.
    pub fn mark(&mut self, paths: &[String], on: bool) {
        for item in self.items.iter_mut().filter(|item| paths.contains(&item.path)) {
            item.favourite = on;
        }
    }
}

// ------------ Favourites And Copying ------------
// A favourite shows at once and the backend keeps it; if it could not, the list is read again. A copy tells how many
// went to the clipboard; a failure tells itself through the action's notice.

// Shows a favourite change at once and saves it, reading the list again if the save failed.
pub fn favour(cx: &mut Cx<'_>, paths: Vec<String>, on: bool) {
    if paths.is_empty() {
        return;
    }
    edit_media(cx, |media| media.mark(&paths, on));
    set_favourite(cx, &paths, on, |cx, _, saved| {
        if !saved {
            load(cx);
        }
    });
}

// Copies captures to the clipboard and toasts how many went.
pub fn copy(cx: &mut Cx<'_>, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let count = Arg::Number(paths.len() as f64);
    copy_captures(cx, &paths, move |cx, _, copied| {
        if copied {
            let text = tv("gallery.copied.text", &[("count", count)]);
            cx.stores.notifications.toast(Notice::new(NotifType::Success, t("gallery.copied.title"), text), now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// ------------ Deleting ------------
// A few at a time, counting every result; one notification tells what failed, then the list reloads.

pub struct Removal {
    paths: Vec<String>,
    next: usize,
    running: usize,
    deleted: usize,
    error: Option<String>,
}

impl Removal {
    // Starts a removal of the given captures with nothing deleted yet.
    pub fn new(paths: Vec<String>) -> Removal {
        Removal { paths, next: 0, running: 0, deleted: 0, error: None }
    }

    // Hands out the next capture to delete, or none when every one was handed out.
    pub fn take(&mut self) -> Option<String> {
        let path = self.paths.get(self.next)?.clone();
        self.next += 1;
        self.running += 1;
        Some(path)
    }

    // Counts one delete's result, keeping the first error, and tells whether the removal is done.
    pub fn done(&mut self, ok: bool, error: Option<String>) -> bool {
        self.running = self.running.saturating_sub(1);
        if ok {
            self.deleted += 1;
        } else if self.error.is_none() {
            self.error = error;
        }
        self.running == 0 && self.next >= self.paths.len()
    }

    // Returns the notice telling what failed to delete, or none when all were deleted.
    pub fn notice(&self) -> Option<Notice> {
        let failed = self.paths.len() - self.deleted;
        if failed == 0 {
            return None;
        }
        if self.deleted == 0 {
            let text = self.error.clone().unwrap_or_else(|| t("stores.media.noneDeleted"));
            return Some(Notice::new(NotifType::Error, t("stores.media.failedTitle"), text));
        }
        let error = self.error.clone().unwrap_or_else(|| t("stores.media.checkLogs"));
        let vars = [
            ("deleted", Arg::Number(self.deleted as f64)),
            ("failed", Arg::Number(failed as f64)),
            ("error", Arg::Text(error)),
        ];
        Some(Notice::new(NotifType::Warning, t("stores.media.partialTitle"), tv("stores.media.partialText", &vars)))
    }
}

type Removing = Rc<RefCell<(Removal, Option<Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, usize)>>)>>;

// Deletes the next capture, and after the last one posts the notice and reloads the list.
fn delete_next(cx: &mut Cx<'_>, removing: Removing) {
    let Some(path) = removing.borrow_mut().0.take() else {
        return;
    };
    delete_capture(cx, &path, move |cx, _screens, done| {
        let finished = removing.borrow_mut().0.done(done.ok, done.error);
        if !finished {
            return delete_next(cx, removing);
        }
        let (removal, then) = {
            let mut shared = removing.borrow_mut();
            (std::mem::replace(&mut shared.0, Removal::new(Vec::new())), shared.1.take())
        };
        if let Some(notice) = removal.notice() {
            cx.stores.notifications.push(notice, now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        for path in &removal.paths {
            cx.stores.media.selected.remove(path);
        }
        cx.stores.changed.insert(Changed::MEDIA);
        let deleted = removal.deleted;
        load_then(cx, move |cx, screens| {
            if let Some(then) = then {
                then(cx, screens, deleted);
            }
        });
    });
}

// Deletes captures a few at a time, then reloads the list and tells how many were deleted.
pub fn remove(cx: &mut Cx<'_>, paths: Vec<String>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, usize) + 'static) {
    if paths.is_empty() {
        load_then(cx, move |cx, screens| then(cx, screens, 0));
        return;
    }
    let workers = paths.len().min(DELETE_CONCURRENCY);
    let removing: Removing = Rc::new(RefCell::new((Removal::new(paths), Some(Box::new(then)))));
    for _ in 0..workers {
        delete_next(cx, removing.clone());
    }
}

// ------------ Loading ------------
// A delete waits for its reload's answer before it reports back.

// Reads the capture list from the backend.
pub fn load(cx: &mut Cx<'_>) {
    load_then(cx, |_, _| {});
}

// Reads the capture list, then runs the follow-up once the answer is in.
fn load_then(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    let token = cx.stores.media.begin_load();
    cx.stores.changed.insert(Changed::MEDIA);
    list_captures(cx, move |cx, screens, list| {
        if cx.stores.media.loaded(token, list) {
            cx.stores.changed.insert(Changed::MEDIA);
        }
        then(cx, screens);
    });
}

// Reads the capture list again after a short pause, folding quick repeat calls into one.
pub fn refresh_media(cx: &mut Cx<'_>) {
    cx.stores.media.refresh_token += 1;
    let token = cx.stores.media.refresh_token;
    cx.after(REFRESH_DELAY, move |cx, _| {
        if cx.stores.media.refresh_token == token {
            load(cx);
        }
    });
}

// Changes the captures store and marks the gallery as changed.
pub fn edit_media(cx: &mut Cx<'_>, change: impl FnOnce(&mut MediaStore)) {
    change(&mut cx.stores.media);
    cx.stores.changed.insert(Changed::MEDIA);
}

// ------------ Mods Stores ------------
// The mods state the Mods page and the drawer share: the installed mods for the current game and its mod profiles,
// and the risk warning shown wherever mods are turned on.

pub const MOD_RISK_WARNING: &str = "actions.enableMods.riskWarning";

// ------------ Single Flight ------------
// One request per game at a time: a refresh asked for while one runs waits for it and then runs once more, and an
// answer that is already out of date is dropped.

#[derive(Default)]
struct Flights {
    again: HashMap<String, bool>,
}

impl Flights {
    // Starts a request for the game, or marks it to run again and returns false when one already runs.
    fn begin(&mut self, game: &str) -> bool {
        match self.again.get_mut(game) {
            Some(again) => {
                *again = true;
                false
            }
            None => {
                self.again.insert(game.to_string(), false);
                true
            }
        }
    }

    // Ends the game's request and tells whether another was asked for meanwhile.
    fn finish(&mut self, game: &str) -> bool {
        self.again.remove(game).unwrap_or(false)
    }

    // Tells whether another request for the game was asked for while one runs.
    fn queued(&self, game: &str) -> bool {
        self.again.get(game).copied().unwrap_or(false)
    }
}

// Builds the key that names one mod file install for a game.
pub fn mod_install_key(game: &str, gb_mod_id: i64, file_id: i64) -> String {
    format!("{game}:{gb_mod_id}:{file_id}")
}

// Returns the key of any mod install running for the game, or nothing when none is.
pub fn active_install_for(installing: &HashSet<String>, game: &str) -> Option<String> {
    let prefix = format!("{game}:");
    installing.iter().find(|key| key.starts_with(&prefix)).cloned()
}

// Tells whether shown install progress is stale because the backend stopped and no install runs here.
pub fn progress_outlived(
    progress: Option<&ModProgress>,
    game: &str,
    installing: &HashSet<String>,
    running: Option<bool>,
) -> bool {
    progress.is_some_and(|p| p.game_id == game)
        && running == Some(false)
        && active_install_for(installing, game).is_none()
}

// ------------ Mods Store ------------
// The installed mods for the current game, the master mods switch, install progress and update checks.
// The drawer also counts mods changed since it opened that still need a reload in the game.

#[derive(Default)]
pub struct ModsStore {
    pub status: Option<ModsStatus>,
    pub master_enabled: bool,
    pub mods: Vec<ModEntry>,
    pub mods_error: bool,
    pub loaded_game: Option<String>,
    pub requested_game: Option<String>,
    pub progress: Option<ModProgress>,
    pub installed_game: Option<String>,
    pub updates: Vec<ModUpdate>,
    pub updates_game: Option<String>,
    pub checking_updates: bool,
    pub installing: HashSet<String>,
    pub pending: HashMap<String, u32>,
    pub reload_keys: HashMap<String, String>,
    flights: Flights,
    update_token: u64,
    reload_keys_requested: HashSet<String>,
    backfilled: HashSet<String>,
    auto_checked: HashSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FollowUps {
    pub backfill: bool,
    pub check_updates: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Finished {
    pub applied: bool,
    pub again: bool,
}

impl ModsStore {
    // Marks an install as running and tells whether it was not running already.
    pub fn begin_install(&mut self, key: &str) -> bool {
        self.installing.insert(key.to_string())
    }

    // Marks an install as finished.
    pub fn end_install(&mut self, key: &str) {
        self.installing.remove(key);
    }

    // Makes the game the requested one for profiles and tells whether a fetch should start now.
    pub fn begin_refresh(&mut self, game: &str) -> bool {
        self.requested_game = Some(game.to_string());
        self.flights.begin(game)
    }

    // Applies a fetched mods list unless a newer request superseded it, and says whether to fetch again.
    pub fn finish_refresh(
        &mut self,
        game: &str,
        status: ModsStatus,
        listed: Option<Vec<ModEntry>>,
    ) -> (Finished, FollowUps) {
        let stale = self.flights.queued(game) || self.requested_game.as_deref() != Some(game);
        let again = self.flights.finish(game) && self.requested_game.as_deref() == Some(game);
        if stale {
            return (Finished { applied: false, again }, FollowUps::default());
        }
        (Finished { applied: true, again }, self.apply_fetched(game, status, listed))
    }

    // Stores a game's status and mods and says whether a thumbnail backfill or update check is due.
    pub fn apply_fetched(&mut self, game: &str, status: ModsStatus, listed: Option<Vec<ModEntry>>) -> FollowUps {
        self.master_enabled = status.master_enabled;
        self.status = Some(status);
        self.mods_error = listed.is_none();
        self.mods = listed.unwrap_or_default();
        self.loaded_game = Some(game.to_string());
        let from_gamebanana = |m: &&ModEntry| m.source.kind == ModSourceKind::Gamebanana;
        let needs_art = self.mods.iter().filter(from_gamebanana).any(|m| m.thumbnail_url.is_none());
        let backfill = needs_art && self.backfilled.insert(game.to_string());
        let any_gamebanana = self.mods.iter().any(|m| from_gamebanana(&m));
        let check_updates = any_gamebanana && self.auto_checked.insert(game.to_string());
        FollowUps { backfill, check_updates }
    }

    // Starts a new update check and returns its token, so older answers are ignored.
    pub fn begin_updates(&mut self) -> u64 {
        self.update_token += 1;
        self.checking_updates = true;
        self.update_token
    }

    // Stores update results only when they answer the newest check, keeping old ones if the check failed.
    pub fn updates_checked(&mut self, token: u64, game: &str, updates: Option<Vec<ModUpdate>>) -> bool {
        if token != self.update_token {
            return false;
        }
        self.checking_updates = false;
        if let Some(updates) = updates {
            self.updates = updates;
            self.updates_game = Some(game.to_string());
        }
        true
    }

    // Removes one mod from the list of available updates.
    pub fn drop_update(&mut self, mod_id: &str) {
        self.updates.retain(|update| update.mod_id != mod_id);
    }

    // Turns the mods in the given folders on or off in the shown list without asking the backend.
    pub fn set_mods_enabled_local(&mut self, folders: &[String], enabled: bool) {
        for entry in self.mods.iter_mut().filter(|m| folders.contains(&m.folder_name)) {
            entry.enabled = enabled;
        }
    }

    // Changes a mod's enabled state or folder name in the shown list without asking the backend.
    pub fn patch_mod_local(&mut self, mod_id: &str, enabled: Option<bool>, folder_name: Option<&str>) {
        for entry in self.mods.iter_mut().filter(|m| m.mod_id == mod_id) {
            if let Some(enabled) = enabled {
                entry.enabled = enabled;
            }
            if let Some(folder) = folder_name {
                entry.folder_name = folder.to_string();
            }
        }
    }

    // Adds to the game's count of mod changes waiting for a reload in the game, ignoring zero.
    pub fn add_pending(&mut self, game: &str, count: u32) {
        if count > 0 {
            *self.pending.entry(game.to_string()).or_insert(0) += count;
        }
    }

    // Resets the game's count of mod changes waiting for a reload.
    pub fn clear_pending(&mut self, game: &str) {
        self.pending.insert(game.to_string(), 0);
    }

    // Tells whether the game is the one last asked for.
    pub fn is_requested(&self, game: &str) -> bool {
        self.requested_game.as_deref() == Some(game)
    }

    // Returns the game last asked for, or else the one last loaded.
    pub fn current_game(&self) -> Option<&str> {
        self.requested_game.as_deref().or(self.loaded_game.as_deref())
    }
}

// ------------ Mods Calls ------------
// A load reads the status, then the mods only when the game supports them and the master switch is on. After each
// load: one thumbnail backfill per game when some GameBanana mod has no picture, and one quiet update check per game.

// Marks the mods store as changed for this turn.
fn mark(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::MODS);
}

// Reads the game's mods status, then its mods only when it supports them and the master switch is on.
fn fetch_mods(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModsStatus, Option<Vec<ModEntry>>) + 'static,
) {
    get_mods_status(cx, id, move |cx, screens, status| {
        if !(status.supports_mods && status.master_enabled) {
            return then(cx, screens, status, Some(Vec::new()));
        }
        list_mods(cx, id, move |cx, screens, listed| then(cx, screens, status, listed));
    });
}

// Runs the thumbnail backfill and the quiet update check a load asked for.
fn follow_up(cx: &mut Cx<'_>, game: &str, follow: FollowUps) {
    if follow.backfill {
        let id = game.to_string();
        backfill_mod_thumbnails(cx, game, move |cx, _, updated| {
            if updated > 0.0 {
                refresh_if_current(cx, &id);
            }
        });
    }
    if follow.check_updates {
        check_updates(cx, game, false, |_, _, _| {});
    }
}

// Reloads the game's mods, merging overlapping refreshes into one more run, and ignores unknown games.
pub fn refresh(cx: &mut Cx<'_>, game: &str) {
    let Ok(id) = game.parse::<GameId>() else {
        return;
    };
    mark(cx);
    if !cx.stores.mods.begin_refresh(game) {
        return;
    }
    let game = game.to_string();
    fetch_mods(cx, id, move |cx, _, status, listed| {
        let (finished, follow) = cx.stores.mods.finish_refresh(&game, status, listed);
        if finished.applied {
            mark(cx);
            follow_up(cx, &game, follow);
        }
        if finished.again {
            refresh(cx, &game);
        }
    });
}

// Reloads the game's mods only when it is the game last asked for.
pub fn refresh_if_current(cx: &mut Cx<'_>, game: &str) {
    if cx.stores.mods.is_requested(game) {
        refresh(cx, game);
    }
}

pub struct PreparedMods {
    pub game: String,
    pub status: ModsStatus,
    listed: Option<Vec<ModEntry>>,
}

// Fetches a game's mods without showing them yet, so a page can commit them when it opens.
pub fn prepare(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, PreparedMods) + 'static) {
    cx.stores.mods.requested_game = Some(id.as_str().to_string());
    mark(cx);
    fetch_mods(cx, id, move |cx, screens, status, listed| {
        then(cx, screens, PreparedMods { game: id.as_str().to_string(), status, listed });
    });
}

// Shows prepared mods unless another game has been asked for since.
pub fn commit(cx: &mut Cx<'_>, prepared: PreparedMods) {
    if cx.stores.mods.requested_game.as_deref() != Some(prepared.game.as_str()) {
        return;
    }
    let follow = cx.stores.mods.apply_fetched(&prepared.game, prepared.status, prepared.listed);
    mark(cx);
    follow_up(cx, &prepared.game, follow);
}

// Checks the game's GameBanana mods for updates and keeps only the newest check's answer.
pub fn check_updates(
    cx: &mut Cx<'_>,
    game: &str,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModUpdate>>) + 'static,
) {
    let token = cx.stores.mods.begin_updates();
    mark(cx);
    let id = game.to_string();
    check_mod_updates(cx, game, force, move |cx, screens, updates| {
        if cx.stores.mods.updates_checked(token, &id, updates.clone()) {
            mark(cx);
        }
        then(cx, screens, updates);
    });
}

// Reads the master mods switch from the backend.
pub fn hydrate_master_enabled(cx: &mut Cx<'_>) {
    get_mods_master_enabled(cx, |cx, _, enabled| {
        cx.stores.mods.master_enabled = enabled;
        mark(cx);
    });
}

// Sets the shown mod install progress.
pub fn set_progress(cx: &mut Cx<'_>, progress: Option<ModProgress>) {
    cx.stores.mods.progress = progress;
    mark(cx);
}

// Takes an install progress event, clearing it when done and reloading the mods of the current game.
pub fn mod_progress(cx: &mut Cx<'_>, progress: ModProgress) {
    let done = progress.done && !progress.failed;
    let game = progress.game_id.clone();
    if done {
        cx.stores.mods.installed_game = Some(game.clone());
    }
    set_progress(cx, (!progress.done).then_some(progress));
    if done && cx.stores.mods.current_game() == Some(game.as_str()) {
        refresh(cx, &game);
    }
}

// Applies a change to the mods store and marks it as changed.
pub fn edit(cx: &mut Cx<'_>, change: impl FnOnce(&mut ModsStore)) {
    change(&mut cx.stores.mods);
    mark(cx);
}

// Reads the game's reload mods shortcut once, trying again later if the loader settings were empty.
pub fn load_reload_key(cx: &mut Cx<'_>, id: GameId) {
    let game = id.as_str().to_string();
    if !cx.stores.mods.reload_keys_requested.insert(game.clone()) {
        return;
    }
    get_loader_settings(cx, Some(id), move |cx, _, read| {
        if read.rows.is_empty() {
            cx.stores.mods.reload_keys_requested.remove(&game);
            return;
        }
        let row = read.rows.iter().find(|row| row.id == "reloadMods");
        let Some(accelerator) =
            row.and_then(|row| row.accelerator.as_deref()).map(str::trim).filter(|key| !key.is_empty())
        else {
            return;
        };
        cx.stores.mods.reload_keys.insert(game, accelerator.to_string());
        mark(cx);
    });
}

// Forgets the game's reload shortcut and reads it again if it had been read before.
pub fn reload_key_changed(cx: &mut Cx<'_>, id: GameId) {
    let store = &mut cx.stores.mods;
    let was = store.reload_keys_requested.remove(id.as_str());
    store.reload_keys.remove(id.as_str());
    if was {
        load_reload_key(cx, id);
    }
}

// ------------ Mod Profiles Store ------------
// A game's mod profiles and which one is active, plus create, rename, duplicate, delete and apply. Overlapping
// refreshes are merged into one request; a rename shows at once and goes back if it fails; one apply at a time.

#[derive(Default)]
pub struct ProfilesStore {
    pub profiles: Vec<ModProfile>,
    pub active_id: String,
    pub loaded_game: Option<String>,
    pub requested_game: Option<String>,
    pub applying: Option<String>,
    flights: Flights,
}

impl ProfilesStore {
    // Tells whether the game's profiles are both loaded and still the ones asked for.
    fn showing(&self, game: &str) -> bool {
        self.loaded_game.as_deref() == Some(game) && self.requested_game.as_deref() == Some(game)
    }

    // Stores the game's profiles and active profile, empty when the read failed.
    pub fn apply_list(&mut self, game: &str, list: Option<ModProfileList>) {
        let list = list.unwrap_or_default();
        self.profiles = list.profiles;
        self.active_id = list.active_id;
        self.loaded_game = Some(game.to_string());
    }

    // Makes the game the requested one for profiles and tells whether a fetch should start now.
    pub fn begin_refresh(&mut self, game: &str) -> bool {
        self.requested_game = Some(game.to_string());
        self.flights.begin(game)
    }

    // Applies a fetched profile list unless a newer request superseded it, and says whether to fetch again.
    pub fn finish_refresh(&mut self, game: &str, list: Option<ModProfileList>) -> Finished {
        let stale = self.flights.queued(game) || self.requested_game.as_deref() != Some(game);
        let again = self.flights.finish(game) && self.requested_game.as_deref() == Some(game);
        if !stale {
            self.apply_list(game, list);
        }
        Finished { applied: !stale, again }
    }

    // Renames a profile in the shown list and returns the list as it was before.
    pub fn rename_local(&mut self, profile_id: &str, name: &str) -> Vec<ModProfile> {
        let previous = self.profiles.clone();
        for profile in self.profiles.iter_mut().filter(|p| p.id == profile_id) {
            profile.name = name.to_string();
        }
        previous
    }

    // Replaces a profile with its updated members and counts, only while that game's profiles show.
    pub fn patch_members(&mut self, game: &str, profile_id: &str, updated: ModProfile, counts: ProfileCounts) {
        if !self.showing(game) {
            return;
        }
        for profile in self.profiles.iter_mut().filter(|p| p.id == profile_id) {
            let mod_count = counts.mod_count.unwrap_or(updated.mod_ids.len() as f64);
            let resolved_count = counts.resolved_count.unwrap_or(profile.resolved_count);
            *profile = ModProfile { mod_count, resolved_count, ..updated.clone() };
        }
    }
}

// Marks the profiles store as changed for this turn.
fn mark_profiles(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::PROFILES);
}

// Reloads the game's mod profiles, merging overlapping refreshes, and ignores unknown games.
pub fn refresh_profiles(cx: &mut Cx<'_>, game: &str) {
    let Ok(id) = game.parse::<GameId>() else {
        return;
    };
    mark_profiles(cx);
    if !cx.stores.profiles.begin_refresh(game) {
        return;
    }
    let game = game.to_string();
    list_mod_profiles(cx, id, move |cx, _, list| {
        let finished = cx.stores.profiles.finish_refresh(&game, list);
        if finished.applied {
            mark_profiles(cx);
        }
        if finished.again {
            refresh_profiles(cx, &game);
        }
    });
}

// Reloads the game's mod profiles only when it is the game last asked for.
pub fn refresh_profiles_if_current(cx: &mut Cx<'_>, game: &str) {
    if cx.stores.profiles.requested_game.as_deref() == Some(game) {
        refresh_profiles(cx, game);
    }
}

pub struct PreparedProfiles {
    pub game: String,
    list: Option<ModProfileList>,
}

// Fetches a game's mod profiles without showing them yet, so a page can commit them when it opens.
pub fn prepare_profiles(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, PreparedProfiles) + 'static,
) {
    cx.stores.profiles.requested_game = Some(id.as_str().to_string());
    mark_profiles(cx);
    list_mod_profiles(cx, id, move |cx, screens, list| {
        then(cx, screens, PreparedProfiles { game: id.as_str().to_string(), list });
    });
}

// Shows prepared profiles unless another game has been asked for since.
pub fn commit_profiles(cx: &mut Cx<'_>, prepared: PreparedProfiles) {
    if cx.stores.profiles.requested_game.as_deref() != Some(prepared.game.as_str()) {
        return;
    }
    cx.stores.profiles.apply_list(&prepared.game, prepared.list);
    mark_profiles(cx);
}

// Creates a mod profile and reloads the list when it worked.
pub fn create_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    create_mod_profile(cx, id, name, move |cx, screens, created| {
        if created.is_some() {
            refresh_profiles_if_current(cx, id.as_str());
        }
        then(cx, screens, created);
    });
}

// Renames a profile at once and puts the old name back if the backend refuses.
pub fn rename_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str, name: &str) {
    let previous = cx.stores.profiles.rename_local(profile_id, name);
    mark_profiles(cx);
    rename_mod_profile(cx, id, profile_id, name, move |cx, _, ok| {
        if !ok {
            cx.stores.profiles.profiles = previous;
            mark_profiles(cx);
        }
    });
}

// Deletes a mod profile and reloads the list when it worked.
pub fn remove_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str) {
    delete_mod_profile(cx, id, profile_id, move |cx, _, ok| {
        if ok {
            refresh_profiles_if_current(cx, id.as_str());
        }
    });
}

// Duplicates a mod profile and reloads the list when it worked.
pub fn duplicate_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str) {
    duplicate_mod_profile(cx, id, profile_id, move |cx, _, copy| {
        if copy.is_some() {
            refresh_profiles_if_current(cx, id.as_str());
        }
    });
}

// Applies a mod profile, answering nothing at once when another apply is still running.
pub fn apply_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ApplyProfileResult>) + 'static,
) {
    if cx.stores.profiles.applying.is_some() {
        cx.after(std::time::Duration::ZERO, move |cx, screens| then(cx, screens, None));
        return;
    }
    cx.stores.profiles.applying = Some(profile_id.to_string());
    mark_profiles(cx);
    apply_mod_profile(cx, id, profile_id, move |cx, screens, result| {
        if let Some(result) = result.as_ref().filter(|_| cx.stores.profiles.showing(id.as_str())) {
            cx.stores.profiles.active_id = result.active_id.clone();
        }
        cx.stores.profiles.applying = None;
        mark_profiles(cx);
        refresh_profiles_if_current(cx, id.as_str());
        then(cx, screens, result);
    });
}

// Adds and removes a profile's mods, patches the shown profile and reloads the list.
pub fn set_profile_members(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    add: Vec<String>,
    remove: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let profile = profile_id.to_string();
    set_mod_profile_members(cx, id, profile_id, add, remove, move |cx, screens, updated| {
        let Some((updated, counts)) = updated else {
            return then(cx, screens, false);
        };
        cx.stores.profiles.patch_members(id.as_str(), &profile, updated, counts);
        mark_profiles(cx);
        refresh_profiles_if_current(cx, id.as_str());
        then(cx, screens, true);
    });
}

// Reloads the mods and profiles shown when the backend says a game's mods changed.
pub fn mods_status_changed(cx: &mut Cx<'_>, changed: Option<&str>) {
    let target =
        cx.stores.mods.current_game().map_or_else(|| cx.stores.ui.active_game.as_str().to_string(), str::to_string);
    if changed.is_none_or(|changed| changed == target) {
        refresh(cx, &target);
    }
    let profiles = &cx.stores.profiles;
    let profiles_target = profiles.requested_game.clone().or_else(|| profiles.loaded_game.clone());
    if let Some(target) = profiles_target.filter(|target| changed.is_none_or(|changed| changed == target)) {
        refresh_profiles(cx, &target);
    }
}

// ------------ Launcher Update Store ------------
// The update (or rollback) the backend has downloaded and checked, installing it now or on its own when nothing is
// running, checking again, and the cards that offer it and its release page.

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub info: UpdateInfo,
    pub is_downgrade: bool,
}

// ------------ The Store ------------
// Besides what the Launcher tab shows, the versions held back from installing on their own and those used up.
// Also the rollback cards closed, and two counters that drop answers made stale by a newer change or announcement.

#[derive(Default)]
pub struct LauncherUpdateStore {
    pub status: UpdatePhase,
    pub offer: Option<Offer>,
    pub ready_version: Option<String>,
    pub error: String,
    pub installing: bool,
    pub checking: bool,
    pub auto_restart_version: Option<String>,
    pub ready_card_version: Option<String>,
    pub rollback_card_version: Option<String>,
    pub whats_new: Option<(String, String)>,
    change_seq: u64,
    announce_seq: u64,
    auto_install_in_flight: bool,
    held: HashSet<String>,
    exhausted: HashSet<String>,
    dismissed_rollbacks: HashSet<String>,
}

// Marks the launcher update as changed.
fn mark_update(stores: &mut Stores) {
    stores.changed.insert(Changed::LAUNCHER_UPDATE);
}

// Tells whether the user chose automatic launcher updates.
fn auto_behavior(stores: &Stores) -> bool {
    stores.settings.value("updateBehavior") == "auto"
}

// Holds a version back from installing on its own and shows its manual install card with the error.
fn hold_for_manual_install(stores: &mut Stores, version: &str, error: Option<String>) {
    let update = &mut stores.launcher_update;
    update.held.insert(version.to_string());
    update.change_seq += 1;
    update.status = UpdatePhase::Error;
    update.error = error
        .filter(|error| !error.is_empty())
        .unwrap_or_else(|| tv("stores.launcherUpdate.manualInstall", &[("version", Arg::Text(version.to_string()))]));
    if update.auto_restart_version.as_deref() == Some(version) {
        update.auto_restart_version = None;
    }
    update.ready_card_version = Some(version.to_string());
    mark_update(stores);
}

// Notes that a version's automatic tries are used up, holding it for a manual install once when on auto.
fn note_exhausted(stores: &mut Stores, version: &str) {
    if !stores.launcher_update.exhausted.insert(version.to_string()) {
        return;
    }
    if stores.launcher_update.auto_restart_version.as_deref() == Some(version) {
        dismiss_auto_restart(stores);
    }
    if stores.launcher_update.held.contains(version) || !auto_behavior(stores) {
        return;
    }
    hold_for_manual_install(stores, version, None);
}

// Posts an error notice unless the launcher settings are open and already show it.
fn notice_unless_shown(stores: &mut Stores, title: String, error: String) {
    let in_settings =
        stores.ui.active_view == View::Settings && stores.session.settings_cat == SettingsCategory::Launcher;
    if in_settings {
        return;
    }
    stores.notifications.push(Notice::new(NotifType::Error, title, error), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Builds the offer for a state read, keeping the current one when it is the same version.
fn offer_from_snapshot(stores: &Stores, s: &UpdateSnapshot) -> Option<Offer> {
    let version = s.version.as_ref()?;
    if let Some(current) = stores.launcher_update.offer.as_ref().filter(|offer| offer.info.version == *version) {
        return Some(current.clone());
    }
    let info = UpdateInfo {
        version: version.clone(),
        current_version: stores.ui.app_version.clone(),
        url: s.url.clone().unwrap_or_default(),
        is_downgrade: Some(s.is_downgrade),
        rollback_allowed: s.is_downgrade.then_some(true),
    };
    Some(Offer { info, is_downgrade: s.is_downgrade })
}

// Sets the version that is ready to install, marking a change only when it differs.
pub fn mark_update_ready(stores: &mut Stores, version: Option<String>) {
    if stores.launcher_update.ready_version != version {
        stores.launcher_update.ready_version = version;
        mark_update(stores);
    }
}

// Shows the rollback card for a version unless the user already closed it.
fn show_rollback(stores: &mut Stores, version: Option<String>) {
    let next = version.filter(|version| !stores.launcher_update.dismissed_rollbacks.contains(version));
    if stores.launcher_update.rollback_card_version != next {
        stores.launcher_update.rollback_card_version = next;
        mark_update(stores);
    }
}

// Tells whether a game, download or mod install is running, so a restart must wait or ask.
pub fn launcher_busy(stores: &Stores) -> bool {
    let (games, mods) = (&stores.games, &stores.mods);
    !games.running.is_empty()
        || !games.launching.is_empty()
        || stores.queue.jobs.iter().any(is_active_job)
        || !mods.installing.is_empty()
        || mods.progress.is_some()
}

// Tells whether a version may install on its own: on auto, not held, used up or a downgrade.
pub fn can_auto_install(stores: &Stores, version: &str) -> bool {
    let update = &stores.launcher_update;
    !update.auto_install_in_flight
        && !update.installing
        && !update.held.contains(version)
        && !update.exhausted.contains(version)
        && !update.offer.as_ref().is_some_and(|offer| offer.is_downgrade)
        && auto_behavior(stores)
}

// ------------ Reading the State ------------

// Takes a state read unless a change came since it was asked, keeping a held version's error.
pub fn hydrated(stores: &mut Stores, seq: u64, snapshot: Option<UpdateSnapshot>) {
    let Some(s) = snapshot.filter(|_| seq == stores.launcher_update.change_seq) else {
        return;
    };
    let ready = s.state == UpdatePhase::Ready;
    mark_update_ready(stores, s.version.clone().filter(|_| ready && !s.is_downgrade));
    show_rollback(stores, s.version.clone().filter(|_| ready && s.is_downgrade));
    let offer = offer_from_snapshot(stores, &s);
    let update = &mut stores.launcher_update;
    let held = s.version.as_ref().is_some_and(|version| update.held.contains(version));
    update.status = if held && update.status == UpdatePhase::Error { UpdatePhase::Error } else { s.state };
    if offer.is_none() {
        update.ready_card_version = None;
    }
    update.offer = offer;
    update.error = match (&s.state, s.error.clone()) {
        (UpdatePhase::Error, error) => error.unwrap_or_else(|| update.error.clone()),
        _ if held => update.error.clone(),
        _ => String::new(),
    };
    mark_update(stores);
    if let Some(version) = s.version.filter(|_| s.auto_exhausted && ready) {
        note_exhausted(stores, &version);
    }
}

// Reads the update state from the backend, then runs the follow-up.
pub fn hydrate_update(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    let seq = cx.stores.launcher_update.change_seq;
    get_launcher_update_state(cx, move |cx, screens, snapshot| {
        hydrated(cx.stores, seq, snapshot);
        then(cx, screens);
    });
}

// ------------ Installing and Checking ------------
// Installing now, Check now (Try again after a failure, which installs when an update is already waiting), and the
// automatic install once nothing is running. A restart while something runs asks first.

// Installs the update and restarts, showing an error notice if it could not start.
pub fn install(cx: &mut Cx<'_>) {
    let update = &mut cx.stores.launcher_update;
    if update.installing {
        return;
    }
    update.change_seq += 1;
    update.installing = true;
    update.error.clear();
    mark_update(cx.stores);
    updater_install_and_restart(cx, |cx, _, result| {
        let Err(error) = result else {
            return;
        };
        let update = &mut cx.stores.launcher_update;
        update.change_seq += 1;
        update.installing = false;
        update.status = UpdatePhase::Error;
        update.error = error.clone();
        mark_update(cx.stores);
        if !error.is_empty() {
            notice_unless_shown(cx.stores, t("stores.launcherUpdate.startFailed"), error);
        }
    });
}

// Checks for a launcher update now, unless one is checking or installing, then reads the state again.
pub fn check_now(cx: &mut Cx<'_>) {
    let update = &mut cx.stores.launcher_update;
    if update.checking || update.installing {
        return;
    }
    update.change_seq += 1;
    update.checking = true;
    mark_update(cx.stores);
    check_launcher_update(cx, |cx, _, result| {
        let update = &mut cx.stores.launcher_update;
        update.checking = false;
        if let Err(error) = result {
            update.change_seq += 1;
            update.status = UpdatePhase::Error;
            update.error = error;
            mark_update(cx.stores);
            return;
        }
        mark_update(cx.stores);
        hydrate_update(cx, |_, _| {});
    });
}

// Restarts to install when an offer is ready, or checks for an update again.
pub fn retry(cx: &mut Cx<'_>) {
    if cx.stores.launcher_update.offer.is_some() {
        restart_for_update(cx);
    } else {
        check_now(cx);
    }
}

// Installs the ready update on its own when allowed and idle, holding it for manual install on failure.
pub fn auto_install(cx: &mut Cx<'_>) {
    let version = cx.stores.launcher_update.ready_version.clone();
    let Some(version) = version.filter(|version| can_auto_install(cx.stores, version) && !launcher_busy(cx.stores))
    else {
        cx.stores.launcher_update.auto_restart_version = None;
        mark_update(cx.stores);
        return;
    };
    cx.stores.launcher_update.auto_install_in_flight = true;
    updater_auto_install(cx, move |cx, _, outcome| {
        if outcome == AutoInstall::Started {
            return;
        }
        let update = &mut cx.stores.launcher_update;
        update.auto_restart_version = None;
        update.auto_install_in_flight = false;
        mark_update(cx.stores);
        let error = match outcome {
            AutoInstall::Deferred { exhausted: false } | AutoInstall::Started => return,
            AutoInstall::Deferred { exhausted: true } => {
                cx.stores.launcher_update.exhausted.insert(version.clone());
                None
            }
            AutoInstall::Failed(error) => error,
        };
        hold_for_manual_install(cx.stores, &version, error);
    });
}

// Shows the automatic restart countdown for a version once a fresh read confirms it is still due.
pub fn announce_auto_restart(cx: &mut Cx<'_>, version: &str) {
    let update = &cx.stores.launcher_update;
    if update.auto_restart_version.as_deref() == Some(version) || !can_auto_install(cx.stores, version) {
        return;
    }
    cx.stores.launcher_update.announce_seq += 1;
    let (seq, version) = (cx.stores.launcher_update.announce_seq, version.to_string());
    get_launcher_update_state(cx, move |cx, _, snapshot| {
        let stores = &mut *cx.stores;
        if seq != stores.launcher_update.announce_seq {
            return;
        }
        if snapshot.is_some_and(|s| s.auto_exhausted && s.version.as_deref() == Some(version.as_str())) {
            note_exhausted(stores, &version);
            return;
        }
        let update = &stores.launcher_update;
        let shown = update.auto_restart_version.as_deref() == Some(version.as_str());
        if shown || !can_auto_install(stores, &version) || update.ready_version.as_deref() != Some(version.as_str()) {
            return;
        }
        if launcher_busy(stores) {
            return;
        }
        stores.launcher_update.auto_restart_version = Some(version);
        mark_update(stores);
    });
}

// Cancels the automatic restart and holds that version back from installing on its own.
pub fn postpone_auto_restart(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    update.announce_seq += 1;
    if let Some(version) = update.auto_restart_version.take() {
        update.held.insert(version);
    }
    mark_update(stores);
}

// Hides the automatic restart countdown and drops any pending announcement.
pub fn dismiss_auto_restart(stores: &mut Stores) {
    stores.launcher_update.announce_seq += 1;
    stores.launcher_update.auto_restart_version = None;
    mark_update(stores);
}

// Closes the update ready card.
pub fn dismiss_ready_card(stores: &mut Stores) {
    stores.launcher_update.ready_card_version = None;
    mark_update(stores);
}

// Reads what is new in this version, once after an update, for the update banner's card.
pub fn hydrate_whats_new(cx: &mut Cx<'_>) {
    take_whats_new(cx, |cx, _, note| {
        if note.is_some() {
            cx.stores.launcher_update.whats_new = note;
            mark_update(cx.stores);
        }
    });
}

// Closes the card that shows what is new in this version.
pub fn dismiss_whats_new(stores: &mut Stores) {
    stores.launcher_update.whats_new = None;
    mark_update(stores);
}

// Closes the rollback card and remembers it stays closed for that version.
pub fn dismiss_rollback_card(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    if let Some(version) = update.rollback_card_version.take() {
        update.dismissed_rollbacks.insert(version);
    }
    mark_update(stores);
}

// Installs the update now, asking first when a game, download or mod install is running.
pub fn restart_for_update(cx: &mut Cx<'_>) {
    if cx.stores.launcher_update.installing {
        return;
    }
    if !launcher_busy(cx.stores) {
        install(cx);
        return;
    }
    let confirm = Confirm {
        title: t("stores.launcherUpdate.restart.title"),
        message: t("stores.launcherUpdate.restart.message"),
        confirm_label: Some(t("stores.launcherUpdate.restart.confirm")),
        cancel_label: None,
        danger: false,
        on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| install(cx)),
    };
    open_confirm(cx.stores, confirm);
}

// Starts the automatic update when allowed and idle, at once in power save or after a countdown.
pub fn try_auto_update(cx: &mut Cx<'_>) {
    let Some(version) = cx.stores.launcher_update.ready_version.clone() else {
        return;
    };
    if launcher_busy(cx.stores) || !can_auto_install(cx.stores, &version) {
        return;
    }
    if cx.stores.ui.power_save {
        auto_install(cx);
    } else {
        announce_auto_restart(cx, &version);
    }
}

// ------------ Events ------------
// An announced update becomes the offer (a rollback only while rollbacks are allowed) and is installed on its own or
// put up on its card; a withdrawn one clears every card and its notices.

// Makes an announced update the offer and sets the cards, keeping a held version's error.
pub fn offered(stores: &mut Stores, info: UpdateInfo) {
    let is_downgrade = info.is_downgrade == Some(true);
    let restartable = !is_downgrade || info.rollback_allowed != Some(false);
    let version = info.version.clone();
    stores.launcher_update.change_seq += 1;
    mark_update_ready(stores, (!is_downgrade).then(|| version.clone()));
    show_rollback(stores, (is_downgrade && restartable).then(|| version.clone()));
    let update = &mut stores.launcher_update;
    let held = update.held.contains(&version);
    update.offer = Some(Offer { info, is_downgrade });
    if !(held && update.status == UpdatePhase::Error) {
        update.status = if restartable { UpdatePhase::Ready } else { UpdatePhase::Idle };
    }
    if !held {
        update.error.clear();
    }
    mark_update(stores);
}

// Takes an update announcement, installing it on its own when on auto or showing its card otherwise.
pub fn update_available(cx: &mut Cx<'_>, payload: &Value) {
    let info = update_info(payload);
    if info.is_downgrade != Some(true) {
        mark_update_ready(cx.stores, Some(info.version.clone()));
        if auto_behavior(cx.stores) {
            try_auto_update(cx);
        } else {
            cx.stores.launcher_update.ready_card_version = Some(info.version.clone());
        }
    }
    offered(cx.stores, info);
}

// Clears a withdrawn update's offer, cards and ready notices.
pub fn discarded(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    update.change_seq += 1;
    update.announce_seq += 1;
    update.offer = None;
    update.status = UpdatePhase::Idle;
    update.error.clear();
    update.auto_restart_version = None;
    update.ready_card_version = None;
    update.rollback_card_version = None;
    mark_update_ready(stores, None);
    mark_update(stores);
}

// Clears a withdrawn update, then reads the update state again.
pub fn update_discarded(cx: &mut Cx<'_>) {
    discarded(cx.stores);
    hydrate_update(cx, |_, _| {});
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use serde_json::json;

    use crate::views::ipc::{FpsUnlockState, MediaType};

    use super::*;

    // ------------ Stores Tests ------------
    // The bits are distinct, and `Seq` keeps the newest write: an older reply is dropped, an older confirm refused.

    const ALL: &[Changed] = &[
        Changed::UI,
        Changed::SETTINGS,
        Changed::CUSTOMIZATION,
        Changed::LIBRARY,
        Changed::GAMES,
        Changed::QUEUE,
        Changed::DOWNLOADS,
        Changed::MODS,
        Changed::PROFILES,
        Changed::LAUNCHER_UPDATE,
        Changed::MODAL,
        Changed::NOTIFICATIONS,
        Changed::PLAYTIME,
        Changed::REMOTE,
        Changed::MEDIA,
        Changed::SESSION,
        Changed::SHADERS,
        Changed::OVERLAY,
        Changed::LOADER,
        Changed::FPS,
        Changed::LANGUAGE,
        Changed::NOW,
    ];

    #[test]
    fn every_bit_is_one_distinct_bit() {
        let mut seen = Changed::NONE;
        for &bit in ALL {
            assert_eq!(bit.0.count_ones(), 1, "{bit:?}");
            assert!(!seen.meets(bit), "{bit:?} is used twice");
            seen.insert(bit);
        }
        assert_eq!(seen.0.count_ones() as usize, ALL.len());
    }

    #[test]
    fn bits_meet_only_when_they_share_one() {
        let read = Changed::SETTINGS | Changed::LANGUAGE;
        assert!(read.meets(Changed::LANGUAGE));
        assert!(!read.meets(Changed::QUEUE | Changed::NOW));
        assert!(!Changed::NONE.meets(read));
        let mut changed = Changed::QUEUE;
        changed.insert(Changed::SETTINGS);
        assert!(read.meets(changed));
        changed.clear();
        assert_eq!(changed, Changed::NONE);
    }

    #[test]
    fn the_newest_write_settles_and_clears_its_key() {
        let mut seq = Seq::default();
        let n = seq.begin("language");
        assert!(seq.pending(&"language"));
        assert!(!seq.pending(&"timeFormat"));
        assert!(seq.settle(&"language", n));
        assert!(!seq.pending(&"language"));
    }

    #[test]
    fn an_older_reply_is_dropped_while_a_newer_write_waits() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        let other = seq.begin("timeFormat");
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.pending(&"uiScale"));
        assert!(seq.settle(&"uiScale", second));
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.settle(&"timeFormat", other));
    }

    #[test]
    fn an_older_confirm_is_refused() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        assert!(seq.confirm("uiScale", second));
        assert!(!seq.confirm("uiScale", first));
        assert!(!seq.confirm("uiScale", second));
        assert!(seq.confirm("timeFormat", first));
    }

    // ------------ Games Store Tests ------------
    // Installed games keep only their own update state, launching ends when running starts, and a slow read of the
    // running games loses to a newer start or stop.

    fn versions() -> GameUpdateVersions {
        GameUpdateVersions::default()
    }

    #[test]
    fn drops_the_update_state_of_a_game_that_is_no_longer_installed() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Genshin, GameId::Hsr]);
        store.set_update(GameId::Genshin, true, Some(versions()));
        store.set_update(GameId::Hsr, true, Some(versions()));
        assert!(store.set_installed(vec![GameId::Hsr]));
        assert_eq!(store.updates, [GameId::Hsr]);
        assert_eq!(store.update_versions.keys().copied().collect::<Vec<_>>(), [GameId::Hsr]);
    }

    #[test]
    fn keeps_the_same_update_state_when_nothing_was_uninstalled() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Hsr]);
        store.set_update(GameId::Hsr, true, Some(versions()));
        let before = (store.updates.clone(), store.update_versions.clone());
        assert!(store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
        assert_eq!((store.updates.clone(), store.update_versions.clone()), before);
        assert!(!store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
    }

    #[test]
    fn launching_ends_when_the_game_starts_running() {
        let mut store = GamesStore::default();
        assert!(store.set_launching(GameId::Zzz, true, true));
        assert_eq!((store.launching.len(), store.launching_via_steam.len()), (1, 1));
        assert!(!store.set_launching(GameId::Zzz, true, true));
        assert!(store.started(GameId::Zzz));
        assert!(store.launching.is_empty() && store.launching_via_steam.is_empty());
        assert!(store.stopped(None));
        assert!(store.running.is_empty());
    }

    #[test]
    fn a_running_read_from_before_a_start_or_stop_is_dropped() {
        let mut store = GamesStore::default();
        let epoch = store.seed_epoch();
        store.started(GameId::Wuwa);
        assert!(!store.seeded(epoch, Vec::new()));
        assert_eq!(store.running, [GameId::Wuwa]);
        let fresh = store.seed_epoch();
        assert!(store.seeded(fresh, vec![GameId::Wuwa, GameId::Hsr]));
    }

    #[test]
    fn an_update_without_versions_keeps_the_known_ones_until_it_goes_away() {
        let mut store = GamesStore::default();
        let known = GameUpdateVersions { latest_version: Some("2.0".to_string()), ..versions() };
        store.set_update(GameId::Wuwa, true, Some(known.clone()));
        assert!(!store.set_update(GameId::Wuwa, true, None));
        assert_eq!(store.update_versions.get(&GameId::Wuwa), Some(&known));
        assert!(store.set_update(GameId::Wuwa, false, None));
        assert!(store.updates.is_empty() && store.update_versions.is_empty());
    }

    #[test]
    fn the_fps_unlock_state_is_kept_per_game_and_cleared_when_the_game_stops() {
        let mut stores = Stores::default();
        let status = |id: &str| FpsUnlockStatus { game_id: id.to_string(), state: FpsUnlockState::Ready, error: None };
        fps_unlock_status(&mut stores, status("wuwa"));
        fps_unlock_status(&mut stores, status("nope"));
        assert!(stores.changed.meets(Changed::FPS));
        assert_eq!(stores.games.fps_unlock.len(), 1);
        stores.changed.clear();
        game_stopped(&mut stores, Some(GameId::Wuwa));
        assert!(stores.games.fps_unlock.is_empty() && stores.changed.meets(Changed::FPS));
    }

    #[test]
    fn a_listed_game_carries_its_pending_install_and_its_quality_switch_only_when_installed() {
        let info = |id, installed, switch| GameInfo { id, installed, pending_install: None, quality_switch: switch };
        let pending = PendingInstall { path: "D:/Games".to_string(), version_type: "default".to_string() };
        let games = [
            info(GameId::Wuwa, true, Some(ResourceQuality::Uhd)),
            GameInfo { pending_install: Some(pending.clone()), ..info(GameId::Zzz, false, Some(ResourceQuality::Sd)) },
        ];
        let mut store = GamesStore::default();
        assert!(store.apply_listed(&games));
        assert_eq!(store.installed, [GameId::Wuwa]);
        assert_eq!(store.pending_installs.get(&GameId::Zzz), Some(&pending));
        assert_eq!(store.quality_switches.len(), 1);
        assert!(!store.apply_listed(&games));
    }

    // ------------ Queue Store Tests ------------
    // Equal job lists change nothing once hydrated, any listed field counts as a change, and a watch takes only a job
    // that appears after it began.

    fn job(game_id: &str, kind: &str, phase: &str) -> QueueJob {
        QueueJob {
            id: game_id.to_string(),
            game_id: game_id.to_string(),
            kind: kind.to_string(),
            base_kind: Some(kind.to_string()),
            phase: phase.to_string(),
            ..QueueJob::default()
        }
    }

    #[test]
    fn the_first_list_always_lands_and_an_equal_one_changes_nothing() {
        let mut store = QueueStore::default();
        assert!(store.set_jobs(Vec::new()).changed);
        assert!(store.hydrated);
        assert!(!store.set_jobs(Vec::new()).changed);
        assert!(store.set_jobs(vec![job("wuwa", "update", "queued")]).changed);
        assert!(!store.set_jobs(vec![job("wuwa", "update", "queued")]).changed);
    }

    #[test]
    fn every_listed_field_counts_as_a_change() {
        let base = job("wuwa", "update", "downloading");
        let changes: Vec<fn(&mut QueueJob)> = vec![
            |j| j.percent = 5.0,
            |j| j.speed = 1.0,
            |j| j.network_speed = 1.0,
            |j| j.disk_speed = 1.0,
            |j| j.eta_secs = 9.0,
            |j| j.paused = true,
            |j| j.parked = true,
            |j| j.waiting_network = true,
            |j| j.network_parked = true,
            |j| j.held_for_game = true,
            |j| j.checking = true,
            |j| j.warning = true,
            |j| j.message = Some("Checking".to_string()),
            |j| j.error = Some("Disk full.".to_string()),
            |j| j.error_code = Some("disk".to_string()),
            |j| j.base_kind = None,
            |j| j.total = 10.0,
            |j| j.downloaded = 2.0,
            |j| j.freed_bytes = 4096.0,
            |j| j.freed_files = 3.0,
        ];
        for change in changes {
            let mut other = base.clone();
            change(&mut other);
            assert!(!job_equals(&base, &other), "{other:?}");
        }
        assert!(job_equals(&base, &base.clone()));
    }

    #[test]
    fn a_watch_is_taken_once_when_its_job_shows_up_unfinished() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["install", "update"], Some(Box::new(|_, _| {})));
        assert!(!store.taken(watch));
        assert!(store.set_jobs(vec![job("genshin", "cleanup", "queued")]).queued.is_empty());
        assert_eq!(store.set_jobs(vec![job("genshin", "update", "queued")]).queued.len(), 1);
        assert!(store.taken(watch));
        assert!(store.set_jobs(vec![job("genshin", "update", "downloading")]).queued.is_empty());
        assert!(store.stop(watch));
        assert!(!store.taken(watch));
    }

    #[test]
    fn an_ended_job_or_another_game_does_not_take_a_watch() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["move"], None);
        store.set_jobs(vec![job("genshin", "move", "done"), job("hsr", "move", "moving")]);
        assert!(!store.stop(watch));
    }

    // ------------ Playtime Store Tests ------------
    // A refresh bumps the epoch and an update does not, and the live refresh needs a watcher, a running game and a
    // window that is not saving power.

    #[test]
    fn a_refresh_bumps_the_epoch_and_an_update_does_not() {
        let mut store = PlaytimeStore::default();
        store.apply(PlaytimeData::default(), false);
        assert!(store.hydrated && store.epoch == 0);
        store.apply(PlaytimeData::default(), true);
        assert_eq!(store.epoch, 1);
    }

    #[test]
    fn the_live_refresh_needs_a_watcher_a_running_game_and_full_power() {
        let mut store = PlaytimeStore::default();
        assert!(!store.live_wanted(true, false));
        store.watchers = 1;
        assert!(store.live_wanted(true, false));
        assert!(!store.live_wanted(false, false));
        assert!(!store.live_wanted(true, true));
    }

    // ------------ Library Store Tests ------------
    // Reads that fail or come back empty, saves that fail, and one sidebar entry per game when switching region.

    fn saved(visible: &[GameId], setup_complete: bool) -> LibraryRead {
        LibraryRead::Saved(LibraryConfig { visible: visible.to_vec(), setup_complete })
    }

    fn setup_open(store: &LibraryStore) -> bool {
        store.hydrated && !store.setup_complete
    }

    fn hydrated_wuwa() -> LibraryStore {
        let mut store = LibraryStore::default();
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), false));
        store
    }

    fn settle(store: &mut LibraryStore, edit: Edit, ok: bool) {
        let Edit::Save(n, sent) = edit else {
            panic!("the change did not save: {edit:?}");
        };
        store.settle(n, &sent, ok);
    }

    #[test]
    fn keeps_waiting_after_a_failed_read_trying_once_more_and_never_opens_setup() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert!(!store.hydrated);
        assert!(!setup_open(&store));
    }

    #[test]
    fn keeps_a_finished_setup_when_a_later_read_fails() {
        let mut store = hydrated_wuwa();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
        assert!(!setup_open(&store));
    }

    #[test]
    fn saves_nothing_when_the_library_is_changed_after_a_failed_read() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Failed, false);
        store.take_read(LibraryRead::Failed, true);
        assert_eq!(store.show(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.hide(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.move_to(GameId::Wuwa, 1), Edit::NotReady);
        assert!(store.visible.is_empty() && !store.setup_complete && !store.hydrated);
    }

    #[test]
    fn uses_the_second_try_when_the_first_read_fails() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
    }

    #[test]
    fn opens_setup_on_a_first_run_with_nothing_saved() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Empty, false);
        assert!(setup_open(&store));
    }

    #[test]
    fn put_the_library_back_to_the_last_order_the_backend_took() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.show(GameId::Hsr);
        settle(&mut store, first, true);
        settle(&mut store, second, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn put_the_library_back() {
        let mut store = hydrated_wuwa();
        let edit = store.show(GameId::Zzz);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
        settle(&mut store, edit, false);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa][..], true));
    }

    #[test]
    fn leave_a_newer_library_alone() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.hide(GameId::Zzz);
        let third = store.show(GameId::Zzz);
        settle(&mut store, third, true);
        settle(&mut store, second, false);
        settle(&mut store, first, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn hiding_keeps_one_game_and_moves_are_clamped() {
        let mut store = hydrated_wuwa();
        assert_eq!(store.hide(GameId::Wuwa), Edit::Nothing);
        store.show(GameId::Zzz);
        store.show(GameId::Hsr);
        assert!(matches!(store.move_to(GameId::Wuwa, 9), Edit::Save(..)));
        assert_eq!(store.visible, [GameId::Zzz, GameId::Hsr, GameId::Wuwa]);
        assert_eq!(store.move_to(GameId::Wuwa, 2), Edit::Nothing);
        assert_eq!(store.move_to(GameId::Gf1, 0), Edit::Nothing);
    }

    #[test]
    fn finishing_setup_keeps_the_game_order_and_shows_every_game_when_none_were_picked() {
        let mut store = LibraryStore::default();
        store.finish_setup(&[GameId::Hsr, GameId::Wuwa]);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa, GameId::Hsr][..], true));
        store.finish_setup(&[]);
        assert_eq!(store.visible, GameId::BASE.to_vec());
    }

    #[test]
    fn switching_region_takes_the_games_place_in_the_sidebar() {
        let mut store = LibraryStore::default();
        store.take_read(saved(&[GameId::Wuwa, GameId::Genshin, GameId::Hsr], true), false);
        assert!(matches!(store.switch_region(GameId::GenshinCn), Edit::Save(..)));
        assert_eq!(store.visible, [GameId::Wuwa, GameId::GenshinCn, GameId::Hsr]);
        assert_eq!(store.switch_region(GameId::GenshinCn), Edit::Nothing);
        store.switch_region(GameId::Genshin);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Genshin, GameId::Hsr]);
        store.switch_region(GameId::Hi3Jp);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Genshin, GameId::Hsr, GameId::Hi3Jp]);
        assert_eq!(store.shown_of(GameId::Hi3), Some(GameId::Hi3Jp));
        assert_eq!(LibraryStore::default().switch_region(GameId::GenshinCn), Edit::NotReady);
    }

    #[test]
    fn a_game_shows_once_whether_shown_found_on_disk_or_read_back() {
        let mut store = hydrated_wuwa();
        store.switch_region(GameId::WuwaCn);
        assert_eq!(store.show(GameId::Wuwa), Edit::Nothing);
        let found = [GameId::HsrCn, GameId::Hsr, GameId::WuwaCn];
        for id in GameId::ALL.into_iter().filter(|id| found.contains(id)) {
            store.show(id);
        }
        assert_eq!(store.visible, [GameId::WuwaCn, GameId::Hsr]);
        let mut read = LibraryStore::default();
        read.take_read(saved(&[GameId::Hi3Jp, GameId::Zzz, GameId::Hi3, GameId::Hi3Kr, GameId::ZzzCn], true), false);
        assert_eq!(read.visible, [GameId::Hi3Jp, GameId::Zzz]);
        read.finish_setup(&[GameId::Hsr, GameId::HsrCn]);
        assert_eq!(read.visible, [GameId::Hsr]);
    }

    #[test]
    fn a_preview_clears_only_for_its_own_source_and_a_save_drops_it() {
        let mut store = hydrated_wuwa();
        assert!(store.set_preview("rail", Some(vec![GameId::Wuwa])));
        assert!(!store.set_preview("settings", None));
        assert!(store.preview.is_some());
        store.show(GameId::Zzz);
        assert_eq!(store.preview, None);
    }

    // ------------ Customization Store Tests ------------
    // A failed read keeps what the store had, and saves that fail put back the last value the backend took, leaving a
    // newer one alone.

    fn wuwa_dx11() -> CustomizationStore {
        let mut store = CustomizationStore::default();
        store.graphics_api.insert(GameId::Wuwa, GraphicsApi::Dx11);
        store
    }

    #[test]
    fn keeps_the_customization_in_the_store_when_its_read_fails() {
        let mut store = wuwa_dx11();
        store.voice_pack.insert(GameId::Wuwa, VoicePackLanguage::JaJp);
        store.apply(None);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), Some(&VoicePackLanguage::JaJp));
        assert!(store.hydrated);
    }

    #[test]
    fn put_the_graphics_api_and_voice_pack_back() {
        let mut store = wuwa_dx11();
        let api = store.begin_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12");
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
        let voice = store.begin_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp");
        assert!(store.settle_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12", api, false));
        assert!(store.settle_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp", voice, false));
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), None);
    }

    #[test]
    fn leave_a_newer_graphics_api_alone() {
        let mut store = wuwa_dx11();
        let section = ConfigSection::GraphicsApi;
        let writes: Vec<(u64, &str)> = ["dx12", "dx11", "dx12"]
            .into_iter()
            .map(|api| (store.begin_config(section, GameId::Wuwa, api), api))
            .collect();
        store.settle_config(section, GameId::Wuwa, writes[2].1, writes[2].0, true);
        store.settle_config(section, GameId::Wuwa, writes[1].1, writes[1].0, false);
        store.settle_config(section, GameId::Wuwa, writes[0].1, writes[0].0, false);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
    }

    #[test]
    fn put_the_setting_back_to_the_last_value_the_backend_took() {
        let mut store = CustomizationStore::default();
        store.resource_quality.insert(GameId::Wuwa, ResourceQuality::Sd);
        let section = ConfigSection::ResourceQuality;
        let hd = store.begin_config(section, GameId::Wuwa, "hd");
        let uhd = store.begin_config(section, GameId::Wuwa, "uhd");
        store.settle_config(section, GameId::Wuwa, "hd", hd, true);
        assert!(store.settle_config(section, GameId::Wuwa, "uhd", uhd, false));
        assert_eq!(store.resource_quality.get(&GameId::Wuwa), Some(&ResourceQuality::Hd));
    }

    #[test]
    fn a_failed_media_save_puts_the_previous_slice_back_unless_a_newer_one_was_set() {
        let mut store = CustomizationStore::default();
        let custom = |path: &str| MediaSlice { kind: MediaType::Custom, path: Some(path.to_string()) };
        let first = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("a.png"));
        assert!(store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("a.png"), first, false));
        assert!(!store.wallpaper.contains_key(&GameId::Zzz));
        let older = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("b.png"));
        let newer = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("c.png"));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("b.png"), older, false));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("c.png"), newer, true));
        assert_eq!(store.wallpaper.get(&GameId::Zzz), Some(&custom("c.png")));
    }

    #[test]
    fn only_the_last_color_change_is_saved_and_a_custom_color_paints_the_game() {
        let mut store = CustomizationStore::default();
        let first = store.begin_color(GameId::Hsr, Some("#ff0000"));
        let second = store.begin_color(GameId::Hsr, Some("#00ff00"));
        assert!(!store.color_due(GameId::Hsr, first));
        assert!(store.color_due(GameId::Hsr, second));
        assert_eq!(store.game_color("hsr"), Color { r: 0, g: 255, b: 0, a: 1.0 });
        store.begin_color(GameId::Hsr, None);
        assert_eq!(store.game_color("hsr"), game_color("hsr", None));
    }

    // ------------ Settings Store Tests ------------
    // Writes and reads that overlap: a stale read or an older failed save never undoes a newer value.

    const KEY: &str = "timeFormat";

    fn remote(value: &str) -> HashMap<String, String> {
        HashMap::from([(KEY.to_string(), value.to_string())])
    }

    fn shown(store: &SettingsStore) -> &str {
        store.value(KEY)
    }

    #[test]
    fn keeps_a_written_value_when_a_stale_read_lands_during_the_write() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, true);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn keeps_a_written_value_when_a_read_from_before_the_write_lands_after_it() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, true);
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn shows_the_backends_value_when_a_write_fails_before_a_running_read_returns() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        assert!(store.settle_write(KEY, "12", n, false));
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_back_to_what_a_read_reported_during_the_write_when_the_write_then_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn confirms_the_newest_write_when_two_successes_arrive_out_of_order() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        store.settle_write(KEY, "12", first, true);
        assert_eq!(shown(&store), "24");
        let third = store.begin_write(KEY, "system");
        store.settle_write(KEY, "system", third, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_write_twos_value_when_write_one_fails_after_write_two_succeeded() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        assert!(!store.settle_write(KEY, "12", first, false));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_a_failed_write_back_to_the_value_the_backend_last_confirmed() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_its_values_and_the_confirmed_value_when_a_read_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let before = store.values.clone();
        store.begin_pull();
        assert_eq!(store.pulled(HashMap::new()), Pulled::Done { changed: false });
        assert_eq!(store.values, before);
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn changes_nothing_when_a_read_brings_nothing_new() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: true });
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: false });
    }

    #[test]
    fn runs_once_more_after_a_running_read_when_asked_twice_during_it_never_overlapping() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        assert!(!store.begin_pull());
        assert!(!store.begin_pull());
        assert_eq!(store.pulled(remote("24")), Pulled::Again { changed: true });
        assert!(!store.hydrated);
        assert_eq!(store.pulled(remote("12")), Pulled::Done { changed: true });
        assert!(store.hydrated && !store.hydrating);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn a_failed_write_of_a_setting_with_no_default_and_no_read_takes_it_away() {
        let mut store = SettingsStore::default();
        let n = store.begin_write("someNewSetting", "on");
        store.settle_write("someNewSetting", "on", n, false);
        assert!(!store.values.contains_key("someNewSetting"));
        assert_eq!(store.value("timeFormat"), default_value("timeFormat").unwrap_or_default());
    }

    #[test]
    fn a_change_touches_the_settings_for_plain_and_behavior_keys_and_an_empty_payload() {
        assert!(change_touches_settings(&Value::Null));
        assert!(change_touches_settings(&json!({ "key": "" })));
        assert!(change_touches_settings(&json!({ "key": "language" })));
        assert!(change_touches_settings(&json!({ "key": "behavior.modsEnabled" })));
        assert!(!change_touches_settings(&json!({ "key": "games.wuwa.launchArgs" })));
        assert_eq!(changed_setting_key(&json!({ "key": "language" })), Some("language"));
        assert_eq!(changed_setting_key(&json!({ "key": 3 })), None);
    }

    #[test]
    fn only_a_new_interface_size_rescales() {
        let mut stores = Stores::default();
        assert!(rescales(&stores, UI_SCALE, "125"));
        assert!(!rescales(&stores, UI_SCALE, "100"));
        assert!(!rescales(&stores, KEY, "12"));
        stores.settings.begin_write(UI_SCALE, "125");
        assert!(!rescales(&stores, UI_SCALE, "125"));
        assert!(rescales(&stores, UI_SCALE, "100"));
    }

    #[test]
    fn the_time_format_reads_its_setting() {
        let mut store = SettingsStore::default();
        store.values.insert(KEY.to_string(), "12".to_string());
        assert_eq!(store.time_format(), TimeFormat::Twelve);
    }

    // ------------ UI Store Tests ------------
    // Every start opens on Home, a saved game reads back, and writes mark the UI bit only when they change something.

    #[test]
    fn every_start_opens_on_home_and_a_saved_game_reads_back() {
        for view in View::ALL {
            let mut ui = UiStore { active_view: view, ..UiStore::default() };
            ui.restore();
            assert_eq!(ui.active_view, View::Home);
            assert_eq!(view.as_str().parse::<View>(), Ok(view));
        }
        assert_eq!(game_of(Some(&json!(GameId::Zzz.as_str()))), GameId::Zzz);
        assert_eq!(game_of(Some(&json!("nothing"))), GameId::ALL[0]);
        assert_eq!(game_of(None), GameId::ALL[0]);
    }

    #[test]
    fn writes_mark_the_ui_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_covered(&mut stores, false);
        assert!(!stores.changed.meets(Changed::UI));
        set_covered(&mut stores, true);
        set_power_save(&mut stores, true);
        assert!(stores.changed.meets(Changed::UI) && stores.ui.covered && stores.ui.power_save);
        assert!(seen(&stores.ui, true) && !seen(&stores.ui, false), "a covered window is seen only when focused");
        set_away(&mut stores, true);
        assert!(!seen(&stores.ui, true), "nobody sees a window whose display is off");
    }

    #[test]
    fn an_event_wins_over_a_read_that_answers_after_it() {
        let mut stores = Stores::default();
        network_changed(&mut stores, false);
        assert!(stores.ui.online_heard && !stores.ui.online);
        maximized_changed(&mut stores, true);
        assert!(stores.ui.maximized_heard && stores.ui.maximized);
    }

    #[test]
    fn a_new_active_game_carries_the_settings_page_with_it() {
        let mut stores = Stores::default();
        assert!(!follow_active_game(&mut stores, GameId::ALL[0]));
        assert!(follow_active_game(&mut stores, GameId::Zzz));
        assert_eq!((stores.ui.active_game, stores.session.settings_game), (GameId::Zzz, GameId::Zzz));
        assert!(stores.changed.meets(Changed::UI | Changed::SESSION));
        set_app_info(&mut stores, AppInfo { version: "5.2.0".to_string(), build_type: BuildType::Beta });
        assert_eq!((stores.ui.app_version.as_str(), stores.ui.build_type), ("5.2.0", BuildType::Beta));
    }

    // ------------ Session UI Store Tests ------------
    // The defaults the web opens with, and a write marks the session bit only when it changes something.

    #[test]
    fn opens_on_general_overview_installed_and_a_month_of_every_game() {
        let session = SessionUiStore::default();
        assert_eq!(session.settings_cat, SettingsCategory::General);
        assert_eq!((session.shaders_view, session.mods_tab), (ShadersView::Overview, ModsTab::Installed));
        assert_eq!((session.playtime_range, session.playtime_game), (PlaytimeRange::Month, GameFilter::All));
    }

    #[test]
    fn a_write_marks_the_session_bit_only_when_it_changes_something() {
        let mut stores = Stores::default();
        set_mods_tab(&mut stores, ModsTab::Installed);
        assert!(!stores.changed.meets(Changed::SESSION));
        set_mods_tab(&mut stores, ModsTab::Browse);
        set_playtime_game(&mut stores, GameFilter::Game(GameId::Zzz));
        set_settings_cat(&mut stores, SettingsCategory::Launcher);
        set_settings_game(&mut stores, GameId::Hsr);
        set_shaders_view(&mut stores, ShadersView::Options);
        set_playtime_range(&mut stores, PlaytimeRange::All);
        assert!(stores.changed.meets(Changed::SESSION));
        assert_eq!(stores.session.mods_tab, ModsTab::Browse);
        show_shaders_game(&mut stores, "zzz");
        assert_eq!(
            (stores.session.shaders_view, stores.session.shaders_game.as_deref()),
            (ShadersView::Overview, Some("zzz"))
        );
    }

    // ------------ Modal Store Tests ------------
    // One dialog at a time, and closing one that is open marks the modal bit.

    #[test]
    fn a_new_dialog_replaces_the_open_one_and_closing_marks_the_bit() {
        let mut stores = Stores::default();
        open(&mut stores, Modal::Install(GameId::Wuwa));
        let confirm = Confirm {
            title: "Sure?".to_string(),
            message: String::new(),
            confirm_label: None,
            cancel_label: Some(None),
            danger: false,
            on_confirm: Rc::new(|_, _| {}),
        };
        open_confirm(&mut stores, confirm);
        assert!(matches!(&stores.modal.modal, Some(Modal::Confirm(c)) if c.cancel_label == Some(None)));
        stores.changed.clear();
        close(&mut stores);
        assert!(stores.modal.modal.is_none() && stores.changed.meets(Changed::MODAL));
        stores.changed.clear();
        close(&mut stores);
        assert!(!stores.changed.meets(Changed::MODAL));
    }

    // ------------ Notifications Tests ------------
    // Repeated errors folded within five seconds, the list and toast caps, and opening the panel marking things read,
    // against a fixed clock.

    const START: f64 = 1_773_565_200_000.0;

    fn note(kind: NotifType, title: &str, text: &str) -> Notice {
        Notice::new(kind, title.to_string(), text.to_string())
    }

    fn error(title: &str, text: &str) -> Notice {
        note(NotifType::Error, title, text)
    }

    fn info(title: &str, text: &str) -> Notice {
        note(NotifType::Info, title, text)
    }

    fn texts(list: &[Notification]) -> Vec<&str> {
        list.iter().map(|item| item.text.as_str()).collect()
    }

    #[test]
    fn keeps_one_error_when_the_same_text_comes_again_within_5_seconds() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 4999.0);
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.toasts.len(), 1);
    }

    #[test]
    fn shows_the_same_error_again_once_5_seconds_have_passed() {
        let mut store = Notifications::default();
        store.push(error("Download failed", "Disk full."), START);
        store.push(error("Download failed", "Disk full."), START + 5000.0);
        assert_eq!(store.items.len(), 2);
    }

    #[test]
    fn folds_errors_that_share_a_key_even_when_their_text_differs() {
        let mut store = Notifications::default();
        let keyed = |text: &str, key: &str| error("Update failed", text).key(Some(key.to_string()));
        store.push(keyed("Disk full.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:wuwa"), START);
        store.push(keyed("Offline.", "job-failure:zzz"), START);
        let keys: Vec<Option<&str>> = store.items.iter().map(|item| item.key.as_deref()).collect();
        assert_eq!(keys, [Some("job-failure:zzz"), Some("job-failure:wuwa")]);
    }

    #[test]
    fn keeps_different_errors_and_repeated_notices_of_other_types() {
        let mut store = Notifications::default();
        store.push(error("Failed", "Disk full."), START);
        store.push(error("Failed", "Offline."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(note(NotifType::Warning, "Heads up", "Disk full."), START);
        store.push(info("Info", "Same."), START);
        store.push(info("Info", "Same."), START);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn keeps_the_newest_50_notifications_newest_first() {
        let mut store = Notifications::default();
        for i in 0..60 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(store.items.len(), 50);
        assert_eq!(store.items[0].text, "n59");
        assert_eq!(store.items[49].text, "n10");
    }

    #[test]
    fn shows_at_most_4_toasts_the_newest_ones() {
        let mut store = Notifications::default();
        for i in 0..6 {
            store.push(info("Note", &format!("n{i}")), START);
        }
        assert_eq!(texts(&store.toasts), ["n2", "n3", "n4", "n5"]);
        store.toast(info("Toast", "t0"), START);
        assert_eq!(texts(&store.toasts), ["n3", "n4", "n5", "t0"]);
        assert_eq!(store.items.len(), 6);
    }

    #[test]
    fn marks_every_notification_read_and_clears_the_toasts_when_opened() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(error("Two", "b"), START);
        assert!(store.items.iter().all(|item| !item.read));
        store.toggle_panel();
        assert!(store.open);
        assert!(store.items.iter().all(|item| item.read));
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn marks_them_read_through_set_open_too_and_leaves_them_when_closed() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.set_open(false);
        assert!(!store.items[0].read);
        assert_eq!(store.toasts.len(), 1);
        store.set_open(true);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn files_new_notifications_as_read_with_no_toast_while_it_is_open() {
        let mut store = Notifications::default();
        store.set_open(true);
        store.push(info("One", "a"), START);
        store.toast(info("Toast", "t"), START);
        assert_eq!(store.items.len(), 1);
        assert!(store.items[0].read);
        assert!(store.toasts.is_empty());
    }

    #[test]
    fn keeps_the_read_marks_when_closed_again() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.toggle_panel();
        store.toggle_panel();
        assert!(!store.open);
        assert!(store.items[0].read);
    }

    #[test]
    fn dismissing_removes_from_the_list_and_the_toasts_and_ids_stay_apart() {
        let mut store = Notifications::default();
        store.push(info("One", "a"), START);
        store.push(info("Two", "b"), START);
        assert_ne!(store.items[0].id, store.items[1].id);
        let first = store.items[1].id;
        store.dismiss_toast(first);
        assert_eq!(texts(&store.toasts), ["b"]);
        assert_eq!(store.items.len(), 2);
        store.dismiss(first);
        assert_eq!(texts(&store.items), ["b"]);
        store.clear_all();
        assert!(store.items.is_empty() && store.toasts.is_empty());
        assert_eq!(job_key("wuwa"), "job:wuwa");
    }

    #[test]
    fn a_keyed_notice_replaces_the_older_one_of_any_type() {
        let mut store = Notifications::default();
        let keyed = |kind, text: &str, key: &str| note(kind, "Job", text).key(Some(key.to_string()));
        store.push(keyed(NotifType::Progress, "Installing", "job:zzz"), START);
        store.push(keyed(NotifType::Progress, "Repairing", "job:hsr"), START);
        store.push(info("Other", "x"), START);
        store.push(keyed(NotifType::Success, "Installed", "job:zzz"), START + 10.0);
        assert_eq!(texts(&store.items), ["Installed", "x", "Repairing"]);
        assert_eq!(texts(&store.toasts), ["Repairing", "x", "Installed"]);
        store.push(keyed(NotifType::Error, "Failed", "job:hsr"), START + 20.0);
        assert_eq!(texts(&store.items), ["Failed", "Installed", "x"]);
    }

    #[test]
    fn the_list_is_kept_once_per_change_without_work_under_way_and_read_back_for_a_week() {
        let mut store = Notifications::default();
        assert!(store.unsaved().is_none());
        let done = note(NotifType::Success, "Installed", "ok").target(View::Downloads, Some(GameId::Zzz));
        store.push(done, START);
        store.push(note(NotifType::Progress, "Repairing", "busy"), START);
        store.push(error("Failed", "Disk full.").key(Some(job_key("hsr"))), START - 8.0 * 24.0 * 3600.0 * 1000.0);
        let kept = store.unsaved().unwrap();
        assert!(store.unsaved().is_none());
        assert_eq!(kept.as_array().map(Vec::len), Some(2));
        assert_eq!(kept[1]["view"], "downloads");
        assert_eq!(kept[1]["game"], "zzz");

        let mut next = Notifications::default();
        next.restore(&kept, START + 1.0);
        assert_eq!(texts(&next.items), ["ok"]);
        let restored = &next.items[0];
        assert_eq!((restored.kind, restored.read), (NotifType::Success, false));
        assert_eq!(restored.target, Some(Target { view: View::Downloads, game: Some(GameId::Zzz) }));
        assert!(restored.action.is_none());
        let id = restored.id;
        assert!(next.unsaved().is_none());
        next.restore(&json!("not a list"), START);
        next.dismiss(id);
        assert_eq!(next.unsaved(), Some(json!([])));
    }

    #[test]
    fn each_type_has_its_own_icon_and_the_web_colors() {
        let kinds = [NotifType::Info, NotifType::Progress, NotifType::Success, NotifType::Warning, NotifType::Error];
        for (at, kind) in kinds.iter().enumerate() {
            for other in &kinds[at + 1..] {
                assert_ne!(notif_icon(*kind), notif_icon(*other));
            }
        }
        let info = notif_icon_colors(NotifType::Info);
        assert_eq!(info.bg, Color { r: 96, g: 165, b: 250, a: 0.18 });
        assert_eq!(info.fg, Color { r: 0x93, g: 0xc5, b: 0xfd, a: 1.0 });
        assert_eq!(info.edge.a, 0.2);
        let error = notif_icon_colors(NotifType::Error);
        assert_eq!((error.tint, error.edge.a), (Color { r: 239, g: 68, b: 68, a: 0.07 }, 0.22));
    }

    // ------------ Overlay Store Tests ------------
    // The record phase each event moves to, with the reason a stop gave, and writes mark their bit only when they
    // change something.

    #[test]
    fn each_record_event_moves_the_phase() {
        let phase = |name: &str, payload: Value| record_phase(name, &payload);
        assert_eq!(phase("overlay-record-starting", json!({ "gameId": "wuwa" })), Some(RecordPhase::Starting));
        let warned = phase("overlay-record-started", json!({ "path": "a.mp4", "audioWarnings": ["Mic missing."] }));
        assert_eq!(warned, Some(RecordPhase::Recording { audio_warnings: vec!["Mic missing.".to_string()] }));
        assert_eq!(
            phase("overlay-record-started", Value::Null),
            Some(RecordPhase::Recording { audio_warnings: Vec::new() })
        );
        assert_eq!(phase("overlay-record-stopped", json!({ "reason": null })), Some(RecordPhase::default()));
        assert_eq!(phase("overlay-record-stopped", json!({ "reason": "" })), Some(RecordPhase::default()));
        assert_eq!(
            phase("overlay-record-stopped", json!({ "path": "a.mp4", "reason": "The disk is full." })),
            Some(RecordPhase::Idle { reason: Some("The disk is full.".to_string()) })
        );
        assert_eq!(phase("overlay-record-cancelled", json!({ "reason": "ignored" })), Some(RecordPhase::default()));
        assert_eq!(
            phase("overlay-record-failed", json!({ "error": "Encoder lost." })),
            Some(RecordPhase::Failed("Encoder lost.".to_string()))
        );
        assert_eq!(
            phase("overlay-record-failed", Value::Null),
            Some(RecordPhase::Failed(t("overlay.captures.recordingFailed")))
        );
        assert_eq!(phase("overlay-capture", Value::Null), None);
    }

    #[test]
    fn writes_mark_their_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_shown(&mut stores, false);
        record_event(&mut stores, "overlay-record-stopped", &Value::Null);
        set_config(&mut stores, None);
        assert!(!stores.changed.meets(Changed::OVERLAY));
        set_shown(&mut stores, true);
        assert!(stores.changed.meets(Changed::OVERLAY));
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(stores.changed.meets(Changed::LOADER));
        stores.changed.clear();
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(!stores.changed.meets(Changed::LOADER));
    }

    // ------------ Remote Content Store Tests ------------
    // The server's media replaces the old list wholesale and marks it read.

    #[test]
    fn new_media_replaces_the_old_list_wholesale() {
        let mut stores = Stores::default();
        let still = |path: &str| RemoteMedia { wallpaper: None, still: Some(path.to_string()) };
        apply_media(&mut stores, HashMap::from([(GameId::Wuwa, still("a.webp"))]));
        apply_media(&mut stores, HashMap::from([(GameId::Zzz, still("b.webp"))]));
        assert_eq!(stores.remote.media.keys().copied().collect::<Vec<_>>(), [GameId::Zzz]);
        assert!(stores.remote.media_hydrated && stores.changed.meets(Changed::REMOTE));
    }

    // ------------ Captures Store Tests ------------
    // Removing captures a few at a time, a failed load showing its error instead of loading forever, and the selection.

    #[test]
    fn deletes_a_few_at_a_time_and_counts_every_result() {
        let paths: Vec<String> =
            (0..23).map(|i| if i == 5 { "locked.png".to_string() } else { format!("{i}.png") }).collect();
        let mut removal = Removal::new(paths.clone());
        let mut flying: Vec<String> = (0..DELETE_CONCURRENCY).filter_map(|_| removal.take()).collect();
        let mut peak = flying.len();
        let mut finished = false;
        while let Some(path) = flying.pop() {
            let locked = path.contains("locked");
            finished = removal.done(!locked, locked.then(|| "locked".to_string()));
            flying.extend(removal.take());
            peak = peak.max(flying.len());
        }
        assert!(finished);
        assert_eq!(removal.deleted, 22);
        assert!(peak > 1 && peak <= DELETE_CONCURRENCY);
        let notice = removal.notice().unwrap();
        assert_eq!(notice.kind, NotifType::Warning);
        assert_eq!(notice.title, t("stores.media.partialTitle"));
    }

    #[test]
    fn tells_the_first_error_when_nothing_was_deleted_and_nothing_when_all_were() {
        let mut removal = Removal::new(vec!["a.png".to_string()]);
        removal.take();
        removal.done(false, Some("In use.".to_string()));
        let notice = removal.notice().unwrap();
        assert_eq!((notice.kind, notice.text.as_str()), (NotifType::Error, "In use."));
        let mut clean = Removal::new(vec!["b.png".to_string()]);
        clean.take();
        assert!(clean.done(true, None));
        assert!(clean.notice().is_none());
    }

    #[test]
    fn shows_the_error_instead_of_loading_forever_when_the_backend_call_fails() {
        let mut store = MediaStore::default();
        let token = store.begin_load();
        let failed = CaptureList { ok: false, error: Some("Backend gone.".to_string()), ..CaptureList::default() };
        assert!(store.loaded(token, failed));
        assert!(store.hydrated && !store.loading);
        assert_eq!(store.error.as_deref(), Some("Backend gone."));
    }

    #[test]
    fn only_the_newest_load_lands_and_keeps_the_selections_that_still_exist() {
        let mut store = MediaStore::default();
        store.select_many(&["a.png".to_string(), "gone.png".to_string()]);
        let old = store.begin_load();
        let new = store.begin_load();
        let item = |path: &str| MediaItem {
            path: path.to_string(),
            kind: Default::default(),
            game_id: None,
            name: String::new(),
            size_bytes: 0.0,
            taken_at: 0.0,
            thumb_path: None,
            favourite: false,
            duration_ms: None,
            read_only: false,
        };
        let folder = "C:/Shots".to_string();
        let list = CaptureList { ok: true, items: vec![item("a.png")], folder, error: None, truncated: false };
        assert!(!store.loaded(old, list.clone()));
        assert!(store.loaded(new, list));
        assert_eq!(store.selected.iter().collect::<Vec<_>>(), ["a.png"]);
        store.set_kind(KindFilter::Clip);
        assert!(store.selected.is_empty());
        store.toggle_selected("a.png");
        store.toggle_selected("a.png");
        assert!(store.selected.is_empty());
        store.select_many(&["a.png".to_string()]);
        store.set_favourites(true);
        assert!(store.selected.is_empty() && store.favourites);
        store.select_many(&["a.png".to_string()]);
        store.set_game(Some("wuwa".to_string()));
        assert!(store.selected.is_empty());
        store.mark(&["a.png".to_string(), "gone.png".to_string()], true);
        assert!(store.items[0].favourite);
    }

    // ------------ Mods Stores Tests ------------
    // Refreshes when the game changes or a read fails, the follow-ups after a load, and when old install progress is
    // cleared.

    fn status() -> ModsStatus {
        ModsStatus { supports_mods: true, master_enabled: true, ..ModsStatus::default() }
    }

    fn entry(mod_id: &str) -> ModEntry {
        ModEntry {
            mod_id: mod_id.to_string(),
            name: mod_id.to_string(),
            folder_name: mod_id.to_string(),
            enabled: true,
            ..ModEntry::default()
        }
    }

    fn progress(game: &str) -> ModProgress {
        ModProgress {
            game_id: game.to_string(),
            message: "Downloading".to_string(),
            percentage: 40.0,
            done: false,
            failed: false,
        }
    }

    fn keys(list: &[&str]) -> HashSet<String> {
        list.iter().map(|key| key.to_string()).collect()
    }

    #[test]
    fn keeps_the_newer_game_when_an_older_refresh_finishes_last() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(store.begin_refresh("zzz"));
        let (zzz, _) = store.finish_refresh("zzz", status(), Some(vec![entry("b")]));
        let (wuwa, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("a")]));
        assert_eq!((zzz.applied, wuwa.applied, wuwa.again), (true, false, false));
        assert_eq!(store.loaded_game.as_deref(), Some("zzz"));
        assert_eq!(store.mods.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_refresh_during_one_runs_once_more_and_drops_the_first_answer() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        let (first, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("old")]));
        assert_eq!(first, Finished { applied: false, again: true });
        assert!(store.begin_refresh("wuwa"));
        let (second, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("new")]));
        assert_eq!(second, Finished { applied: true, again: false });
        assert_eq!(store.mods[0].mod_id, "new");
    }

    #[test]
    fn refreshing_if_current_ignores_a_game_the_store_has_moved_away_from() {
        let mut store = ModsStore::default();
        store.begin_refresh("zzz");
        store.finish_refresh("zzz", status(), Some(Vec::new()));
        assert!(!store.is_requested("wuwa"));
        assert!(store.is_requested("zzz"));
        assert_eq!(store.requested_game.as_deref(), Some("zzz"));
    }

    #[test]
    fn flags_a_failed_mods_read_instead_of_showing_an_empty_folder() {
        let mut store = ModsStore::default();
        store.begin_refresh("wuwa");
        store.finish_refresh("wuwa", status(), None);
        assert!(store.mods_error && store.mods.is_empty());
    }

    #[test]
    fn backfills_and_checks_updates_once_per_game_with_gamebanana_mods() {
        let mut store = ModsStore::default();
        let gamebanana = || {
            let mut m = entry("g");
            m.source.kind = ModSourceKind::Gamebanana;
            m
        };
        let follow = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(follow, FollowUps { backfill: true, check_updates: true });
        let again = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(again, FollowUps::default());
        let plain = store.apply_fetched("zzz", status(), Some(vec![entry("a")]));
        assert_eq!(plain, FollowUps::default());
    }

    #[test]
    fn only_the_newest_update_check_lands() {
        let mut store = ModsStore::default();
        let old = store.begin_updates();
        let new = store.begin_updates();
        assert!(!store.updates_checked(old, "wuwa", Some(Vec::new())));
        assert!(store.checking_updates);
        assert!(store.updates_checked(new, "wuwa", None));
        assert!(!store.checking_updates && store.updates_game.is_none());
    }

    #[test]
    fn clears_progress_the_backend_no_longer_runs_and_this_page_is_not_installing() {
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(false)));
    }

    #[test]
    fn keeps_progress_while_the_backend_still_runs_it_or_this_page_is_installing() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(true)));
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["wuwa:12:34"]), Some(false)));
    }

    #[test]
    fn keeps_progress_when_the_backend_could_not_be_asked() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), None));
    }

    #[test]
    fn leaves_other_games_progress_and_an_empty_slot_alone() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "zzz", &HashSet::new(), Some(false)));
        assert!(!progress_outlived(None, "wuwa", &HashSet::new(), Some(false)));
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["zzz:1:2"]), Some(false)));
        assert_eq!(mod_install_key("wuwa", 12, 34), "wuwa:12:34");
    }

    #[test]
    fn a_profile_refresh_keeps_the_newer_game_and_a_member_change_patches_only_a_shown_profile() {
        let mut store = ProfilesStore::default();
        store.begin_refresh("wuwa");
        store.begin_refresh("zzz");
        let profile = |id: &str, count: f64| ModProfile {
            id: id.to_string(),
            mod_count: count,
            resolved_count: 2.0,
            ..ModProfile::default()
        };
        let list = ModProfileList {
            game_id: "zzz".to_string(),
            profiles: vec![profile("p1", 2.0)],
            active_id: "p1".to_string(),
        };
        assert!(store.finish_refresh("zzz", Some(list)).applied);
        assert!(!store.finish_refresh("wuwa", None).applied);
        let updated =
            ModProfile { mod_ids: vec!["a".to_string(), "b".to_string(), "c".to_string()], ..profile("p1", 0.0) };
        store.patch_members("wuwa", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!(store.profiles[0].mod_count, 2.0);
        store.patch_members("zzz", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 2.0));
        let emptied = ProfileCounts { mod_count: Some(3.0), resolved_count: Some(0.0) };
        store.patch_members("zzz", "p1", updated, emptied);
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 0.0));
        let before = store.rename_local("p1", "Main");
        assert_eq!((before[0].name.as_str(), store.profiles[0].name.as_str()), ("", "Main"));
    }

    #[test]
    fn local_patches_change_only_the_named_mods() {
        let mut store = ModsStore::default();
        store.mods = vec![entry("a"), entry("b")];
        store.set_mods_enabled_local(&["a".to_string()], false);
        store.patch_mod_local("b", None, Some("B2"));
        assert_eq!((store.mods[0].enabled, store.mods[1].folder_name.as_str()), (false, "B2"));
        store.add_pending("wuwa", 0);
        assert!(store.pending.is_empty());
        store.add_pending("wuwa", 2);
        store.add_pending("wuwa", 1);
        assert_eq!(store.pending["wuwa"], 3);
        store.clear_pending("wuwa");
        assert_eq!(store.pending["wuwa"], 0);
    }
}

#[cfg(test)]
mod launcher_update_store_tests {
    use crate::views::ipc::QueueJob;

    use super::*;

    // ------------ Launcher Update Store Tests ------------
    // When the launcher counts as busy, when an update may install on its own, holding a version for a manual install,
    // stale reads, the offer an event makes and the cards it puts up.

    fn info(version: &str) -> UpdateInfo {
        UpdateInfo { version: version.to_string(), ..UpdateInfo::default() }
    }

    fn behaving(behavior: &str) -> Stores {
        let mut stores = Stores::default();
        stores.settings.values.insert("updateBehavior".to_string(), behavior.to_string());
        stores
    }

    fn snapshot(state: UpdatePhase, version: &str) -> UpdateSnapshot {
        UpdateSnapshot { state, version: Some(version.to_string()), ..UpdateSnapshot::default() }
    }

    #[test]
    fn the_launcher_is_busy_while_anything_runs() {
        let mut stores = Stores::default();
        assert!(!launcher_busy(&stores));
        stores.games.launching.push(crate::views::data::GameId::Wuwa);
        assert!(launcher_busy(&stores));
        stores.games.launching.clear();
        let job = QueueJob { phase: "downloading".to_string(), ..QueueJob::default() };
        stores.queue.set_jobs(vec![job]);
        assert!(launcher_busy(&stores));
        stores.queue.set_jobs(vec![QueueJob { phase: "done".to_string(), ..QueueJob::default() }]);
        assert!(!launcher_busy(&stores));
        stores.mods.installing.insert("wuwa:1:2".to_string());
        assert!(launcher_busy(&stores));
    }

    #[test]
    fn an_update_installs_on_its_own_only_when_set_to_auto_and_not_held_exhausted_or_a_rollback() {
        let mut stores = behaving("notify");
        assert!(!can_auto_install(&stores, "5.3.3"));
        stores.settings.values.insert("updateBehavior".to_string(), "auto".to_string());
        assert!(can_auto_install(&stores, "5.3.3"));
        stores.launcher_update.held.insert("5.3.3".to_string());
        assert!(!can_auto_install(&stores, "5.3.3"));
        assert!(can_auto_install(&stores, "5.3.4"));
        stores.launcher_update.offer = Some(Offer { info: info("5.3.1"), is_downgrade: true });
        assert!(!can_auto_install(&stores, "5.3.4"));
    }

    #[test]
    fn a_held_version_shows_the_manual_install_card_and_ends_its_countdown() {
        let mut stores = behaving("auto");
        stores.launcher_update.auto_restart_version = Some("5.3.3".to_string());
        hold_for_manual_install(&mut stores, "5.3.3", Some(String::new()));
        let update = &stores.launcher_update;
        assert_eq!(update.status, UpdatePhase::Error);
        let manual = tv("stores.launcherUpdate.manualInstall", &[("version", Arg::Text("5.3.3".to_string()))]);
        assert_eq!(update.error, manual);
        assert_eq!((update.auto_restart_version.clone(), update.ready_card_version.as_deref()), (None, Some("5.3.3")));
        assert!(!can_auto_install(&stores, "5.3.3"));
    }

    #[test]
    fn used_up_attempts_hold_the_version_only_once_and_only_on_auto() {
        let mut stores = behaving("notify");
        note_exhausted(&mut stores, "5.3.3");
        assert!(stores.launcher_update.ready_card_version.is_none());
        let mut stores = behaving("auto");
        note_exhausted(&mut stores, "5.3.3");
        assert_eq!(stores.launcher_update.ready_card_version.as_deref(), Some("5.3.3"));
        stores.launcher_update.ready_card_version = None;
        note_exhausted(&mut stores, "5.3.3");
        assert!(stores.launcher_update.ready_card_version.is_none());
    }

    #[test]
    fn a_state_read_made_before_a_change_is_dropped() {
        let mut stores = Stores::default();
        let seq = stores.launcher_update.change_seq;
        offered(&mut stores, info("5.3.3"));
        hydrated(&mut stores, seq, Some(snapshot(UpdatePhase::Idle, "5.3.3")));
        assert_eq!(stores.launcher_update.status, UpdatePhase::Ready);
        let seq = stores.launcher_update.change_seq;
        let failed = UpdateSnapshot { error: Some("Bad sig.".to_string()), ..snapshot(UpdatePhase::Error, "5.3.3") };
        hydrated(&mut stores, seq, Some(failed));
        let update = &stores.launcher_update;
        assert_eq!((update.status, update.error.as_str()), (UpdatePhase::Error, "Bad sig."));
    }

    #[test]
    fn a_ready_state_marks_the_version_and_a_ready_rollback_shows_its_card() {
        let mut stores = Stores::default();
        stores.ui.app_version = "5.3.2".to_string();
        let ready =
            UpdateSnapshot { url: Some("https://github.com/x".to_string()), ..snapshot(UpdatePhase::Ready, "5.3.3") };
        hydrated(&mut stores, 0, Some(ready));
        let offer = stores.launcher_update.offer.clone().unwrap();
        assert_eq!((offer.info.current_version.as_str(), offer.info.url.as_str()), ("5.3.2", "https://github.com/x"));
        assert_eq!(stores.launcher_update.ready_version.as_deref(), Some("5.3.3"));
        let seq = stores.launcher_update.change_seq;
        hydrated(
            &mut stores,
            seq,
            Some(UpdateSnapshot { is_downgrade: true, ..snapshot(UpdatePhase::Ready, "5.3.1") }),
        );
        assert_eq!(stores.launcher_update.ready_version, None);
        assert_eq!(stores.launcher_update.rollback_card_version.as_deref(), Some("5.3.1"));
        dismiss_rollback_card(&mut stores);
        show_rollback(&mut stores, Some("5.3.1".to_string()));
        assert!(stores.launcher_update.rollback_card_version.is_none());
    }

    #[test]
    fn an_announced_update_or_rollback_puts_up_its_card_and_a_withdrawn_one_clears_them() {
        let mut stores = Stores::default();
        offered(&mut stores, UpdateInfo { is_downgrade: Some(true), rollback_allowed: Some(true), ..info("5.3.1") });
        assert_eq!(stores.launcher_update.status, UpdatePhase::Ready);
        assert_eq!(stores.launcher_update.rollback_card_version.as_deref(), Some("5.3.1"));
        discarded(&mut stores);
        let update = &stores.launcher_update;
        assert!(update.offer.is_none() && update.rollback_card_version.is_none() && update.status == UpdatePhase::Idle);
    }

    #[test]
    fn a_held_version_keeps_its_error_through_a_new_announcement() {
        let mut stores = behaving("auto");
        hold_for_manual_install(&mut stores, "5.3.3", Some("Locked.".to_string()));
        offered(&mut stores, info("5.3.3"));
        assert_eq!(
            (stores.launcher_update.status, stores.launcher_update.error.as_str()),
            (UpdatePhase::Error, "Locked.")
        );
    }
}

#[cfg(test)]
mod downloads_store_tests {
    use super::*;

    // ------------ Download Stores Tests ------------
    // The speed window, which jobs are sampled, and history entries saved without old fields.

    fn job(id: &str, phase: &str, change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let mut job = QueueJob {
            id: id.to_string(),
            game_id: "hsr".to_string(),
            kind: "update".to_string(),
            phase: phase.to_string(),
            network_speed: 5.0,
            disk_speed: 3.0,
            ..QueueJob::default()
        };
        change(&mut job);
        job
    }

    #[test]
    fn loads_an_old_entry_that_still_carries_total() {
        let saved = json!([{
            "key": "job-1-1700000000000", "gameId": "genshin", "kind": "install", "phase": "done", "error": null,
            "message": null, "finishedAt": 1_700_000_000_000_u64, "total": 123_456_789,
        }]);
        let expected = HistoryEntry {
            key: "job-1-1700000000000".to_string(),
            game_id: "genshin".to_string(),
            kind: "install".to_string(),
            phase: HistoryPhase::Done,
            error: None,
            message: None,
            finished_at: 1_700_000_000_000.0,
            freed_bytes: 0.0,
        };
        assert_eq!(history_from(Some(&saved)), vec![expected]);
        assert_eq!(history_from(Some(&json!([{ "phase": "exploded" }])))[0].phase, HistoryPhase::Error);
        assert!(history_from(Some(&json!("junk"))).is_empty());
    }

    #[test]
    fn does_not_save_total_again_when_a_new_entry_is_added() {
        let mut downloads = Downloads::default();
        downloads.history =
            history_from(Some(&json!([{ "key": "a", "gameId": "genshin", "phase": "done", "total": 9 }])));
        downloads.add(&job("job-2", "error", |j| j.error = Some("disk full".to_string())), 1_700_000_000_500.0);
        let saved = history_value(&downloads.history);
        let saved = saved.as_array().unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!((saved[0]["gameId"].as_str(), saved[0]["phase"].as_str()), (Some("hsr"), Some("error")));
        assert_eq!(saved[0]["error"], json!("disk full"));
        assert!(saved.iter().all(|entry| entry.get("total").is_none()));
    }

    #[test]
    fn keeps_the_space_a_finished_job_freed() {
        let mut downloads = Downloads::default();
        downloads.add(&job("a", "done", |j| j.freed_bytes = 4096.0), 1.0);
        downloads.add(&job("b", "error", |j| j.freed_bytes = 4096.0), 2.0);
        let saved = history_value(&downloads.history);
        assert_eq!((saved[1]["freedBytes"].as_f64(), saved[0].get("freedBytes")), (Some(4096.0), None));
        assert_eq!(history_from(Some(&saved)), downloads.history);
    }

    #[test]
    fn keeps_the_newest_twenty_entries() {
        let mut downloads = Downloads::default();
        for at in 0..25 {
            downloads.add(&job(&format!("j{at}"), "done", |_| {}), f64::from(at));
        }
        assert_eq!(downloads.history.len(), 20);
        assert_eq!(downloads.history[0].key, "j24-24");
    }

    #[test]
    fn samples_active_jobs_with_idle_ones_at_zero_and_skips_queued_and_ended_ones() {
        let jobs = [
            job("a", "downloading", |_| {}),
            job("b", "downloading", |j| j.held_for_game = true),
            job("c", "queued", |_| {}),
            job("d", "done", |_| {}),
            job("e", "downloading", |j| j.network_speed = -4.0),
        ];
        let speeds = job_speeds(&jobs);
        let ids: Vec<&str> = speeds.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "e"]);
        assert_eq!(speeds[0].1, SpeedSample { network: 5.0, disk: 3.0 });
        assert_eq!(speeds[1].1, SpeedSample { network: 0.0, disk: 0.0 });
        assert_eq!(speeds[2].1.network, 0.0);
    }

    #[test]
    fn keeps_a_minute_of_samples_per_job_and_drops_jobs_no_longer_sampled() {
        let mut downloads = Downloads::default();
        for at in 0..70 {
            downloads.sample(&[("a".to_string(), SpeedSample { network: f64::from(at), disk: 1.0 })]);
        }
        let a = &downloads.by_job["a"];
        assert_eq!((a.network.len(), a.network[0], a.network[59]), (SPEED_WINDOW, 10.0, 69.0));
        downloads.sample(&[("b".to_string(), SpeedSample { network: 1.0, disk: 1.0 })]);
        assert_eq!(downloads.by_job.keys().collect::<Vec<_>>(), ["b"]);
        assert!(downloads.sample(&[]));
        assert!(!downloads.sample(&[]));
    }
}

#[cfg(test)]
mod shader_store_tests {
    use crate::views::ipc::{
        CloudState, ShaderCache, ShaderCoverage, ShaderEngine, ShaderGpu, ShaderJobKind, ShaderMemory, ShaderQueueItem,
        ShaderQueueSource, ShaderStatusCode, ShaderThreads, ShaderVendor, ShaderWaitingFor,
    };
    use crate::views::shader_data::is_scanning;

    use super::*;

    // ------------ Shader Store Tests ------------
    // Unchanged rows, the sharing status against older overviews, the queue from overviews, events and local reorders,
    // and the progress events with their speed history.

    fn game(game_id: &str, pending: f64) -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: game_id.into(),
            engine: Some(ShaderEngine::Unity),
            supported: true,
            ready: pending > 0.0,
            status: ShaderStatusCode::Compiled,
            api: "dx11".into(),
            enabled: true,
            shaders: 10.0,
            items: 8.0,
            pending,
            compiled: 8.0 - pending,
            coverage: ShaderCoverage::Files,
            recordable: true,
            ..ShaderGameStatus::default()
        }
    }

    fn cloud(state: CloudState, have: f64) -> CloudStatus {
        CloudStatus { state, have, ..CloudStatus::default() }
    }

    fn queue_of(ids: &[&str], running: bool) -> ShaderQueueState {
        let items = ids
            .iter()
            .enumerate()
            .map(|(i, id)| ShaderQueueItem {
                game_id: id.to_string(),
                source: ShaderQueueSource::Manual,
                running: running && i == 0,
                waiting_for: match (running, i) {
                    (true, 0) => None,
                    (true, _) => Some(ShaderWaitingFor::Turn),
                    _ => Some(ShaderWaitingFor::Start),
                },
                ..ShaderQueueItem::default()
            })
            .collect();
        ShaderQueueState {
            started: running,
            head: running.then(|| ids[0].to_string()),
            items,
            ..ShaderQueueState::default()
        }
    }

    fn overview(
        games: Vec<ShaderGameStatus>,
        used: f64,
        queue: ShaderQueueState,
        status: CloudStatus,
    ) -> ShaderOverview {
        ShaderOverview {
            gpu: Some(ShaderGpu { vendor: ShaderVendor::Nvidia, name: "GPU".into(), driver_version: "1".into() }),
            cache: ShaderCache { used_bytes: used, free_bytes: Some(5.0), can_change: true, ..ShaderCache::default() },
            threads: ShaderThreads { auto: 6.0, max: 8.0, ..ShaderThreads::default() },
            memory: ShaderMemory { auto: 6.0, max: 30.0, ram_gb: 32.0 },
            queue,
            games,
            cloud: status,
            ..ShaderOverview::default()
        }
    }

    fn plain(games: Vec<ShaderGameStatus>, used: f64) -> ShaderOverview {
        overview(games, used, ShaderQueueState::default(), cloud(CloudState::Synced, 5.0))
    }

    fn job(game_id: &str, phase: ShaderPhase) -> ShaderJob {
        ShaderJob { game_id: game_id.into(), phase, ..ShaderJob::default() }
    }

    // ------------ shareUnchanged ------------

    #[test]
    fn keeps_the_very_same_overview_when_nothing_changed() {
        let before = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        assert_eq!(share_unchanged(Some(&before), &plain(vec![game("a", 0.0), game("b", 0.0)], 100.0)), Shared::Same);
    }

    #[test]
    fn names_only_the_rows_that_changed_so_only_the_changed_row_redraws() {
        let before = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        let after = plain(vec![game("a", 0.0), game("b", 4.0)], 100.0);
        assert_eq!(share_unchanged(Some(&before), &after), Shared::Changed { rows: vec!["b".into()] });
        let mut store = ShaderStore::default();
        store.set_overview(before, 1.0);
        assert!(store.set_overview(after, 2.0));
        assert_eq!(store.overview.as_ref().map(|o| o.games[1].pending), Some(4.0));
    }

    #[test]
    fn keeps_every_row_when_only_the_summary_changed() {
        let before = plain(vec![game("a", 0.0)], 100.0);
        let after = plain(vec![game("a", 0.0)], 200.0);
        assert_eq!(share_unchanged(Some(&before), &after), Shared::Changed { rows: Vec::new() });
        let mut store = ShaderStore::default();
        store.set_overview(before, 1.0);
        assert!(store.set_overview(after, 2.0));
        assert_eq!(store.overview.as_ref().map(|o| o.cache.used_bytes), Some(200.0));
    }

    #[test]
    fn takes_the_first_overview_as_it_is() {
        let first = plain(vec![game("a", 0.0)], 100.0);
        assert_eq!(share_unchanged(None, &first), Shared::Changed { rows: vec!["a".into()] });
        let mut store = ShaderStore::default();
        assert!(store.set_overview(first.clone(), 1.0));
        assert_eq!(store.overview, Some(first));
    }

    #[test]
    fn keeps_the_overview_when_only_the_queue_or_the_sharing_status_changed() {
        let before = plain(vec![game("a", 0.0)], 100.0);
        let queued = overview(vec![game("a", 0.0)], 100.0, queue_of(&["a"], true), cloud(CloudState::Synced, 5.0));
        assert_eq!(share_unchanged(Some(&before), &queued), Shared::Same);
        let checking =
            overview(vec![game("a", 0.0)], 100.0, ShaderQueueState::default(), cloud(CloudState::Checking, 5.0));
        assert_eq!(share_unchanged(Some(&before), &checking), Shared::Same);
        let reordered = plain(vec![game("b", 0.0), game("a", 0.0)], 100.0);
        let two = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        assert_eq!(share_unchanged(Some(&two), &reordered), Shared::Changed { rows: Vec::new() });
    }

    // ------------ Sharing Status ------------

    #[test]
    fn takes_the_status_from_the_overview() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        assert_eq!(store.cloud.map(|c| c.state), Some(CloudState::Synced));
    }

    #[test]
    fn lets_a_newer_event_win_over_an_overview_asked_for_before_it() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        store.set_cloud(cloud(CloudState::Checking, 5.0), 50.0);
        let event_at = store.cloud_at;
        store.set_overview(plain(vec![game("a", 0.0)], 200.0), event_at - 1.0);
        assert_eq!(store.cloud.as_ref().map(|c| c.state), Some(CloudState::Checking));
        let newer = overview(vec![game("a", 0.0)], 300.0, ShaderQueueState::default(), cloud(CloudState::Synced, 9.0));
        store.set_overview(newer, event_at + 1.0);
        assert_eq!(store.cloud.map(|c| c.have), Some(9.0));
    }

    #[test]
    fn keeps_the_same_status_when_an_event_changes_nothing() {
        let mut store = ShaderStore::default();
        assert!(store.set_cloud(cloud(CloudState::Synced, 5.0), 1.0));
        assert!(!store.set_cloud(cloud(CloudState::Synced, 5.0), 2.0));
        assert_eq!(store.cloud_at, 2.0);
    }

    #[test]
    fn leaves_the_overview_and_its_rows_alone_on_an_event() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        let before = store.overview.clone();
        let offline = CloudStatus { retry_at_ms: Some(5000.0), ..cloud(CloudState::Offline, 5.0) };
        assert!(store.set_cloud(offline, 20.0));
        assert_eq!(store.overview, before);
        assert_eq!(store.cloud.map(|c| c.state), Some(CloudState::Offline));
    }

    // ------------ setOverview ------------

    #[test]
    fn takes_the_queue_from_the_overview_without_counting_it_as_an_event() {
        let mut store = ShaderStore::default();
        let queued = overview(vec![game("a", 0.0)], 100.0, queue_of(&["a"], false), cloud(CloudState::Synced, 5.0));
        store.set_overview(queued, 1.0);
        assert_eq!(store.queue.items.iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(store.queue_rev, 0);
    }

    #[test]
    fn keeps_the_same_queue_when_the_overview_carries_the_same_queue() {
        let mut store = ShaderStore::default();
        let at = |used| overview(vec![game("a", 0.0)], used, queue_of(&["a"], false), cloud(CloudState::Synced, 5.0));
        store.set_overview(at(100.0), 1.0);
        let first = store.queue.clone();
        assert!(store.set_overview(at(200.0), 2.0));
        assert_eq!(store.queue, first);
        assert!(!store.set_overview(at(200.0), 3.0));
    }

    // ------------ Queue Events ------------

    #[test]
    fn stores_the_queue_and_counts_the_event_so_the_page_refreshes() {
        let mut store = ShaderStore::default();
        assert!(store.set_queue_from_event(queue_of(&["a", "b"], true)));
        assert!(store.queue.started);
        assert_eq!(store.queue.items.len(), 2);
        assert_eq!(store.queue_rev, 1);
    }

    #[test]
    fn ignores_an_event_that_changes_nothing() {
        let mut store = ShaderStore::default();
        store.set_queue_from_event(queue_of(&["a"], false));
        let before = store.queue.clone();
        assert!(!store.set_queue_from_event(queue_of(&["a"], false)));
        assert_eq!(store.queue, before);
        assert_eq!(store.queue_rev, 1);
    }

    #[test]
    fn applies_a_local_reorder_without_counting_it_as_an_event() {
        let mut store = ShaderStore::default();
        store.set_queue_from_event(queue_of(&["a", "b"], false));
        assert!(store.set_queue(queue_of(&["b", "a"], false)));
        assert_eq!(store.queue.items.iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(store.queue_rev, 1);
    }

    // ------------ Progress Events ------------

    #[test]
    fn keeps_a_running_job_and_drops_it_once_it_ended() {
        let mut store = ShaderStore::default();
        assert!(store.apply(ShaderJob { done: 5.0, total: 10.0, ..job("a", ShaderPhase::Compiling) }, 0.0));
        assert_eq!(store.jobs["a"].done, 5.0);
        assert!(!store.apply(ShaderJob { done: 5.0, total: 10.0, ..job("a", ShaderPhase::Compiling) }, 1.0));
        assert!(store.apply(job("a", ShaderPhase::Done), 2.0));
        assert!(!store.jobs.contains_key("a"));
        assert!(!store.apply(job("a", ShaderPhase::Done), 3.0));
    }

    #[test]
    fn keeps_a_scan_job_apart_from_the_compile_of_another_game() {
        let mut store = ShaderStore::default();
        store.apply(ShaderJob { kind: ShaderJobKind::Scan, ..job("a", ShaderPhase::Scanning) }, 0.0);
        store.apply(job("b", ShaderPhase::Scanning), 0.0);
        assert!(store.queue.items.is_empty());
        assert_eq!([store.jobs["a"].kind, store.jobs["b"].kind], [ShaderJobKind::Scan, ShaderJobKind::Compile]);
        assert_eq!([is_scanning(store.jobs.get("a")), is_scanning(store.jobs.get("b"))], [true, false]);
    }

    #[test]
    fn remembers_how_fast_a_compile_runs_while_its_game_is_queued_and_forgets_it_once_the_game_leaves() {
        let mut store = ShaderStore::default();
        let speed = |store: &ShaderStore| store.rates.get("a").map(|rates| rates.values.clone());
        store.set_queue_from_event(queue_of(&["a"], true));
        store.apply(ShaderJob { rate: 120.0, ..job("a", ShaderPhase::Compiling) }, 0.0);
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.apply(job("a", ShaderPhase::Stopped), 10.0);
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.set_queue_from_event(queue_of(&["a", "b"], false));
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.set_queue_from_event(queue_of(&["b"], false));
        assert_eq!(speed(&store), None);
    }

    #[test]
    fn the_master_switch_is_on_unless_it_was_turned_off() {
        let values = |value: &str| HashMap::from([("shaderPrecompile".to_string(), value.to_string())]);
        assert!(master(&HashMap::new()));
        assert!(master(&values("true")));
        assert!(!master(&values("false")));
    }
}
