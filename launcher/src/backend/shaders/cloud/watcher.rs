// ------------ The Watcher ------------
// Checks each installed game with shaders after start, every half hour and when something changes, one game at a time
// in its own turn: downloads first, uploads while no game runs. A game as its last quiet pass left it is skipped.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::http};
use super::super::api::{profile_api, profile_apis};
use super::super::download::{
    clear_old_parts, download, listed_index, load_saved, on_sink, sync_index, takes_layouts, Arrived, Fetched, Saved,
    Sink,
};
use super::super::index::Listed;
use super::super::service;
use super::super::status::{game_dir, game_enabled, game_path, own_share_flags, share_flags};
use super::super::upload::{game_running, upload};
use super::{
    switched_off, tell_paused, wait_after, Failure, PausedBy, Server, State, EVENT, FIRST_CHECK, MIB, SESSION_SETTLE,
};

pub(super) struct Status {
    pub(super) state: State,
    retry_at_ms: Option<i64>,
    uploading: bool,
    error: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct Counts {
    entries: u64,
    have: u64,
    mine: u64,
}

impl Counts {
    // Returns a game's shared counts, keeping what it has and sent within the listed entries.
    fn of(saved: &Saved) -> Counts {
        Counts { entries: saved.entries, have: saved.have.min(saved.entries), mine: saved.mine.min(saved.entries) }
    }
}

pub(super) struct Cloud {
    pub(super) status: Status,
    local: HashMap<String, Counts>,
    flags: Option<(bool, bool)>,
    published: Option<Value>,
    pub(super) next: Instant,
    pub(super) read_hold: Option<Instant>,
    upload_hold: Option<Instant>,
    failures: usize,
    pub(super) paused: Option<PausedBy>,
}

pub(super) static CLOUD: LazyLock<Mutex<Cloud>> = LazyLock::new(|| {
    Mutex::new(Cloud {
        status: Status { state: State::Checking, retry_at_ms: None, uploading: false, error: None },
        local: HashMap::new(),
        flags: None,
        published: None,
        next: Instant::now(),
        read_hold: None,
        upload_hold: None,
        failures: 0,
        paused: None,
    })
});
static WAKE: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static TURNS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

// Returns the lock that lets only one sync run for a game at a time.
pub(super) fn game_turn(game_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(TURNS.lock().entry(game_id.to_string()).or_default())
}

// Returns the sharing status the page shows, with the shaders held across games.
fn status_json(cloud: &Cloud) -> Value {
    let s = &cloud.status;
    json!({
        "state": s.state.as_str(),
        "retryAtMs": s.retry_at_ms,
        "have": cloud.local.values().map(|c| c.have).sum::<u64>(),
        "uploading": s.uploading,
        "error": s.error,
    })
}

// Sends the sharing status to the page, only when it changed since last sent.
fn publish(app: &App) {
    let payload = {
        let mut cloud = CLOUD.lock();
        let payload = status_json(&cloud);
        if cloud.published.as_ref() == Some(&payload) {
            return;
        }
        cloud.published = Some(payload.clone());
        payload
    };
    let _ = app.emit(EVENT, payload);
}

// Notes whether an upload is running and tells the page.
pub(in crate::backend::shaders) fn set_uploading(app: &App, uploading: bool) {
    CLOUD.lock().status.uploading = uploading;
    publish(app);
}

// Records how a pass ended, sets when the next one runs and tells the page.
fn settle(app: &App, state: State, error: Option<String>, partly: bool) {
    let at = Instant::now();
    let before = {
        let mut cloud = CLOUD.lock();
        let wait = match (state, cloud.read_hold) {
            (State::Waiting, Some(hold)) => hold.saturating_duration_since(at),
            _ => {
                let (ms, failures) = wait_after(state, partly, cloud.failures);
                cloud.failures = failures;
                Duration::from_millis(ms as u64)
            }
        };
        cloud.next = at + wait;
        if state != State::Paused {
            cloud.paused = None;
        }
        let status = &mut cloud.status;
        let before = status.state;
        status.state = state;
        status.retry_at_ms = Some(crate::backend::now_ms() + wait.as_millis() as i64);
        status.error = error.filter(|_| state == State::Error);
        status.uploading = false;
        before
    };
    if before != state {
        log::info!("shaders: shared shaders are now {}", state.as_str());
    }
    publish(app);
}

// Loads every game's saved sharing counts at start and sets the first status.
async fn init(app: &App) {
    let dirs: Vec<(String, PathBuf)> =
        game_profiles::shader_game_ids().map(|id| (id.to_string(), game_dir(app, id))).collect();
    let found = host::spawn_blocking(move || {
        dirs.into_iter()
            .map(|(id, dir)| {
                clear_old_parts(&dir);
                let saved = load_saved(&dir);
                (id, Counts::of(&saved), saved)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let (flags, own) = (share_flags(app), own_share_flags(app));
    {
        let mut cloud = CLOUD.lock();
        for (id, count, _) in &found {
            cloud.local.insert(id.clone(), *count);
        }
        let status = &mut cloud.status;
        status.retry_at_ms = Some(crate::backend::now_ms() + FIRST_CHECK.as_millis() as i64);
        status.state = if !flags.0 && !flags.1 {
            switched_off(own)
        } else if found.iter().any(|f| f.2.synced_at_ms.is_some()) {
            State::Synced
        } else {
            State::Checking
        };
        cloud.flags = Some(flags);
    }
    if CLOUD.lock().status.state == State::Paused {
        tell_paused(PausedBy::Policy);
    }
    publish(app);
}

// Returns the installed version of a game, or nothing when it isn't installed or can't be read.
pub(in crate::backend::shaders) fn game_version(app: &App, game_id: &str) -> Option<String> {
    let path = game_path(app, game_id)?;
    crate::backend::library::game_manager::local_game_version_for(game_profiles::profile(game_id), &path)
}

// Trims a game's shared pack to what is still listed, unless a compile is running for it.
async fn trim_shared(
    app: &App,
    game_id: &str,
    sink: &Arc<Mutex<Sink>>,
    index: &Arc<[Listed]>,
    version: Option<String>,
    apis: Vec<String>,
) -> bool {
    if !service(app).job_json(game_id).is_null() {
        return false;
    }
    let index = Arc::clone(index);
    let trim = move |s: &mut Sink| {
        let apis: Vec<&str> = apis.iter().map(String::as_str).collect();
        s.compact(&index, version.as_deref(), &apis)
    };
    match on_sink(sink, trim).await {
        Ok(Ok(Some(t))) => {
            log::info!(
                "shaders: {game_id}: shared.pack trimmed from {} to {} MiB ({} no longer listed, {} older versions, {} damaged)",
                t.before / MIB,
                t.after / MIB,
                t.unlisted,
                t.older,
                t.damaged
            );
            true
        }
        Ok(Ok(None)) => true,
        Ok(Err(e)) => {
            log::warn!("shaders: {game_id}: shared.pack could not be trimmed: {e}");
            false
        }
        Err(failure) => {
            log::warn!("shaders: {game_id}: shared.pack could not be trimmed: {failure:?}");
            false
        }
    }
}

// Tells whether the server's asked wait has passed, so a request may go out.
pub(super) fn should_request(now: Instant, hold: Option<Instant>) -> bool {
    hold.is_none_or(|until| now >= until)
}

// Tells whether an upload failure ends the whole pass rather than just this game's upload.
pub(super) fn upload_ends_pass(failure: &Failure) -> bool {
    !matches!(failure, Failure::Throttled(_) | Failure::Error(_))
}

// Tells whether a game's upload may follow how its download went.
pub(super) fn upload_after(download: &Result<Fetched, Failure>) -> bool {
    matches!(download, Ok(_) | Err(Failure::Error(_)))
}

// Holds uploads for as long as the server asked, letting downloads go on.
fn throttle_uploads(game_id: &str, wait: Duration) {
    CLOUD.lock().upload_hold = Some(Instant::now() + wait);
    log::info!(
        "shaders: {game_id}: peebify.net asked Peebify to wait {} min before sending more; downloads go on",
        wait.as_secs().div_ceil(60)
    );
}

// Tells whether uploads are still held by the server's asked wait.
fn uploads_throttled() -> bool {
    CLOUD.lock().upload_hold.is_some_and(|until| Instant::now() < until)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Caller {
    Watcher,
    Compile,
}

// Logs shared shaders that arrived and passes them on when the watcher fetched them.
pub(super) fn announce(caller: Caller, game_id: &str, arrived: Arrived, hook: impl FnOnce(Arrived)) -> Arrived {
    if arrived.entries > 0 {
        log::info!("shaders: {game_id}: received {} shared shaders", arrived.entries);
        if caller == Caller::Watcher {
            hook(arrived);
        }
    }
    arrived
}

// Downloads and uploads one game's shared shaders in its own turn, skipping it when nothing changed.
pub(super) async fn sync_game(
    app: &App,
    game_id: &str,
    (upload_on, download_on): (bool, bool),
    caller: Caller,
) -> Result<Arrived, Failure> {
    let turn = game_turn(game_id).lock_owned().await;
    let dir = game_dir(app, game_id);
    let server = Server::new(game_id);
    let (handle, id) = (app.clone(), game_id.to_string());
    let version = host::spawn_blocking(move || game_version(&handle, &id)).await.ok().flatten();
    let (folder, layouts) = (dir.clone(), takes_layouts(app.backend().shaders.gpu().map(|g| g.caps())));
    let made = move || {
        let mut sink = Sink::new(&folder, Some(turn));
        sink.layouts = layouts;
        sink
    };
    let sink = host::spawn_blocking(made).await.map_err(|e| Failure::Error(e.to_string()))?;
    let sink = Arc::new(Mutex::new(sink));
    let fresh = sync_index(&server, &sink).await?;
    let profile = game_profiles::profile(game_id);
    let api = profile_api(app, game_id, profile);
    let setup = ((upload_on, download_on), version.clone(), api.clone());
    let first = setup.clone();
    let skipped = on_sink(&sink, move |s| {
        let idle = s.idle(fresh, &s.stamp(first.0, first.1, first.2));
        if idle {
            s.touch(crate::backend::now_ms());
        }
        idle.then(|| Counts::of(&s.saved))
    })
    .await?;
    if let Some(counts) = skipped {
        log::debug!("shaders: {game_id}: nothing changed since the last pass, so sharing skips it");
        CLOUD.lock().local.insert(game_id.to_string(), counts);
        publish(app);
        return Ok(Arrived::default());
    }
    let index = listed_index(&server, &sink).await?;
    on_sink(&sink, Sink::scan_packs).await?;
    let apis = profile_apis(profile, &api);
    let trimmed = !download_on || trim_shared(app, game_id, &sink, &index, version.clone(), apis).await;
    let held = download_on && !service(app).job_json(game_id).is_null() && sink.lock().cut();
    if held {
        log::info!(
            "shaders: {game_id}: shared.pack ends in a cut record that can't be trimmed while a compile reads it, so \
             its download waits for the next pass"
        );
    }
    let result = match download_on && !held {
        true => download(app, &server, &sink, &index, version.as_deref(), &api).await,
        false => Ok(Fetched { finished: !held, chosen: 0 }),
    };
    let arrived = on_sink(&sink, |s| s.arrival()).await?;
    let arrived = announce(caller, game_id, arrived, |a| service(app).shared_arrived(game_id, a));
    let mut stopped = matches!(result, Ok(fetched) if !fetched.finished);
    let send = upload_on && caller == Caller::Watcher;
    let (mut sent_error, mut ended, mut sent_nothing) = (None, None, !upload_on);
    let unmarked = super::super::recorder::unmarked(game_id);
    if send && unmarked {
        log::info!("shaders: {game_id}: a recorded session couldn't be marked, so nothing is sent until Peebify starts again");
    }
    let full = sink.lock().saved.uploads_held(crate::backend::now_ms());
    if send && full {
        log::debug!("shaders: {game_id}: the shared database was full, so nothing is sent until a day has passed");
    }
    if send && upload_after(&result) && !unmarked && !uploads_throttled() && !full && !game_running(app) {
        match upload(app, &server, &sink, &dir, &index, version.as_deref()).await {
            Ok(sent) => {
                stopped |= sent.stopped;
                sent_nothing = sent.chosen == 0;
                if sent.accepted + sent.duplicates + sent.rejected > 0 {
                    log::info!(
                        "shaders: {game_id}: sent {} new shared shaders ({} were already there, {} turned away)",
                        sent.accepted,
                        sent.duplicates,
                        sent.rejected
                    );
                }
            }
            Err(failure) if upload_ends_pass(&failure) => ended = Some(failure),
            Err(Failure::Throttled(wait)) => throttle_uploads(game_id, wait),
            Err(failure) => sent_error = Some(failure),
        }
    }
    let ok = !stopped && result.is_ok() && sent_error.is_none() && ended.is_none();
    let quiet = ok && trimmed && sent_nothing && matches!(result, Ok(fetched) if fetched.chosen == 0);
    let settled = Arc::clone(&index);
    let counts = on_sink(&sink, move |s| {
        let stamp = quiet.then(|| s.stamp(setup.0, setup.1, setup.2));
        s.settle(&settled, crate::backend::now_ms(), ok, stamp);
        Counts::of(&s.saved)
    })
    .await?;
    CLOUD.lock().local.insert(game_id.to_string(), counts);
    publish(app);
    result?;
    ended.or(sent_error).map_or(Ok(arrived), Err)
}

// Returns which installed games a pass syncs, and whether each uploads and downloads.
pub(super) fn sync_plan<'a>(
    installed: &[&'a str],
    (upload, download): (bool, bool),
    enabled: impl Fn(&str) -> bool,
) -> Vec<(&'a str, bool, bool)> {
    installed
        .iter()
        .filter_map(|id| {
            let download = download && enabled(id);
            (upload || download).then_some((*id, upload, download))
        })
        .collect()
}

// Logs a failure that ends a pass, holds requests when asked to, and settles the status.
pub(super) fn settle_failure(app: &App, failure: Failure) {
    match &failure {
        Failure::Offline(why) => {
            log::info!("shaders: peebify.net can't be reached right now ({why}); the saved shared shaders keep working")
        }
        Failure::Throttled(wait) => {
            let minutes = wait.as_secs().div_ceil(60);
            log::info!("shaders: peebify.net asked Peebify to wait {minutes} min before checking again");
            CLOUD.lock().read_hold = Some(Instant::now() + *wait);
        }
        Failure::Off => tell_paused(PausedBy::Server),
        _ => {}
    }
    settle(app, failure.state(), None, false);
}

// Runs one sharing pass over every installed game, then settles the status it ended with.
async fn pass(app: &App) {
    let (upload, download) = share_flags(app);
    CLOUD.lock().flags = Some((upload, download));
    if !upload && !download {
        let state = switched_off(own_share_flags(app));
        if state == State::Paused {
            tell_paused(PausedBy::Policy);
        }
        settle(app, state, None, false);
        return;
    }
    if !http::is_online_cached() {
        settle(app, State::Offline, None, false);
        return;
    }
    let hold = CLOUD.lock().read_hold;
    if !should_request(Instant::now(), hold) {
        settle(app, State::Waiting, None, false);
        return;
    }
    CLOUD.lock().status.state = State::Checking;
    publish(app);
    let installed: Vec<&'static str> = {
        let service = service(app);
        game_profiles::shader_game_ids().filter(|id| service.installed(id)).collect()
    };
    let (mut error, mut reached, mut synced, mut missing) = (None, false, false, false);
    let wants = |id: &str| game_enabled(app, id);
    for (id, upload, download) in sync_plan(&installed, (upload, download), wants) {
        match sync_game(app, id, (upload, download), Caller::Watcher).await {
            Ok(_) => (reached, synced) = (true, true),
            Err(Failure::Error(e)) => {
                log::warn!("shaders: sharing for {id} failed: {e}");
                reached = true;
                error = Some(e);
            }
            Err(Failure::Unavailable) => {
                log::info!("shaders: peebify.net does not share shaders for {id} yet");
                missing = true;
            }
            Err(failure) => {
                settle_failure(app, failure);
                return;
            }
        }
    }
    match error {
        Some(e) => settle(app, State::Error, Some(e), synced),
        None if missing && !reached => settle(app, State::Unavailable, None, false),
        None => settle(app, State::Synced, None, false),
    }
}

// Tells whether the watcher should run early, after a sharing switch changed or coming back online.
pub(super) fn should_wake(
    known: Option<(bool, bool)>,
    flags: (bool, bool),
    offline: bool,
    was_online: bool,
    online: bool,
) -> bool {
    known.is_some_and(|known| known != flags) || (offline && online && !was_online)
}

// Waits until the next pass is due or something wakes the watcher, at least one second.
async fn wait_for_next() {
    let soonest = Instant::now() + Duration::from_secs(1);
    loop {
        let left = CLOUD.lock().next.max(soonest).saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if tokio::time::timeout(left, WAKE.notified()).await.is_ok() {
            CLOUD.lock().failures = 0;
            return;
        }
    }
}

// Wakes the watcher when the machine came back online after being offline.
pub(in crate::backend) fn online_again(app: &App) {
    if app.try_backend().is_none() {
        return;
    }
    let flags = share_flags(app);
    let (known, offline) = {
        let cloud = CLOUD.lock();
        (cloud.flags, cloud.status.state == State::Offline)
    };
    if should_wake(known, flags, offline, false, true) {
        WAKE.notify_one();
    }
}

// Starts the watcher, which loads the saved counts and runs a pass every so often.
pub(in crate::backend::shaders) fn start(app: App) {
    host::spawn(async move {
        while app.try_backend().is_none() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        init(&app).await;
        let _ = tokio::time::timeout(FIRST_CHECK, WAKE.notified()).await;
        loop {
            pass(&app).await;
            wait_for_next().await;
        }
    });
}

// Returns the sharing status the page shows.
pub(in crate::backend::shaders) fn status() -> Value {
    status_json(&CLOUD.lock())
}

// Returns a game's shared counts for the page, or null before its first check.
pub(in crate::backend::shaders) fn game_json(dir: &Path) -> Value {
    let saved = load_saved(dir);
    if saved.checked_at_ms.is_none() {
        return Value::Null;
    }
    let counts = Counts::of(&saved);
    json!({ "entries": counts.entries, "have": counts.have, "mine": counts.mine, "foreign": saved.foreign })
}

// Wakes the watcher when the sharing switches changed.
pub(in crate::backend::shaders) fn settings_changed(app: &App) {
    let flags = share_flags(app);
    let changed = {
        let mut cloud = CLOUD.lock();
        let changed = cloud.flags.is_some_and(|known| known != flags);
        if changed {
            cloud.flags = Some(flags);
        }
        changed
    };
    if changed {
        WAKE.notify_one();
    }
}

// Wakes the watcher a few seconds after a game session ends.
pub(in crate::backend::shaders) fn after_session() {
    host::spawn(async {
        tokio::time::sleep(SESSION_SETTLE).await;
        WAKE.notify_one();
    });
}

// Wakes the watcher for a pass right away.
pub async fn sync_now() -> Result<Value, String> {
    WAKE.notify_one();
    Ok(crate::backend::ok_response())
}
