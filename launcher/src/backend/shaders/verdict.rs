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

use crate::backend::library::game_profiles;
use crate::backend::now_ms;
use crate::backend::shaders::ShaderService;
use crate::backend::shaders::cache::{self, api_for, CacheLoss};
use crate::backend::shaders::d3dscache::{self, FoldView, Waits};
use crate::backend::shaders::gpu::{self, Caps, Gpu};
use crate::backend::shaders::jobs::{Kind, Source, Trigger};
use crate::backend::shaders::library::{mtime_ms, Library};
use crate::backend::shaders::plan::stamp_now;
use crate::backend::shaders::status::{
    self, background_mode, cache_size, failed_identity, game_dir, key_sections, known_driver, last_failed, load_state,
    plan_stale, same_target, shared_on, target_identity, target_now, unreached, update_state, view_keys, Background,
    GameState, Reach, Support, Unsupported, COMPLETE_UNKNOWN, CRASHED_FILE, FAILED_FILE, PLAN_FILE, WARMED_FILE,
};
use crate::backend::system::fs_util;
use crate::backend::system::host::App;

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

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::shaders::gpu::{self, Vendor};
    use crate::backend::shaders::status::{save_failed, save_keys, FailedKeys};

    use super::*;

    // ------------ Shader Verdict Tests ------------
    // Counts and status with their reasons: new pipelines, drivers and graphics APIs, damaged, lost or full caches,
    // failed and cleared games, older saved states, coverage and when to queue or ask.

    const NO_FOLD: FoldView = FoldView { damaged: false, waits: Waits::Nothing };

    fn gpu(driver: &str, version: &str) -> Gpu {
        Gpu {
            vendor: Vendor::Nvidia,
            name: "GPU".into(),
            luid: 1,
            ids: (0x10de, 0x2b85, 0),
            memory: 0,
            driver_id: driver.into(),
            driver_version: version.into(),
        }
    }

    fn compiled_on(driver: &str) -> GameState {
        GameState {
            driver: driver.into(),
            driver_label: "617.14".into(),
            exe: "Game.exe".into(),
            api: "dx11".into(),
            last_compile_ms: Some(5),
            complete_ms: Some(5),
            ..GameState::default()
        }
    }

    fn counts(items: usize, compiled: usize, pending: usize) -> KeyCounts {
        KeyCounts { items, compiled, pending, refused: Some(0), ..KeyCounts::default() }
    }

    fn status(state: &GameState, counts: &KeyCounts) -> Status {
        status_of(Ok(()), state, Some(&gpu("d", "618.02")), "dx11", None, counts, NO_FOLD)
    }

    #[test]
    fn a_compiled_game_needs_compiling_again_only_from_500_new_pipelines_or_a_hundredth_of_its_plan() {
        assert_eq!((new_minimum(0), new_minimum(2_484), new_minimum(490_695)), (500, 500, 4_906));
        let state = compiled_on("d");
        assert_eq!(status(&state, &counts(2_484, 1_985, 499)), Status::Compiled(Some(Note::NewBelow { count: 499 })));
        assert_eq!(status(&state, &counts(2_484, 1_984, 500)), Status::Stale(Stale::New { count: 500 }));
        let big = counts(490_695, 485_790, 4_905);
        assert_eq!(status(&state, &big), Status::Compiled(Some(Note::NewBelow { count: 4_905 })));
        let more = counts(490_695, 485_789, 4_906);
        assert_eq!(status(&state, &more), Status::Stale(Stale::New { count: 4_906 }));
        assert_eq!(status(&state, &counts(2_484, 2_484, 0)), Status::Compiled(None));
    }

    #[test]
    fn what_a_newer_peebify_planned_reads_as_more_it_can_compile_with_the_same_minimum() {
        let state = GameState { planned_more: true, ..compiled_on("d") };
        let grown = status(&state, &counts(2_484, 1_984, 500));
        assert_eq!(grown, Status::Stale(Stale::More { count: 500 }));
        assert_eq!((grown.code(), grown.why(), grown.wants_compile()), ("stale", Some("canCompileMore"), true));
        assert_eq!(grown.why_vars(), json!({ "count": 500 }));
        let remade = status(&state, &counts(2_484, 900, 1_584));
        assert_eq!(remade, Status::Stale(Stale::PlanChanged { count: 1_584 }), "mostly new: the plan changed");
        assert_eq!((remade.why(), remade.wants_compile()), (Some("planChanged"), true));
        let few = status(&state, &counts(2_484, 1_985, 499));
        assert_eq!(few, Status::Compiled(Some(Note::More { count: 499 })));
        assert_eq!((few.code(), few.why(), few.wants_compile()), ("compiled", Some("canCompileMore"), false));
        assert_eq!(status(&state, &counts(2_484, 2_484, 0)), Status::Compiled(None), "nothing left, nothing to say");
        let never = GameState { complete_ms: None, last_compile_ms: None, ..state.clone() };
        assert_eq!(status(&never, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled), "only a compiled game");
        let driver =
            status_of(Ok(()), &state, Some(&gpu("e", "618.02")), "dx11", None, &counts(2_484, 0, 2_484), NO_FOLD);
        assert!(matches!(driver, Status::Stale(Stale::Driver { .. })), "a new driver still comes first");
        let asked = ask_key("d", &state, &grown, 2_484);
        assert_eq!(asked, ask_key("d", &compiled_on("d"), &Status::Stale(Stale::New { count: 500 }), 2_484));
    }

    #[test]
    fn a_new_driver_comes_before_new_pipelines_and_names_both_drivers() {
        let state = compiled_on("c");
        let all = counts(2_000, 0, 2_000);
        let driver = Stale::Driver { from: "617.14".into(), to: "618.02".into() };
        assert_eq!(status(&state, &all), Status::Stale(driver));
        let unread = status_of(Ok(()), &state, Some(&gpu("", "")), "dx11", None, &counts(2_000, 2_000, 0), NO_FOLD);
        assert_eq!(unread, Status::Compiled(None), "a driver that can't be read is the saved one");
        assert_eq!(status(&state, &all).why_vars(), json!({ "from": "617.14", "to": "618.02" }));
    }

    #[test]
    fn a_new_graphics_api_needs_compiling_again() {
        let state = compiled_on("d");
        let api = status_of(Ok(()), &state, Some(&gpu("d", "618.02")), "dx12", None, &counts(40, 0, 40), NO_FOLD);
        assert_eq!(api, Status::Stale(Stale::Api { from: "dx11".into(), to: "dx12".into() }));
        assert_eq!((api.code(), api.why()), ("stale", Some("api")));
    }

    #[test]
    fn a_damaged_windows_cache_compiles_again_and_output_not_folded_in_yet_is_named() {
        let state = compiled_on("d");
        let judged =
            |fold, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", None, counts, fold);
        let damaged = judged(FoldView { damaged: true, waits: Waits::Fold }, &counts(40, 0, 40));
        assert_eq!(damaged, Status::Stale(Stale::Damaged));
        assert_eq!((damaged.code(), damaged.why(), damaged.wants_compile()), ("stale", Some("damaged"), true));
        let pending = judged(FoldView { damaged: false, waits: Waits::Fold }, &counts(40, 40, 0));
        assert_eq!(pending, Status::Compiled(Some(Note::NotReached)));
        assert_eq!((pending.code(), pending.why(), pending.wants_compile()), ("compiled", Some("notReached"), false));
        assert!(!pending.unreached(), "a background compile still runs for it");
        let api = status_of(
            Ok(()),
            &state,
            Some(&gpu("d", "")),
            "dx12",
            None,
            &counts(40, 0, 40),
            FoldView { damaged: true, waits: Waits::Nothing },
        );
        assert_eq!(api.why(), Some("api"), "only a new driver or API comes first");
        let unfinished = GameState { complete_ms: None, last_compile_ms: None, ..state.clone() };
        let ready = status_of(
            Ok(()),
            &unfinished,
            None,
            "dx11",
            None,
            &counts(40, 20, 20),
            FoldView { damaged: false, waits: Waits::Fold },
        );
        assert!(matches!(ready, Status::Ready(Ready::Unfinished { .. })), "only a compiled game waits to be reached");
    }

    #[test]
    fn a_compile_that_waits_for_the_game_to_close_or_run_once_reads_as_compiled_with_what_to_do() {
        let state = compiled_on("d");
        let judged = |waits| {
            status_of(
                Ok(()),
                &state,
                Some(&gpu("d", "")),
                "dx11",
                None,
                &counts(40, 40, 0),
                FoldView { damaged: false, waits },
            )
        };
        let exit = judged(Waits::Exit);
        assert_eq!((exit.code(), exit.why(), exit.wants_compile()), ("compiled", Some("closeFirst"), false));
        let run = judged(Waits::Run);
        assert_eq!((run.code(), run.why(), run.wants_compile()), ("compiled", Some("runOnce"), false));
        assert_eq!(judged(Waits::Nothing), Status::Compiled(None));
        assert_eq!(d3dscache::waits_of(false, false, true, "compiler"), Waits::Nothing, "nothing waits");
        assert_eq!(d3dscache::waits_of(true, false, true, ""), Waits::Exit, "staged while the game runs");
        assert_eq!(d3dscache::waits_of(false, true, true, "compiler"), Waits::Exit, "closing comes first");
        assert_eq!(d3dscache::waits_of(false, true, false, "compiler"), Waits::Run, "another driver's row");
        assert_eq!(d3dscache::waits_of(false, true, false, "ran"), Waits::Fold, "a run didn't clear it");
        assert_eq!(d3dscache::waits_of(true, true, false, "compiler"), Waits::Fold, "a new compile goes in first");
        assert_eq!(d3dscache::waits_of(true, false, false, ""), Waits::Fold);
    }

    #[test]
    fn a_driver_cache_that_lost_the_games_files_needs_compiling_again_and_one_too_small_asks_for_a_bigger_limit() {
        let state = compiled_on("d");
        let judged =
            |cache, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", cache, counts, NO_FOLD);
        assert_eq!(judged(Some(CacheLoss::Gone), &counts(40, 0, 40)), Status::Stale(Stale::CacheGone));
        assert_eq!(judged(Some(CacheLoss::PartGone), &counts(40, 0, 40)), Status::Stale(Stale::CachePartlyGone));
        let full = KeyCounts { refused: Some(30), ..counts(40, 10, 0) };
        assert_eq!(judged(Some(CacheLoss::OverLimit), &full), Status::Compiled(Some(Note::TooBig)));
        let moved =
            status_of(Ok(()), &state, Some(&gpu("e", "")), "dx11", Some(CacheLoss::Gone), &counts(40, 0, 40), NO_FOLD);
        assert!(matches!(moved, Status::Stale(Stale::Driver { .. })), "a new driver wins over a missing file");
    }

    #[test]
    fn a_full_amd_cache_stays_compiled_and_a_compile_that_missed_the_games_key_needs_compiling_again() {
        let state = GameState { api: "dx12".into(), ..compiled_on("d") };
        let judged =
            |cache, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx12", cache, counts, NO_FOLD);
        let kept = judged(Some(CacheLoss::Full), &counts(40, 40, 0));
        assert_eq!(kept, Status::Compiled(Some(Note::CacheFull)), "nothing is reset, so nothing is pending");
        assert_eq!((kept.why(), kept.wants_compile()), (Some("cacheFull"), false), "no recompile is offered");
        let missed = judged(Some(CacheLoss::Missed), &counts(40, 0, 40));
        assert_eq!(missed, Status::Stale(Stale::CacheMissed));
        assert_eq!((missed.why(), missed.wants_compile()), (Some("cacheMissed"), true));
    }

    #[test]
    fn a_game_whose_own_intel_cache_is_full_stays_compiled_with_a_note() {
        let state = GameState { api: "dx12".into(), ..compiled_on("d") };
        let full = status_of(
            Ok(()),
            &state,
            Some(&gpu("d", "")),
            "dx12",
            Some(CacheLoss::GameFull),
            &counts(40, 40, 0),
            NO_FOLD,
        );
        assert_eq!(full, Status::Compiled(Some(Note::GameCacheFull)), "nothing is reset, so nothing is pending");
        assert_eq!((full.code(), full.why(), full.wants_compile()), ("compiled", Some("gameCacheFull"), false));
    }

    #[test]
    fn a_failed_compile_comes_before_never_compiled_and_a_cleared_game_is_ready() {
        let failed = GameState { print: "p".into(), failed_at: Some("d|p".into()), ..compiled_on("d") };
        assert_eq!(status(&failed, &counts(40, 0, 0)), Status::Ready(Ready::LastFailed));
        let never = GameState { complete_ms: None, last_compile_ms: None, ..failed.clone() };
        assert_eq!(status(&never, &counts(40, 0, 40)), Status::Ready(Ready::LastFailed));
        assert!(status(&never, &counts(40, 0, 40)).failed() && !status(&never, &counts(40, 0, 40)).wants_compile());
        let cleared = GameState::default();
        assert_eq!(status(&cleared, &counts(0, 0, 0)), Status::Ready(Ready::NotPlanned));
        let empty = GameState { nothing_found: true, ..GameState::default() };
        let nothing = status(&empty, &counts(0, 0, 0));
        assert_eq!((nothing.why(), nothing.wants_compile()), (Some("nothingFound"), false), "Add all ready skips it");
        assert_eq!(status(&empty, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled), "until something is found");
        assert_eq!(status(&cleared, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled));
        let part = GameState { complete_ms: None, ..compiled_on("d") };
        let unfinished = status(&part, &counts(40, 25, 15));
        assert_eq!(unfinished, Status::Ready(Ready::Unfinished { done: 25, total: 40 }));
        assert_eq!(unfinished.why_vars(), json!({ "done": 25, "total": 40 }));
        assert!(unfinished.wants_compile());
    }

    #[test]
    fn an_older_state_counts_as_complete_after_a_timed_compile_or_with_nothing_left_but_not_after_a_stop() {
        let old: GameState =
            serde_json::from_str(r#"{"driver":"d","exe":"Game.exe","api":"dx11","lastCompileMs":5}"#).unwrap();
        assert_eq!(old.complete_ms, Some(COMPLETE_UNKNOWN));
        assert!(!complete(&old, 40), "only stopped legs on record");
        assert!(complete(&old, 0), "nothing left to compile");
        let timed: GameState =
            serde_json::from_str(r#"{"driver":"d","lastCompileMs":5,"lastCompileSecs":3.5}"#).unwrap();
        assert!(complete(&timed, 40));
        assert!(!complete(&GameState::default(), 0), "a new state is never complete");
        let fresh: GameState = serde_json::from_str(&serde_json::to_string(&GameState::default()).unwrap()).unwrap();
        assert_eq!(fresh.complete_ms, None, "a state saved now keeps its own answer");
        assert_eq!(status(&old, &counts(40, 10, 30)), Status::Ready(Ready::Unfinished { done: 10, total: 40 }));
    }

    #[test]
    fn a_game_is_partly_compiled_past_a_tenth_of_its_plan_and_that_ranks_after_too_big_and_before_new_ones() {
        let at = |items: usize, refused: Option<usize>, crashed: usize| {
            partly(&KeyCounts { items, refused, crashed, ..KeyCounts::default() })
        };
        assert_eq!(at(100, Some(10), 0), None, "exactly a tenth");
        assert_eq!(at(100, Some(11), 0), Some(Note::Partly { refused: 11, items: 100 }));
        assert_eq!(at(100, Some(6), 5), Some(Note::Partly { refused: 11, items: 100 }), "crashing items count too");
        assert_eq!(at(100, None, 50), None, "unknown counts make no claim");
        assert_eq!(at(0, Some(0), 0), None);
        let state = compiled_on("d");
        let both = KeyCounts { refused: Some(20), ..counts(100, 75, 5) };
        assert_eq!(status(&state, &both), Status::Compiled(Some(Note::Partly { refused: 20, items: 100 })));
        let judged = status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", Some(CacheLoss::OverLimit), &both, NO_FOLD);
        assert_eq!(judged, Status::Compiled(Some(Note::TooBig)));
        let mostly = KeyCounts { refused: Some(9), ..counts(1_000, 991, 0) };
        assert_eq!(status(&state, &mostly), Status::Compiled(None), "judged on the plan, not on the last top-up");
    }

    #[test]
    fn coverage_is_what_the_cache_holds_of_everything_found_and_never_100_with_anything_left() {
        assert_eq!(coverage_percent(29, 100, 0), Some(29));
        assert_eq!(coverage_percent(100, 100, 0), Some(100));
        assert_eq!(coverage_percent(100, 100, 1), Some(99), "something was left out");
        assert_eq!(coverage_percent(9_999, 10_000, 0), Some(99));
        assert_eq!(coverage_percent(50, 100, 100), Some(25));
        assert_eq!(coverage_percent(0, 0, 0), None);
        assert_eq!(coverage_percent(0, 0, 7), Some(0));
    }

    #[test]
    fn a_compile_that_missed_the_games_cache_says_so_until_a_later_complete_compile_and_nothing_compiles_it_alone() {
        let missed = |compile_ms| GameState {
            reach: Some(crate::backend::shaders::status::Reach { compile_ms, reached: false }),
            ..compiled_on("d")
        };
        let unreached = status(&missed(5), &counts(2_484, 1_000, 900));
        assert_eq!(unreached, Status::Compiled(Some(Note::Unreached)), "ahead of new pipelines");
        assert_eq!((unreached.code(), unreached.why()), ("compiled", Some("unreached")));
        assert!(!unreached.wants_compile());
        for trigger in [Trigger::Startup, Trigger::Recorded, Trigger::Updated(true), Trigger::Driver] {
            let auto = Auto::default();
            assert_eq!(
                decide(trigger, &gate(&unreached, counts(2_484, 1_000, 900), &auto)),
                Decision::Skip,
                "{trigger:?}"
            );
        }
        assert_eq!(status(&missed(4), &counts(40, 40, 0)), Status::Compiled(None), "a later complete compile ends it");
        let reached = GameState {
            reach: Some(crate::backend::shaders::status::Reach { compile_ms: 5, reached: true }),
            ..compiled_on("d")
        };
        assert_eq!(status(&reached, &counts(40, 40, 0)), Status::Compiled(None));
        let driver =
            status_of(Ok(()), &missed(5), Some(&gpu("e", "618.02")), "dx11", None, &counts(40, 0, 40), NO_FOLD);
        assert!(matches!(driver, Status::Stale(Stale::Driver { .. })), "a new driver is worth a try");
    }

    #[test]
    fn statuses_carry_codes_and_reasons_for_the_page() {
        assert_eq!(Status::Unsupported(Unsupported::NeedsRecording).code(), "needsRecording");
        assert_eq!(Status::Unsupported(Unsupported::Gpu).why(), Some("gpu"));
        assert_eq!(Status::Compiled(None).why(), None);
        let below = Status::Compiled(Some(Note::NewBelow { count: 3 }));
        assert_eq!(
            (below.code(), below.why(), below.why_vars()),
            ("compiled", Some("newBelow"), json!({ "count": 3 }))
        );
        assert!(!below.wants_compile());
        assert!(Status::Stale(Stale::CacheGone).wants_compile());
    }

    const NOW: i64 = 100 * DAY_MS;
    const KEY: &str = "d|p|s";
    const GIB: u64 = 1 << 30;

    fn gate<'a>(status: &'a Status, counts: KeyCounts, auto: &'a Auto) -> Gate<'a> {
        let room = Room::default();
        Gate { status, counts, complete_ms: Some(5), auto, key: KEY, now_ms: NOW, room, found_nothing: false }
    }

    fn new_ones(count: usize) -> Status {
        Status::Stale(Stale::New { count })
    }

    #[test]
    fn a_background_compile_needs_enough_new_for_its_trigger_and_a_game_never_compiled_runs() {
        let fresh = Auto::default();
        let below = Status::Compiled(Some(Note::NewBelow { count: 499 }));
        for trigger in [Trigger::Recorded, Trigger::Shared, Trigger::Startup, Trigger::Interrupted] {
            assert_eq!(
                decide(trigger, &gate(&below, counts(2_484, 1_985, 499), &fresh)),
                Decision::Skip,
                "{trigger:?}"
            );
            assert_eq!(decide(trigger, &gate(&new_ones(500), counts(2_484, 1_984, 500), &fresh)), Decision::Run);
        }
        for trigger in [Trigger::Updated(false), Trigger::Updated(true), Trigger::Driver] {
            assert_eq!(decide(trigger, &gate(&below, counts(2_484, 1_985, 499), &fresh)), Decision::Run, "{trigger:?}");
            assert_eq!(decide(trigger, &gate(&Status::Compiled(None), counts(80, 80, 0), &fresh)), Decision::Skip);
        }
        let never = Status::Ready(Ready::NeverCompiled);
        assert_eq!(
            decide(Trigger::Startup, &gate(&never, counts(40, 0, 40), &fresh)),
            Decision::Run,
            "a first compile"
        );
        let unplanned = Status::Ready(Ready::NotPlanned);
        assert_eq!(
            decide(Trigger::Recorded, &gate(&unplanned, counts(0, 0, 0), &fresh)),
            Decision::Run,
            "it plans too"
        );
        let refused = Status::Ready(Ready::LastFailed);
        assert_eq!(decide(Trigger::Startup, &gate(&refused, counts(40, 0, 0), &fresh)), Decision::Skip);
        assert_eq!(
            decide(Trigger::Updated(true), &gate(&refused, counts(40, 0, 0), &fresh)),
            Decision::Run,
            "new files"
        );
        assert!(wants_work(&Status::Compiled(None), true) && !wants_work(&Status::Compiled(None), false));
        assert!(!wants_work(&refused, true) && !wants_work(&Status::Compiled(Some(Note::Unreached)), true));
    }

    #[test]
    fn one_automatic_compile_a_day_unless_twenty_minimums_arrive_counted_from_nothing_after_a_complete_compile() {
        let hour_ago = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 300, key: KEY.into(), ..Auto::default() };
        let done_since = |status: &'static Status, items, pending| Gate {
            complete_ms: Some(NOW - DAY_MS / 48),
            ..gate(status, counts(items, items - pending, pending), &hour_ago)
        };
        static JUMP: Status = Status::Stale(Stale::New { count: 32_249 });
        assert_eq!(
            decide(Trigger::Shared, &done_since(&JUMP, 40_530, 32_249)),
            Decision::Run,
            "8,281 + 32,249 at once"
        );
        static FEW: Status = Status::Stale(Stale::New { count: 600 });
        assert_eq!(decide(Trigger::Shared, &done_since(&FEW, 8_881, 600)), Decision::Skip, "600 an hour later");
        let day_later = Gate { now_ms: NOW + DAY_MS, ..done_since(&FEW, 8_881, 600) };
        assert_eq!(decide(Trigger::Shared, &day_later), Decision::Run, "600 after 25 hours");
        let few = Gate { now_ms: NOW + 9 * DAY_MS, ..done_since(&FEW, 8_581, 300) };
        assert_eq!(decide(Trigger::Shared, &few), Decision::Skip, "300 never are");
        let jumped = Auto { pending: 32_249, ..hour_ago.clone() };
        let more = new_ones(37_249);
        assert_eq!(
            decide(Trigger::Shared, &gate(&more, counts(45_530, 8_281, 37_249), &jumped)),
            Decision::Skip,
            "+5,000"
        );
        let more = new_ones(42_449);
        assert_eq!(
            decide(Trigger::Shared, &gate(&more, counts(50_730, 8_281, 42_449), &jumped)),
            Decision::Run,
            "+10,200"
        );
        let mut auto = Auto::default();
        stamp(&mut auto, NOW, 900, KEY);
        assert_eq!((auto.at_ms, auto.pending, auto.tries), (Some(NOW), 900, 0), "stamped when a compile starts");
    }

    #[test]
    fn only_a_background_compile_that_begins_on_its_own_counts_as_an_automatic_one() {
        assert!(stamps_auto(Kind::Compile, Source::Background, false, false));
        assert!(!stamps_auto(Kind::Scan, Source::Background, false, false), "a background scan");
        assert!(!stamps_auto(Kind::Compile, Source::Background, true, false), "a launch took it over");
        assert!(!stamps_auto(Kind::Compile, Source::Background, false, true), "someone started the queue");
        assert!(!stamps_auto(Kind::Compile, Source::Manual, false, false));
        assert!(!stamps_auto(Kind::Compile, Source::Now, false, false));
    }

    #[test]
    fn two_automatic_compiles_that_left_as_much_pending_stop_them_until_new_items_or_a_new_identity() {
        let mut auto = Auto::default();
        stamp(&mut auto, NOW - 3 * DAY_MS, 900, KEY);
        stamp(&mut auto, NOW - 2 * DAY_MS, 900, KEY);
        assert_eq!(auto.tries, 1, "the first left 900 pending");
        let stale = new_ones(900);
        assert_eq!(decide(Trigger::Startup, &gate(&stale, counts(5_000, 4_100, 900), &auto)), Decision::Skip);
        let grown = new_ones(1_500);
        assert_eq!(
            decide(Trigger::Startup, &gate(&grown, counts(5_600, 4_100, 1_500), &auto)),
            Decision::Run,
            "new items"
        );
        let driver = Gate { key: "e|p|s", ..gate(&stale, counts(5_000, 4_100, 900), &auto) };
        assert_eq!(decide(Trigger::Startup, &driver), Decision::Run, "a new driver");
        stamp(&mut auto, NOW - DAY_MS, 400, KEY);
        assert_eq!(auto.tries, 0, "that one lowered it");
        let failed = Auto { failed_key: Some(KEY.into()), ..Auto::default() };
        assert_eq!(decide(Trigger::Updated(true), &gate(&stale, counts(5_000, 4_100, 900), &failed)), Decision::Skip);
        let rebuilt = Gate { key: "d|q|s", ..gate(&stale, counts(5_000, 4_100, 900), &failed) };
        assert_eq!(decide(Trigger::Startup, &rebuilt), Decision::Run, "a new build is tried again");
    }

    #[test]
    fn a_compile_too_big_for_the_drive_the_limit_or_after_new_rules_is_asked_about_once() {
        let fresh = Auto::default();
        let stale = new_ones(40_000);
        let room = |growth: u64, free: Option<u64>, used: u64, limit: Option<u64>| Room {
            growth: Some(growth),
            limited: None,
            free,
            used,
            limit,
            full: false,
            last_created: 8_281,
        };
        let with =
            |trigger, room| decide(trigger, &Gate { room, ..gate(&stale, counts(48_281, 8_281, 40_000), &fresh) });
        assert_eq!(with(Trigger::Shared, room(25 * GIB, Some(30 * GIB), 0, None)), Decision::Hold(Held::Disk));
        assert_eq!(with(Trigger::Shared, room(25 * GIB, Some(40 * GIB), 0, None)), Decision::Run);
        assert_eq!(
            with(Trigger::Recorded, room(15 * GIB, None, 90 * GIB, Some(100 * GIB))),
            Decision::Hold(Held::Limit)
        );
        assert_eq!(with(Trigger::Recorded, room(5 * GIB, None, 90 * GIB, Some(100 * GIB))), Decision::Run);
        let windows = Room {
            limited: Some(dxcache_share(Some(15 * GIB), 0, 40_000)),
            ..room(15 * GIB, None, 90 * GIB, Some(100 * GIB))
        };
        assert_eq!(
            with(Trigger::Recorded, windows),
            Decision::Run,
            "on 621 D3D12 pipelines go to D3DSCache, past the limit"
        );
        assert_eq!(dxcache_share(Some(10 * GIB), 4_000, 40_000), GIB, "ray tracing state objects stay in DXCache");
        assert_eq!(dxcache_share(Some(GIB), 9, 0), 0);
        let traced = Room { limited: Some(dxcache_share(Some(15 * GIB), 40_000, 40_000)), ..windows };
        assert_eq!(with(Trigger::Recorded, traced), Decision::Hold(Held::Limit));
        assert_eq!(
            with(Trigger::Shared, Room { free: Some(GIB), ..windows }),
            Decision::Hold(Held::Disk),
            "the drive counts it all"
        );
        assert_eq!(
            with(Trigger::Driver, room(GIB, None, 0, None)),
            Decision::Hold(Held::Big),
            "past twice 8,281 and 20,000"
        );
        assert_eq!(with(Trigger::Startup, Room { last_created: 30_000, ..room(GIB, None, 0, None) }), Decision::Run);
        assert_eq!(
            with(Trigger::Shared, room(GIB, None, 0, None)),
            Decision::Run,
            "shared shaders aren't held for size"
        );
        let held = Auto { held_key: Some(KEY.into()), ..Auto::default() };
        let again = Gate {
            room: room(25 * GIB, Some(30 * GIB), 0, None),
            ..gate(&stale, counts(48_281, 8_281, 40_000), &held)
        };
        assert_eq!(decide(Trigger::Shared, &again), Decision::Skip, "not asked twice");
        let full = Room { full: true, ..room(GIB, None, 0, None) };
        assert_eq!(
            with(Trigger::Shared, full),
            Decision::Hold(Held::Full),
            "no automatic compile into AMD's full cache"
        );
        assert_eq!(
            with(Trigger::Shared, Room { free: Some(0), ..full }),
            Decision::Hold(Held::Disk),
            "the drive first"
        );
    }

    #[test]
    fn a_launchs_compile_put_off_for_later_skips_the_daily_limit_and_the_size_check() {
        let stale = new_ones(40_000);
        let today = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 39_000, key: KEY.into(), ..Auto::default() };
        let big = Room { growth: Some(GIB), last_created: 8_281, ..Room::default() };
        let put_off = Gate { room: big, ..gate(&stale, counts(48_281, 8_281, 40_000), &today) };
        assert_eq!(decide(Trigger::Interrupted, &put_off), Decision::Run);
        assert_eq!(decide(Trigger::Recorded, &put_off), Decision::Skip, "a recording waits a day");
        let held = Auto { held_key: Some(KEY.into()), ..Auto::default() };
        let asked = Gate { room: big, ..gate(&stale, counts(48_281, 8_281, 40_000), &held) };
        assert_eq!(decide(Trigger::Interrupted, &asked), Decision::Run);
        assert_eq!(decide(Trigger::Startup, &Gate { auto: &Auto::default(), ..asked }), Decision::Hold(Held::Big));
        let full = Gate { room: Room { free: Some(0), ..big }, ..asked };
        assert_eq!(decide(Trigger::Interrupted, &full), Decision::Hold(Held::Disk), "a full drive still asks");
        assert_eq!(put_off_note(Put::Queued, Background::Idle), "so it is queued for when the PC is idle");
        assert_eq!(put_off_note(Put::Not, Background::Ask), "and it isn't queued on its own this time");
    }

    #[test]
    fn a_first_recording_after_an_empty_plan_compiles_the_same_day_once() {
        let never = Status::Ready(Ready::NeverCompiled);
        let empty_today = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 0, key: KEY.into(), ..Auto::default() };
        let recorded = Gate { found_nothing: true, ..gate(&never, counts(300, 0, 300), &empty_today) };
        assert_eq!(decide(Trigger::Recorded, &recorded), Decision::Run);
        assert_eq!(
            decide(Trigger::Recorded, &Gate { found_nothing: false, ..recorded }),
            Decision::Skip,
            "a day after"
        );
    }

    #[test]
    fn nothing_to_compile_waits_for_the_game_to_change_not_the_driver() {
        let (empty, fresh) = (Status::Ready(Ready::NothingFound), Auto::default());
        for trigger in [Trigger::Driver, Trigger::Startup, Trigger::Updated(false)] {
            assert_eq!(decide(trigger, &gate(&empty, counts(0, 0, 0), &fresh)), Decision::Skip, "{trigger:?}");
        }
        assert_eq!(decide(Trigger::Updated(true), &gate(&empty, counts(0, 0, 0), &fresh)), Decision::Run);
    }

    #[test]
    fn ask_mode_asks_again_only_for_a_new_driver_build_complete_compile_or_another_minimum() {
        let state = GameState { print: "p".into(), complete_ms: Some(5), ..GameState::default() };
        let key = ask_key("d", &state, &new_ones(600), 2_484);
        assert_eq!(key, ask_key("d", &state, &new_ones(900), 2_484), "still one minimum");
        assert_ne!(key, ask_key("d", &state, &new_ones(1_000), 2_484), "another minimum arrived");
        assert_ne!(key, ask_key("e", &state, &new_ones(600), 2_484));
        assert_ne!(key, ask_key("d", &GameState { print: "q".into(), ..state.clone() }, &new_ones(600), 2_484));
        assert_ne!(key, ask_key("d", &GameState { complete_ms: Some(6), ..state.clone() }, &new_ones(600), 2_484));
        assert!(should_ask(&new_ones(600), &key, None));
        assert!(!should_ask(&new_ones(600), &key, Some(&key)), "asked already");
        assert!(should_ask(&new_ones(600), &key, Some("d|p|4|new1")));
        assert!(!should_ask(&Status::Compiled(None), &key, None), "nothing to compile");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-verdict-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn keys(bytes: &[u8]) -> HashSet<Key> {
        bytes.iter().map(|b| [*b; 20]).collect()
    }

    fn saved_for(driver: &str) -> GameState {
        GameState { driver: driver.into(), exe: "Game.exe".into(), api: "dx11".into(), ..GameState::default() }
    }

    #[test]
    fn counts_are_kept_until_a_key_file_changes_and_found_again_after_one_is_written() {
        let dir = temp_dir("cache");
        let target = target_identity("d", "Game.exe", "dx11");
        let nvidia = gpu::caps(Vendor::Nvidia);
        save_keys(&dir.join(PLAN_FILE), &target, &keys(&[1, 2, 3, 4])).unwrap();
        save_keys(&dir.join(WARMED_FILE), &target, &keys(&[1])).unwrap();
        let state = saved_for("d");
        assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 3);
        let seen = COUNTED.lock().get(&dir).cloned().map(|(stamp, _)| stamp);
        assert!(seen.is_some(), "kept after the first count");
        assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 3, "reused for unchanged files");
        save_keys(&dir.join(WARMED_FILE), &target, &keys(&[1, 2, 3])).unwrap();
        assert!(COUNTED.lock().get(&dir).is_none(), "writing a key file drops what was kept");
        assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 1);
        let other = target_identity("e", "Game.exe", "dx11");
        assert_eq!(key_counts(&dir, &state, &other, nvidia, false).pending, 4, "another target is counted again");
        assert_eq!(key_counts(&dir, &state, &target, nvidia, true).compiled, 0, "a lost cache counts nothing compiled");
        std::fs::write(dir.join(PLAN_FILE), b"PEEBKEYS-broken").unwrap();
        assert_eq!(key_counts(&dir, &state, &target, nvidia, false), KeyCounts::default());
        assert!(COUNTED.lock().get(&dir).is_none(), "a plan that can't be read isn't kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_plan_item_counts_once_and_only_files_of_the_same_target_count() {
        let dir = temp_dir("walk");
        let target = target_identity("d", "Game.exe", "dx11");
        let nvidia = gpu::caps(Vendor::Nvidia);
        save_keys(&dir.join(PLAN_FILE), &target, &keys(&[1, 2, 3, 4, 5, 6])).unwrap();
        save_keys(&dir.join(WARMED_FILE), &target_identity("d", "GAME.EXE", "dx11"), &keys(&[1, 7])).unwrap();
        let (refused, unbuilt, unsupported) = (keys(&[2, 9]), keys(&[3]), keys(&[5]));
        let failed = FailedKeys { identity: failed_identity(&target), refused, unbuilt, unsupported };
        save_failed(&dir.join(FAILED_FILE), &failed).unwrap();
        save_keys(&dir.join(CRASHED_FILE), &target, &keys(&[4])).unwrap();
        let state = saved_for("d");
        let found = key_counts(&dir, &state, &target, nvidia, false);
        let want =
            KeyCounts { items: 6, compiled: 1, pending: 1, refused: Some(1), unbuilt: 1, unsupported: 1, crashed: 1 };
        assert_eq!(found, want, "NVIDIA ignores the exe name's case");
        let amd = Caps { key_case_sensitive: true, ..nvidia };
        assert_eq!(key_counts(&dir, &state, &target, amd, false).compiled, 0, "a case-sensitive key doesn't");
        let planner = FailedKeys { identity: format!("{target}|{}", u32::MAX), ..failed };
        save_failed(&dir.join(FAILED_FILE), &planner).unwrap();
        let found = key_counts(&dir, &state, &target, nvidia, false);
        assert_eq!((found.pending, found.refused, found.unbuilt), (4, None, 0), "another planner tries them again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_merge_walk_counts_the_same_as_sets_on_random_sorted_lists() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..50 {
            let mut list = |share: u64| -> Vec<Key> {
                let key = |n: u16| {
                    let mut key = [0u8; 20];
                    key[..2].copy_from_slice(&n.to_be_bytes());
                    key
                };
                (0..400u16).filter(|_| next() % 100 < share).map(key).collect()
            };
            let (plan, warmed, refused, unbuilt, crashed) = (list(60), list(40), list(10), list(5), list(5));
            let unsupported = list(5);
            let sets = [&warmed, &refused, &unsupported, &unbuilt, &crashed];
            let sets = sets.map(|keys| keys.iter().collect::<HashSet<_>>());
            let mut want = KeyCounts { items: plan.len(), refused: Some(0), ..KeyCounts::default() };
            for key in &plan {
                match sets.iter().position(|set| set.contains(key)) {
                    Some(0) => want.compiled += 1,
                    Some(1) => want.refused = want.refused.map(|n| n + 1),
                    Some(2) => want.unsupported += 1,
                    Some(3) => want.unbuilt += 1,
                    Some(_) => want.crashed += 1,
                    None => want.pending += 1,
                }
            }
            assert_eq!(walk(&plan, &warmed, [&refused, &unbuilt, &unsupported], &crashed), want);
        }
        let plan: Vec<Key> = (0..10u8).map(|n| [n; 20]).collect();
        let complete = walk(&plan, &plan[..9], [&[], &[], &plan[9..]], &[]);
        assert_eq!((complete.compiled, complete.unsupported, complete.pending), (9, 1, 0), "nothing left to compile");
        let unsorted = [[3u8; 20], [1u8; 20], [2u8; 20]];
        assert_eq!(ordered(&unsorted).as_deref(), Some(&[[1u8; 20], [2u8; 20], [3u8; 20]][..]));
        assert_eq!(ordered(&[[1u8; 20], [1u8; 20]]), None, "a key listed twice");
    }

    #[test]
    fn asked_games_are_listed_in_a_stable_order_with_the_size_of_those_held_back() {
        let asked: HashMap<String, Option<u64>> = [("zzz", None), ("bd2", Some(9)), ("hsr", None)]
            .into_iter()
            .map(|(id, held)| (id.to_string(), held))
            .collect();
        let json = ask_json(&asked);
        assert_eq!(json["gameIds"], json!(["bd2", "hsr", "zzz"]));
        assert_eq!(json["held"], json!([{ "gameId": "bd2", "bytes": 9 }]));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-reach-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn launch(started_secs: u32, keys: std::ops::Range<u8>, micros: u32) -> Creates {
        Creates { started_secs, times: keys.map(|k| ([k; 20], micros)).collect() }
    }

    fn compiled(keys: std::ops::Range<u8>) -> HashSet<Key> {
        keys.map(|k| [k; 20]).collect()
    }

    #[test]
    fn a_hundred_slow_first_creates_of_compiled_pipelines_mean_the_compile_missed_the_cache() {
        let warmed = compiled(0..200);
        assert_eq!(reach_verdict(&[launch(2_000, 0..120, 42_000)], 1_000_000, &warmed), Some((false, 42_000)));
        assert_eq!(reach_verdict(&[launch(2_000, 0..120, 5_000)], 1_000_000, &warmed), Some((true, 5_000)));
        assert_eq!(
            reach_verdict(&[launch(2_000, 0..100, 20_000)], 1_000_000, &warmed),
            Some((false, 20_000)),
            "20 ms counts"
        );
        assert_eq!(reach_verdict(&[launch(2_000, 0..99, 42_000)], 1_000_000, &warmed), None, "too few to tell");
        let mixed = Creates {
            started_secs: 2_000,
            times: (0..120).map(|k| ([k; 20], if k < 70 { 600 } else { 90_000 })).collect(),
        };
        assert_eq!(
            reach_verdict(&[mixed], 1_000_000, &warmed).map(|(reached, _)| reached),
            Some(true),
            "the median decides"
        );
        let others = launch(2_000, 200..250, 90_000);
        assert_eq!(reach_verdict(&[others], 1_000_000, &warmed), None, "pipelines the compile never made don't count");
    }

    #[test]
    fn a_launch_before_the_compile_ended_is_ignored_and_pipelines_seen_in_an_earlier_launch_do_not_count_again() {
        let warmed = compiled(0..250);
        let before = launch(999, 0..150, 90_000);
        assert_eq!(reach_verdict(&[before], 1_000_000, &warmed), None, "it started before the compile ended");
        let first = launch(2_000, 0..60, 90_000);
        let again = Creates { started_secs: 3_000, times: (0..60).chain(100..160).map(|k| ([k; 20], 1_000)).collect() };
        assert_eq!(
            reach_verdict(&[first, again], 1_000_000, &warmed),
            None,
            "the game made the first 60 itself last time"
        );
        let sessions = [launch(2_000, 0..30, 90_000), launch(3_000, 30..60, 1_000), launch(4_000, 40..160, 3_000)];
        assert_eq!(
            reach_verdict(&sessions, 1_000_000, &warmed),
            Some((true, 3_000)),
            "only the 100 not made before count"
        );
    }

    #[test]
    fn the_times_file_is_started_over_only_when_it_holds_nothing_since_the_compile() {
        use peebify_helpers::shaders::session::{create_record, session_mark};
        let dir = scratch("creates");
        let path = dir.join(CREATES_NAME);
        assert_eq!(first_session_secs(&path), None, "no file");
        std::fs::write(&path, []).unwrap();
        assert_eq!(first_session_secs(&path), None, "nothing recorded yet");
        std::fs::write(&path, [session_mark(1_700), create_record(&[1; 20], 5)].concat()).unwrap();
        assert_eq!(first_session_secs(&path), Some(1_700));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_direct3d_12_game_on_nvidia_with_a_complete_compile_not_judged_yet_is_asked() {
        let state = GameState { api: "dx12".into(), complete_ms: Some(5_000), ..GameState::default() };
        assert_eq!(reach_compile(&state, true), Some(5_000));
        assert_eq!(reach_compile(&state, false), None, "not NVIDIA");
        assert_eq!(reach_compile(&GameState { api: "dx11".into(), ..state.clone() }, true), None);
        assert_eq!(
            reach_compile(&GameState { complete_ms: Some(status::COMPLETE_UNKNOWN), ..state.clone() }, true),
            None
        );
        assert_eq!(reach_compile(&GameState { complete_ms: None, ..state.clone() }, true), None);
        let missed = GameState { reach: Some(Reach { compile_ms: 5_000, reached: false }), ..state.clone() };
        assert_eq!(
            reach_compile(&missed, true),
            Some(5_000),
            "a miss is checked again, so a later launch can clear it"
        );
        let judged = GameState { reach: Some(Reach { compile_ms: 5_000, reached: true }), ..state.clone() };
        assert_eq!(reach_compile(&judged, true), None, "a hit is final");
        let compiled_again = GameState { complete_ms: Some(9_000), ..judged };
        assert_eq!(reach_compile(&compiled_again, true), Some(9_000), "a later complete compile asks again");
    }
}
