// ------------ Shader Verdict ------------
// What a game's shaders stand at: its plan's counts, the status the Shaders page shows with its reason, its coverage,
// when a background trigger queues a compile or asks for one, and whether a compile reached the game's driver cache.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use peebify_helpers::shaders::nvapi::Limit;
use peebify_helpers::shaders::pack::Key;
use peebify_helpers::shaders::session::{parse_creates, Creates, CREATES_NAME, CREATE_RECORD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::system::host::App;
use crate::backend::{library::game_profiles, now_ms, system::fs_util};
use super::ShaderService;
use super::api::api_for;
use super::cache::{self, CacheLoss};
use super::d3dscache::{self, FoldView, Waits};
use super::freshness::plan_stale;
use super::gpu::{self, Caps, Gpu};
use super::library::{mtime_ms, Library};
use super::plan::stamp_now;
use super::queue::{Kind, Source, Trigger};
use super::status::{
    self, background_mode, cache_size, failed_identity, game_dir, key_sections, known_driver, last_failed, shared_on,
    load_state, same_target, target_identity, target_now, unreached, update_state, view_keys, Background, GameState,
    Reach, Support, Unsupported, COMPLETE_UNKNOWN, CRASHED_FILE, FAILED_FILE, PLAN_FILE, WARMED_FILE,
};

// ------------ Counting The Plan ------------
// Each plan item counts once, walking the sorted key files that belong to the current target.
// Nothing counts as compiled after a lost cache, and counts are kept until one of the key files changes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct KeyCounts {
    pub(super) items: usize,
    pub(super) compiled: usize,
    pub(super) pending: usize,
    pub(super) refused: Option<usize>,
    pub(super) unbuilt: usize,
    pub(super) unsupported: usize,
    pub(super) crashed: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    files: [Option<(u64, i64)>; 4],
    target: String,
    owner: String,
    case: bool,
    lost: bool,
}

static COUNTED: LazyLock<Mutex<HashMap<PathBuf, (Stamp, KeyCounts)>>> = LazyLock::new(Default::default);

const KEY_FILES: [&str; 4] = [PLAN_FILE, WARMED_FILE, FAILED_FILE, CRASHED_FILE];

// Returns the plan counts for a game folder, counting again only when its key files or target changed.
pub(super) fn key_counts(dir: &Path, state: &GameState, target: &str, caps: Caps, lost: bool) -> KeyCounts {
    let stamp = Stamp {
        files: KEY_FILES.map(|name| std::fs::metadata(dir.join(name)).ok().map(|m| (m.len(), mtime_ms(&m)))),
        target: target.to_string(),
        owner: target_identity(&state.driver, &state.exe, &state.api),
        case: caps.key_case_sensitive,
        lost,
    };
    if let Some((seen, counts)) = COUNTED.lock().get(dir) {
        if *seen == stamp {
            return *counts;
        }
    }
    let (counts, readable) = count(dir, state, target, caps, lost);
    let mut counted = COUNTED.lock();
    match readable {
        true => counted.insert(dir.to_path_buf(), (stamp, counts)),
        false => counted.remove(dir),
    };
    counts
}

// Drops the kept counts for this game folder so the next look counts again.
pub(super) fn forget_counts(dir: &Path) {
    COUNTED.lock().remove(dir);
}

// Trims the kept counts down to the most recently changed game folders.
pub(super) fn trim_counts() {
    let newest = |(stamp, _): &(Stamp, KeyCounts)| stamp.files.iter().flatten().map(|(_, at)| *at).max();
    super::library::keep_newest(&mut COUNTED.lock(), super::library::KEEP_NEWEST, newest);
}

// Counts the plan against the compiled, refused and crashed files, telling whether the plan was readable.
fn count(dir: &Path, state: &GameState, target: &str, caps: Caps, lost: bool) -> (KeyCounts, bool) {
    let read = |name: &str| std::fs::read(dir.join(name)).ok();
    let plan_bytes = read(PLAN_FILE);
    let plan = match plan_bytes.as_deref() {
        None => Some(Cow::Borrowed(&[][..])),
        Some(bytes) => view_keys(bytes, state).and_then(|view| ordered(view.sections.first()?)),
    };
    let Some(plan) = plan else {
        return (KeyCounts::default(), false);
    };
    let warmed_bytes = read(WARMED_FILE).filter(|_| !lost);
    let warmed = warmed_bytes
        .as_deref()
        .and_then(|bytes| view_keys(bytes, state))
        .filter(|view| (!view.legacy || !state.driver.is_empty()) && same_target(&view.identity, target, caps))
        .and_then(|view| ordered(view.sections.first()?));
    let failed_bytes = read(FAILED_FILE);
    let failed = failed_bytes
        .as_deref()
        .and_then(key_sections)
        .filter(|(identity, _)| same_target(identity, &failed_identity(target), caps))
        .and_then(|(_, sections)| {
            let unsupported = match sections.get(2) {
                Some(keys) => ordered(keys)?,
                None => Cow::Borrowed(&[][..]),
            };
            Some([ordered(sections.first()?)?, ordered(sections.get(1)?)?, unsupported])
        });
    let crashed_bytes = read(CRASHED_FILE);
    let crashed = crashed_bytes
        .as_deref()
        .and_then(key_sections)
        .filter(|(identity, _)| same_target(identity, target, caps))
        .and_then(|(_, sections)| ordered(sections.first()?));
    let none = Cow::Borrowed(&[][..]);
    let [refused, unbuilt, unsupported] = failed.as_ref().map_or([&none, &none, &none], |failed| failed.each_ref());
    let (warmed, crashed) = (warmed.as_deref().unwrap_or_default(), crashed.as_deref().unwrap_or_default());
    let counts = walk(&plan, warmed, [&refused[..], &unbuilt[..], &unsupported[..]], crashed);
    (KeyCounts { refused: counts.refused.filter(|_| failed.is_some()), ..counts }, true)
}

// Returns the keys sorted, borrowing them when already in order, or none when a key repeats.
fn ordered(keys: &[Key]) -> Option<Cow<'_, [Key]>> {
    if keys.is_sorted_by(|a, b| a < b) {
        return Some(Cow::Borrowed(keys));
    }
    let mut owned = keys.to_vec();
    owned.sort_unstable();
    owned.windows(2).all(|pair| pair[0] != pair[1]).then_some(Cow::Owned(owned))
}

struct Cursor<'a> {
    keys: &'a [Key],
}

impl Cursor<'_> {
    // Tells whether the sorted list holds this key, moving past smaller keys for the next look.
    fn holds(&mut self, key: &Key) -> bool {
        while let Some((first, rest)) = self.keys.split_first() {
            if first >= key {
                break;
            }
            self.keys = rest;
        }
        self.keys.first() == Some(key)
    }
}

// Sorts every plan item into exactly one count in a single walk over the sorted lists.
fn walk(plan: &[Key], warmed: &[Key], [refused, unbuilt, unsupported]: [&[Key]; 3], crashed: &[Key]) -> KeyCounts {
    let [mut warmed, mut refused, mut unbuilt, mut unsupported, mut crashed] =
        [warmed, refused, unbuilt, unsupported, crashed].map(|keys| Cursor { keys });
    let mut counts = KeyCounts { items: plan.len(), ..KeyCounts::default() };
    let mut turned_down = 0;
    for key in plan {
        if warmed.holds(key) {
            counts.compiled += 1;
        } else if refused.holds(key) {
            turned_down += 1;
        } else if unsupported.holds(key) {
            counts.unsupported += 1;
        } else if unbuilt.holds(key) {
            counts.unbuilt += 1;
        } else if crashed.holds(key) {
            counts.crashed += 1;
        } else {
            counts.pending += 1;
        }
    }
    counts.refused = Some(turned_down);
    counts
}

impl ShaderService {
    // Returns a game's plan counts for its current target, counting nothing compiled after a lost cache.
    pub(super) fn counts_for(&self, game_id: &str, dir: &Path, state: &GameState, gpu: &Gpu) -> KeyCounts {
        let api = api_for(&self.app, game_id, game_profiles::profile(game_id), state);
        let lost = cache::cache_lost(game_id, dir, state, gpu) || state.d3dscache.damaged;
        key_counts(dir, state, &target_now(game_id, state, gpu, &api), gpu.caps(), lost)
    }
}

// ------------ The Verdict ------------
// The first match wins: can't compile, refused, ready, needs compiling again, didn't reach the game, not folded in.
// New pipelines make it stale from 500 or 1% of the plan, else it is compiled, perhaps with a note.
const NEW_MINIMUM: usize = 500;
const NEW_SHARE: usize = 100;
const PARTLY_SHARE: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ready {
    LastFailed,
    Unfinished { done: usize, total: usize },
    NotPlanned,
    NothingFound,
    NeverCompiled,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Stale {
    Driver { from: String, to: String },
    Api { from: String, to: String },
    Damaged,
    CacheGone,
    CachePartlyGone,
    CacheMissed,
    New { count: usize },
    More { count: usize },
    PlanChanged { count: usize },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Note {
    Unreached,
    NotReached,
    CloseFirst,
    RunOnce,
    TooBig,
    CacheFull,
    GameCacheFull,
    Partly { refused: usize, items: usize },
    NewBelow { count: usize },
    More { count: usize },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Status {
    Unsupported(Unsupported),
    Ready(Ready),
    Stale(Stale),
    Compiled(Option<Note>),
}

impl Status {
    // Returns the status code the Shaders page shows for this verdict.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Status::Unsupported(Unsupported::NeedsRecording) => "needsRecording",
            Status::Unsupported(_) => "unsupported",
            Status::Ready(_) => "ready",
            Status::Stale(_) => "stale",
            Status::Compiled(_) => "compiled",
        }
    }

    // Returns the reason code the Shaders page shows with the status, or none for a plain compiled one.
    pub(super) fn why(&self) -> Option<&'static str> {
        Some(match self {
            Status::Unsupported(reason) => reason.code(),
            Status::Ready(Ready::LastFailed) => "lastFailed",
            Status::Ready(Ready::Unfinished { .. }) => "unfinished",
            Status::Ready(Ready::NotPlanned) => "notPlanned",
            Status::Ready(Ready::NothingFound) => "nothingFound",
            Status::Ready(Ready::NeverCompiled) => "neverCompiled",
            Status::Stale(Stale::Driver { .. }) => "driver",
            Status::Stale(Stale::Api { .. }) => "api",
            Status::Stale(Stale::Damaged) => "damaged",
            Status::Stale(Stale::CacheGone) => "cacheGone",
            Status::Stale(Stale::CachePartlyGone) => "cachePartlyGone",
            Status::Stale(Stale::CacheMissed) => "cacheMissed",
            Status::Stale(Stale::New { .. }) => "new",
            Status::Stale(Stale::PlanChanged { .. }) => "planChanged",
            Status::Stale(Stale::More { .. }) | Status::Compiled(Some(Note::More { .. })) => "canCompileMore",
            Status::Compiled(Some(Note::Unreached)) => "unreached",
            Status::Compiled(Some(Note::NotReached)) => "notReached",
            Status::Compiled(Some(Note::CloseFirst)) => "closeFirst",
            Status::Compiled(Some(Note::RunOnce)) => "runOnce",
            Status::Compiled(Some(Note::TooBig)) => "tooBig",
            Status::Compiled(Some(Note::CacheFull)) => "cacheFull",
            Status::Compiled(Some(Note::GameCacheFull)) => "gameCacheFull",
            Status::Compiled(Some(Note::Partly { .. })) => "partly",
            Status::Compiled(Some(Note::NewBelow { .. })) => "newBelow",
            Status::Compiled(None) => return None,
        })
    }

    // Returns the numbers the reason text fills in, such as counts or driver versions.
    pub(super) fn why_vars(&self) -> Value {
        match self {
            Status::Ready(Ready::Unfinished { done, total }) => json!({ "done": done, "total": total }),
            Status::Stale(Stale::Driver { from, to } | Stale::Api { from, to }) => json!({ "from": from, "to": to }),
            Status::Stale(Stale::New { count } | Stale::More { count } | Stale::PlanChanged { count })
            | Status::Compiled(Some(Note::NewBelow { count } | Note::More { count })) => json!({ "count": count }),
            Status::Compiled(Some(Note::Partly { refused, items })) => json!({ "refused": refused, "items": items }),
            _ => json!({}),
        }
    }

    // Tells whether the last compile failed for this driver.
    pub(super) fn failed(&self) -> bool {
        *self == Status::Ready(Ready::LastFailed)
    }

    // Tells whether a past compile was found not to reach the game.
    pub(super) fn unreached(&self) -> bool {
        *self == Status::Compiled(Some(Note::Unreached))
    }

    // Tells whether the status asks for a compile, leaving out a failed one and a game with nothing found.
    pub(super) fn wants_compile(&self) -> bool {
        matches!(self, Status::Ready(_) | Status::Stale(_)) && !self.failed() && *self != Status::Ready(Ready::NothingFound)
    }
}

// Returns how many new pipelines make a plan stale: 1% of its items, but at least 500.
pub(super) fn new_minimum(items: usize) -> usize {
    (items / NEW_SHARE).max(NEW_MINIMUM)
}

// Tells whether the game has a complete compile, guessing from older saved state when the time is unknown.
pub(super) fn complete(state: &GameState, pending: usize) -> bool {
    match state.complete_ms {
        Some(COMPLETE_UNKNOWN) => {
            state.last_compile_secs.is_some() || (state.last_compile_ms.is_some() && pending == 0)
        }
        known => known.is_some(),
    }
}

// Returns a partly note when refused and crashing items pass a tenth of the plan.
pub(super) fn partly(counts: &KeyCounts) -> Option<Note> {
    let refused = counts.refused? + counts.crashed;
    (counts.items > 0 && refused * PARTLY_SHARE > counts.items).then_some(Note::Partly { refused, items: counts.items })
}

// Works out the status the Shaders page shows for a game, where the first matching case wins.
pub(super) fn status_of(
    support: Result<(), Unsupported>,
    state: &GameState,
    gpu: Option<&Gpu>,
    api: &str,
    cache: Option<CacheLoss>,
    counts: &KeyCounts,
    fold: FoldView,
) -> Status {
    if let Err(reason) = support {
        return Status::Unsupported(reason);
    }
    if gpu.is_some_and(|gpu| last_failed(state, &known_driver(gpu, state))) {
        return Status::Ready(Ready::LastFailed);
    }
    if !complete(state, counts.pending) {
        return Status::Ready(match (counts.items, counts.compiled) {
            (0, _) if state.nothing_found => Ready::NothingFound,
            (0, _) => Ready::NotPlanned,
            (total, done) if done > 0 => Ready::Unfinished { done, total },
            _ => Ready::NeverCompiled,
        });
    }
    if let Some(gpu) = gpu.filter(|gpu| !gpu.driver_id.is_empty() && !state.driver.is_empty()) {
        if gpu.driver_id != state.driver {
            return Status::Stale(Stale::Driver { from: state.driver_label.clone(), to: gpu.driver_version.clone() });
        }
    }
    if !state.api.is_empty() && state.api != api {
        return Status::Stale(Stale::Api { from: state.api.clone(), to: api.to_string() });
    }
    if fold.damaged {
        return Status::Stale(Stale::Damaged);
    }
    match cache {
        Some(CacheLoss::Gone) => return Status::Stale(Stale::CacheGone),
        Some(CacheLoss::PartGone) => return Status::Stale(Stale::CachePartlyGone),
        Some(CacheLoss::Missed) => return Status::Stale(Stale::CacheMissed),
        _ => {}
    }
    if unreached(state) {
        return Status::Compiled(Some(Note::Unreached));
    }
    match fold.waits {
        Waits::Nothing => {}
        Waits::Fold => return Status::Compiled(Some(Note::NotReached)),
        Waits::Exit => return Status::Compiled(Some(Note::CloseFirst)),
        Waits::Run => return Status::Compiled(Some(Note::RunOnce)),
    }
    let (count, more) = (counts.pending, state.planned_more);
    if count >= new_minimum(counts.items) {
        return Status::Stale(match more {
            true if count * 2 > counts.items => Stale::PlanChanged { count },
            true => Stale::More { count },
            false => Stale::New { count },
        });
    }
    let below = (count > 0).then_some(if more { Note::More { count } } else { Note::NewBelow { count } });
    Status::Compiled(match cache {
        Some(CacheLoss::OverLimit) => Some(Note::TooBig),
        Some(CacheLoss::Full) => Some(Note::CacheFull),
        Some(CacheLoss::GameFull) => Some(Note::GameCacheFull),
        _ => partly(counts).or(below),
    })
}

// ------------ Coverage ------------
// Compiled items over plan items plus left-out shaders, an approximation on DirectX 11; never 100 while anything is
// left out or not compiled, and none without anything found.

// Returns the share of found shaders that are compiled, below 100 while any are left, or none.
pub(super) fn coverage_percent(compiled: usize, items: usize, left_out: usize) -> Option<usize> {
    let found = items + left_out;
    if found == 0 {
        return None;
    }
    let percent = compiled.min(items) * 100 / found;
    Some(if compiled < items || left_out > 0 { percent.min(99) } else { percent })
}

// ------------ Background Wishes ------------
// A trigger is worth a compile from one new pipeline after an update or driver, else 500 or 1%, at most daily, asking
// when too big; never in a failing loop or into AMD's full cache.
const JUMP_MINIMUMS: usize = 20;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const STUCK_TRIES: usize = 2;
const BIG_FLOOR: usize = 20_000;
const SPARE_BYTES: u64 = 10 << 30;

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Auto {
    pub(super) at_ms: Option<i64>,
    pub(super) pending: usize,
    pub(super) tries: usize,
    pub(super) key: String,
    pub(super) failed_key: Option<String>,
    pub(super) held_key: Option<String>,
    pub(super) asked: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Held {
    Disk,
    Limit,
    Full,
    Big,
}

impl Held {
    // Returns the log reason for why a background compile is held back.
    fn note(self) -> &'static str {
        match self {
            Held::Disk => "it would leave too little room on the driver cache's drive",
            Held::Limit => "it would pass the driver's cache limit",
            Held::Full => "the AMD driver's shader cache is full, so it would only push out other games",
            Held::Big => "it is far bigger than its last compile",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Decision {
    Run,
    Hold(Held),
    Skip,
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Room {
    pub(super) growth: Option<u64>,
    pub(super) limited: Option<u64>,
    pub(super) free: Option<u64>,
    pub(super) used: u64,
    pub(super) limit: Option<u64>,
    pub(super) full: bool,
    pub(super) last_created: usize,
}

pub(super) struct Gate<'a> {
    pub(super) status: &'a Status,
    pub(super) counts: KeyCounts,
    pub(super) complete_ms: Option<i64>,
    pub(super) auto: &'a Auto,
    pub(super) key: &'a str,
    pub(super) now_ms: i64,
    pub(super) room: Room,
    pub(super) found_nothing: bool,
}

// Tells whether the game needs work: its status asks for a compile, or its plan is stale.
pub(super) fn wants_work(status: &Status, plan_stale: bool) -> bool {
    status.wants_compile() || (plan_stale && !status.failed() && !status.unreached())
}

// Builds the key that names one driver, plan print and plan stamp for background compiles.
pub(super) fn auto_key(driver: &str, print: &str, stamp: &str) -> String {
    format!("{driver}|{print}|{stamp}")
}

// Returns the pending count of the last background run unless a compile completed after it.
fn baseline(auto: &Auto, complete_ms: Option<i64>) -> usize {
    match auto.at_ms {
        Some(at) if complete_ms.is_none_or(|done| done <= at) => auto.pending,
        _ => 0,
    }
}

// Tells whether a background run is the same one as before, with the same key and no fewer pending.
fn same_run(auto: &Auto, pending: usize, key: &str) -> bool {
    auto.at_ms.is_some() && auto.key == key && pending >= auto.pending
}

// Tells whether background runs keep failing to reduce the pending count and should stop retrying.
fn stuck(auto: &Auto, pending: usize, key: &str) -> bool {
    same_run(auto, pending, key) && pending == auto.pending && auto.tries + 1 >= STUCK_TRIES
}

// Estimates the Windows cache growth that counts toward the driver limit, from the ray tracing share.
pub(super) fn dxcache_share(growth: Option<u64>, traced: usize, items: usize) -> u64 {
    let growth = u128::from(growth.unwrap_or(0));
    u64::try_from(growth * traced.min(items) as u128 / items.max(1) as u128).unwrap_or(u64::MAX)
}

// Returns why a background compile is held back: disk room, the cache limit, a full cache or its size.
fn held(room: &Room, pending: usize, sized: bool) -> Option<Held> {
    let growth = room.growth.unwrap_or(0);
    if room.free.is_some_and(|free| growth > free.saturating_sub(SPARE_BYTES)) {
        return Some(Held::Disk);
    }
    if room.limit.is_some_and(|limit| room.used + room.limited.unwrap_or(growth) > limit) {
        return Some(Held::Limit);
    }
    if room.full {
        return Some(Held::Full);
    }
    (sized && pending > (2 * room.last_created).max(BIG_FLOOR)).then_some(Held::Big)
}

// Decides whether a background trigger runs a compile, holds it back or skips it.
pub(super) fn decide(trigger: Trigger, gate: &Gate) -> Decision {
    let Gate { status, counts, auto, key, now_ms, .. } = *gate;
    let new_files = trigger == Trigger::Updated(true);
    let waits = (status.failed() || *status == Status::Ready(Ready::NothingFound)) && !new_files;
    if status.unreached() || waits || auto.failed_key.as_deref() == Some(key) || stuck(auto, counts.pending, key) {
        return Decision::Skip;
    }
    let minimum = new_minimum(counts.items);
    let need = match (trigger, status) {
        (_, Status::Ready(Ready::LastFailed)) => 0,
        (_, Status::Ready(_)) => usize::from(counts.items > 0),
        (Trigger::Updated(_) | Trigger::Driver, _) => 1,
        _ => minimum,
    };
    let jumped = counts.pending.saturating_sub(baseline(auto, gate.complete_ms)) >= minimum * JUMP_MINIMUMS;
    let today = auto.at_ms.is_some_and(|at| now_ms - at < DAY_MS);
    let put_off = trigger == Trigger::Interrupted;
    let daily = today && !jumped && !(gate.found_nothing && counts.items > 0);
    if counts.pending < need || (!put_off && (daily || auto.held_key.as_deref() == Some(key))) {
        return Decision::Skip;
    }
    let sized = matches!(trigger, Trigger::Startup | Trigger::Driver);
    held(&gate.room, counts.pending, sized).map_or(Decision::Run, Decision::Hold)
}

// Tells whether the active job is a background compile that should stamp the auto state when it starts.
fn stamps_auto(kind: Kind, source: Source, prelaunch: bool, started: bool) -> bool {
    kind == Kind::Compile && source == Source::Background && !prelaunch && !started
}

// Records a background compile start, counting a retry when it is the same run as before.
pub(super) fn stamp(auto: &mut Auto, now_ms: i64, pending: usize, key: &str) {
    auto.tries = if same_run(auto, pending, key) { auto.tries + 1 } else { 0 };
    (auto.at_ms, auto.pending, auto.key) = (Some(now_ms), pending, key.to_string());
}

// Records that a prompt was shown for a background compile, resetting retries when the key changed.
fn note_prompt(auto: &mut Auto, now_ms: i64, pending: usize, key: &str) {
    if auto.key != key {
        auto.tries = 0;
    }
    (auto.at_ms, auto.pending, auto.key) = (Some(now_ms), pending, key.to_string());
}

// Builds the key for an ask prompt, so the same reason is asked about only once.
pub(super) fn ask_key(driver: &str, state: &GameState, status: &Status, items: usize) -> String {
    let why = match status {
        Status::Stale(Stale::New { count } | Stale::More { count } | Stale::PlanChanged { count }) => {
            format!("new{}", count / new_minimum(items))
        }
        _ => status.why().unwrap_or_default().to_string(),
    };
    format!("{driver}|{}|{}|{why}", state.print, state.complete_ms.unwrap_or_default())
}

// Tells whether to ask about a compile: the status wants one and this reason wasn't asked yet.
pub(super) fn should_ask(status: &Status, key: &str, asked: Option<&str>) -> bool {
    status.wants_compile() && asked != Some(key)
}

pub(super) struct Wish {
    pub(super) decision: Decision,
    pub(super) ask: Option<String>,
    pub(super) bytes: Option<u64>,
    dir: PathBuf,
    key: String,
    pending: usize,
}

// Changes the saved background compile state of a game folder, ignoring a failed save.
fn save_auto(dir: &Path, change: impl FnOnce(&mut Auto)) {
    let _ = update_state(dir, |state| change(&mut state.auto));
}

impl ShaderService {
    // Judges a game and returns the verdict with its driver and background compile key.
    fn auto_inputs(&self, game_id: &str) -> (Judged, String, String) {
        let judged = self.judge(game_id);
        let (Support { state, dir, api, ray_tracing, .. }, gpu) = (&judged.support, judged.gpu.as_ref());
        let driver = gpu.map_or_else(|| state.driver.clone(), |gpu| known_driver(gpu, state));
        let stamp = gpu.map(|gpu| stamp_now(dir, api, gpu.vendor, *ray_tracing)).unwrap_or_default();
        let key = auto_key(&driver, &state.print, &stamp);
        (judged, driver, key)
    }

    // Gathers the disk room, cache limit and expected growth that decide whether a compile may run.
    fn room(&self, game_id: &str, support: &Support, gpu: &Gpu, counts: &KeyCounts) -> Room {
        let free = cache::cache_dir(gpu.vendor)
            .and_then(|dir| fs_util::existing_probe_dir(&dir))
            .and_then(|probe| fs_util::disk_free_total(&probe).ok())
            .map(|(free, _)| free);
        let caps = gpu.caps();
        let limit = caps.cache_limit_settable.then(gpu::cache_limit).flatten().filter(|limit| !limit.off());
        let growth = cache_size(game_id, &support.dir, &support.state, gpu, counts, None).growth;
        let traced = || match support.ray_tracing {
            true => Library::ray_tracing_objects(&support.dir, shared_on(&self.app)),
            false => 0,
        };
        let windows = d3dscache::on_d3dscache(gpu) && support.api == "dx12";
        Room {
            growth,
            limited: windows.then(|| dxcache_share(growth, traced(), counts.items)),
            free,
            used: cache::cache_used(gpu.vendor),
            limit: limit.and_then(Limit::bytes),
            full: cache::evicts(caps, gpu.vendor, &support.api)
                && cache::full(caps, cache::cap_used(gpu.vendor)),
            last_created: support.state.last.map_or(0, |last| last.created),
        }
    }

    // Works out what a background trigger wants for a game: run, hold or skip, and whether to ask.
    pub(super) fn wish(&self, game_id: &str, trigger: Trigger) -> Wish {
        let (judged, driver, key) = self.auto_inputs(game_id);
        let Judged { support, gpu, counts, status, .. } = judged;
        let room = gpu.as_ref().map(|gpu| self.room(game_id, &support, gpu, &counts)).unwrap_or_default();
        let state = &support.state;
        let (complete_ms, auto, now_ms) = (state.complete_ms, &state.auto, now_ms());
        let found_nothing = state.nothing_found;
        let gate = Gate { status: &status, counts, complete_ms, auto, key: &key, now_ms, room, found_nothing };
        let decision = decide(trigger, &gate);
        let ask = Some(ask_key(&driver, state, &status, counts.items))
            .filter(|ask| should_ask(&status, ask, state.auto.asked.as_deref()));
        Wish { decision, ask, bytes: room.growth, dir: support.dir, key, pending: counts.pending }
    }

    // Tells whether a held or asked compile is offered to the user, saving that it was offered.
    pub(super) fn offered(&self, game_id: &str, mode: Background, wish: &Wish) -> bool {
        let prompt = match (mode, wish.decision) {
            (_, Decision::Skip) => false,
            (_, Decision::Hold(Held::Full)) => {
                log::info!("shaders: {game_id} isn't compiled or offered, since {}", Held::Full.note());
                false
            }
            (Background::Ask, _) => wish.ask.is_some(),
            (_, Decision::Hold(why)) => {
                log::info!("shaders: {game_id} isn't compiled on its own, since {}", why.note());
                true
            }
            _ => false,
        };
        if prompt {
            let (now, ask) = (now_ms(), wish.ask.clone().filter(|_| mode == Background::Ask));
            save_auto(&wish.dir, |auto| {
                note_prompt(auto, now, wish.pending, &wish.key);
                match ask {
                    Some(ask) => auto.asked = Some(ask),
                    None => auto.held_key = Some(wish.key.clone()),
                }
            });
        }
        prompt
    }

    // Stamps the auto state when a background compile actually starts, and does nothing for other jobs.
    pub(super) fn note_auto_start(&self, game_id: &str) {
        let stamps = {
            let inner = self.inner.lock();
            let started = inner.queue.started();
            inner.active.as_ref().is_some_and(|a| stamps_auto(a.kind, a.source, a.prelaunch, started))
        };
        if !stamps {
            return;
        }
        let (judged, _, key) = self.auto_inputs(game_id);
        let (now, pending) = (now_ms(), judged.counts.pending);
        save_auto(&judged.support.dir, |auto| stamp(auto, now, pending, &key));
    }

    // Remembers a failed compile so background triggers skip it, and clears that mark after one succeeds.
    pub(super) fn note_compiled(&self, game_id: &str, failed: bool, clears: bool) {
        if failed || (clears && load_state(&game_dir(&self.app, game_id)).auto.failed_key.is_some()) {
            let (judged, _, key) = self.auto_inputs(game_id);
            save_auto(&judged.support.dir, |auto| auto.failed_key = failed.then_some(key));
        }
    }
}

// ------------ Queueing Or Asking ------------
// A background trigger acts on its wish: the game's background setting queues the compile for when the PC is idle or
// offers it through the ask prompt, which lists the games asked about with the size of those held back.
const ASK_EVENT: &str = "shader-ask";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Put {
    Queued,
    Offered,
    Not,
}

impl ShaderService {
    // Acts on a background trigger by queueing the compile for idle time or offering it in the ask prompt.
    pub(super) async fn background_trigger(self: &Arc<Self>, game_id: &str, trigger: Trigger) -> Put {
        let mode = background_mode(&self.app);
        if mode == Background::Off || !self.can_compile(game_id) {
            return Put::Not;
        }
        let id = game_id.to_string();
        let Some(wish) = self.blocking(move |service| service.wish(&id, trigger)).await else {
            return Put::Not;
        };
        match (mode, wish.decision) {
            (_, Decision::Skip) => Put::Not,
            (Background::Idle, Decision::Run) => {
                self.add_item(game_id, Source::Background, Kind::Compile);
                Put::Queued
            }
            _ if self.ask(game_id, mode, &wish) => Put::Offered,
            _ => Put::Not,
        }
    }

    // Adds a game to the ask prompt, telling the window only when the list changed.
    fn ask(&self, game_id: &str, mode: Background, wish: &Wish) -> bool {
        let busy = {
            let inner = self.inner.lock();
            inner.queue.get(game_id).is_some() || inner.active.as_ref().is_some_and(|a| a.game_id == game_id)
        };
        if busy || !self.offered(game_id, mode, wish) {
            return false;
        }
        let held = matches!(wish.decision, Decision::Hold(_)).then(|| wish.bytes.unwrap_or(0));
        let asked = {
            let mut inner = self.inner.lock();
            if inner.asked.insert(game_id.to_string(), held) == Some(held) {
                return true;
            }
            ask_json(&inner.asked)
        };
        let _ = self.app.emit(ASK_EVENT, asked);
        true
    }

    // Removes one game or all from the ask prompt and tells the window when the list changed.
    pub(super) fn clear_asked(&self, only: Option<&str>) {
        let remaining = {
            let mut inner = self.inner.lock();
            let before = inner.asked.len();
            match only {
                Some(id) => {
                    inner.asked.remove(id);
                }
                None => inner.asked.clear(),
            }
            (inner.asked.len() != before).then(|| ask_json(&inner.asked))
        };
        if let Some(asked) = remaining {
            let _ = self.app.emit(ASK_EVENT, asked);
        }
    }
}

// Returns the log phrase for what a background trigger did with the compile.
pub(super) fn put_off_note(put: Put, mode: Background) -> &'static str {
    match (put, mode) {
        (Put::Queued, _) => "so it is queued for when the PC is idle",
        (Put::Offered, _) => "so it is offered through the ask prompt",
        (Put::Not, Background::Off) => "and it isn't queued because background compiling is off",
        (Put::Not, _) => "and it isn't queued on its own this time",
    }
}

// Builds the ask prompt event with its sorted game ids and the sizes of held compiles.
fn ask_json(asked: &HashMap<String, Option<u64>>) -> Value {
    let mut ids: Vec<&String> = asked.keys().collect();
    ids.sort();
    let held = |id: &&String| asked.get(*id).copied().flatten().map(|bytes| json!({ "gameId": id, "bytes": bytes }));
    let held: Vec<Value> = ids.iter().filter_map(held).collect();
    json!({ "gameIds": ids, "held": held })
}

// ------------ Judging A Game ------------
// One look at a game for the service: its support, card, cache verdict, counts, status and whether its plan is stale.
pub(super) struct Judged {
    pub(super) support: Support,
    pub(super) gpu: Option<Gpu>,
    pub(super) cache: Option<CacheLoss>,
    pub(super) counts: KeyCounts,
    pub(super) status: Status,
    pub(super) plan_stale: bool,
}

impl Judged {
    // Tells whether the judged game needs a compile or a fresh plan.
    pub(super) fn wants_compile(&self) -> bool {
        wants_work(&self.status, self.plan_stale)
    }
}

impl ShaderService {
    // Takes one look at a game for its support, card, cache verdict, counts, status and plan staleness.
    pub(super) fn judge(&self, game_id: &str) -> Judged {
        let support = self.support_of(game_id);
        let gpu = self.gpu();
        let supported = support.verdict.is_ok();
        let engine = game_profiles::shader_profile(game_profiles::profile(game_id)).map(|s| s.engine);
        let stale = |gpu: &Gpu| plan_stale(&support, gpu.vendor, engine);
        let plan_stale = supported && gpu.as_ref().is_some_and(stale);
        let cache = gpu
            .as_ref()
            .filter(|_| supported)
            .and_then(|gpu| cache::cache_loss(game_id, &support.dir, &support.state, gpu));
        let fold = d3dscache::view(self, game_id, &support.dir, &support.state);
        let counts = match &gpu {
            Some(gpu) if supported => {
                let target = target_now(game_id, &support.state, gpu, &support.api);
                let lost = cache.is_some_and(CacheLoss::lost) || fold.damaged;
                key_counts(&support.dir, &support.state, &target, gpu.caps(), lost)
            }
            _ => KeyCounts::default(),
        };
        let status = status_of(support.verdict, &support.state, gpu.as_ref(), &support.api, cache, &counts, fold);
        Judged { support, gpu, cache, counts, status, plan_stale }
    }
}

// ------------ Did The Compile Reach The Game ------------
// On NVIDIA D3D12 the first session after a compile with 100 compiled pipelines decides, by a 20 ms median.
// On D3DSCache only a session after the pipelines went in counts, so none decides while they are still pending.
const REACH_SAMPLES: usize = 100;
const REACH_MISS_MICROS: u32 = 20_000;

// Returns the time of the complete D3D12 compile whose reach is still to be judged, or none.
fn reach_compile(state: &GameState, checks: bool) -> Option<i64> {
    let compiled = state.complete_ms.filter(|ms| *ms > 0)?;
    let judged = state.reach.is_some_and(|reach| reach.compile_ms == compiled && reach.reached);
    (checks && state.api == "dx12" && !judged).then_some(compiled)
}

// Judges from session create times whether compiled pipelines were found in the driver cache.
fn reach_verdict(sessions: &[Creates], compiled_ms: i64, warmed: &HashSet<Key>) -> Option<(bool, u32)> {
    let mut seen: HashSet<Key> = HashSet::new();
    for session in sessions.iter().filter(|s| i64::from(s.started_secs) * 1000 >= compiled_ms) {
        let mut first = HashSet::new();
        let mut times: Vec<u32> = Vec::new();
        for (key, micros) in &session.times {
            if warmed.contains(key) && !seen.contains(key) && first.insert(*key) {
                times.push(*micros);
            }
        }
        if times.len() >= REACH_SAMPLES {
            times.sort_unstable();
            let median = times[times.len() / 2];
            return Some((median < REACH_MISS_MICROS, median));
        }
        seen.extend(first);
    }
    None
}

// Tells whether this card supports checking that a compile reached the game.
fn reach_checked(app: &App) -> bool {
    app.backend().shaders.gpu().is_some_and(|g| g.caps().reach_check)
}

// Reads when the first session in the create times file started, or none if it is empty.
fn first_session_secs(path: &Path) -> Option<u32> {
    let mut first = [0u8; CREATE_RECORD];
    File::open(path).and_then(|mut file| file.read_exact(&mut first)).ok()?;
    parse_creates(&first).first().map(|session| session.started_secs)
}

// Starts a fresh create times file when a compile awaits its reach check, and removes it otherwise.
pub(super) fn offer_reach(app: &App, dir: &Path) {
    let path = dir.join(CREATES_NAME);
    match reach_compile(&status::load_state(dir), reach_checked(app)) {
        Some(compiled) if first_session_secs(&path).is_none_or(|secs| i64::from(secs) * 1000 < compiled) => {
            let _ = File::create(&path);
        }
        Some(_) => {}
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// Decides from recorded sessions whether a compile reached the game, then logs it and removes the file.
pub(super) fn judge_reach(app: &App, game_id: &str, dir: &Path) {
    let path = dir.join(CREATES_NAME);
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    if app.backend().shaders.inner.lock().active.as_ref().is_some_and(|a| a.game_id == game_id) {
        return;
    }
    let state = status::load_state(dir);
    let Some(compiled) = reach_compile(&state, reach_checked(app)) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let staged = d3dscache::compiled_on_d3dscache(&state) && state.d3dscache.since_ms.is_some();
    if staged || d3dscache::has_waiting(dir) || d3dscache::folding(game_id) {
        return;
    }
    let from = compiled.max(state.d3dscache.read_ms.unwrap_or(0));
    let warmed = status::load_warmed(&dir.join(status::WARMED_FILE), &state).map(|w| w.items);
    let Some((reached, median)) = reach_verdict(&parse_creates(&bytes), from, &warmed.unwrap_or_default()) else {
        return;
    };
    if update_state(dir, |state| state.reach = Some(Reach { compile_ms: compiled, reached })).is_ok() {
        let _ = std::fs::remove_file(&path);
    }
    let ms = f64::from(median) / 1000.0;
    match reached {
        true => log::info!("shaders: {game_id} found its compiled pipelines in the driver cache ({ms:.1} ms median)"),
        false => log::warn!(
            "shaders: {game_id} built its compiled pipelines again ({ms:.1} ms median), so the compile didn't reach \
             its driver cache"
        ),
    }
}

#[cfg(test)]
mod tests;
