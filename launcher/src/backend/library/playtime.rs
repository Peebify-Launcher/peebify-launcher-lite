// ------------ Playtime Tracker ------------
// Counts how long each game has been open and saves it as sessions, with a checkpoint so a crash does not lose them.
// Also builds the totals and session history the playtime page shows. Sessions under 30 seconds are ignored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::system::host::App;
use super::game_profiles;

pub(crate) const MAX_SESSIONS: usize = 1000;
const MIN_SESSION_MS: i64 = 30_000;
const RECENT_SESSIONS: usize = 400;
const TICK_CAP_MS: i64 = 30_000;
const CHECKPOINT_INTERVAL_MS: i64 = 60_000;
const OPEN_SESSIONS_FILE: &str = "active-sessions.json";

// Tells whether a session lasted long enough to be recorded.
fn counts_as_session(duration_ms: i64) -> bool {
    duration_ms >= MIN_SESSION_MS
}

// Returns today's local date as a day key.
fn current_date_key() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

// Returns the local date the given number of days ago as a day key.
fn days_ago_key(days: i64) -> String {
    let today = chrono::Local::now().date_naive();
    today
        .checked_sub_days(chrono::Days::new(days.max(0) as u64))
        .unwrap_or(today)
        .format("%Y-%m-%d")
        .to_string()
}

// Returns the local date of a timestamp as a day key, or nothing when it has no local time.
pub(super) fn local_day_key(ms: i64) -> Option<String> {
    use chrono::TimeZone;
    match chrono::Local.timestamp_millis_opt(ms) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            Some(dt.format("%Y-%m-%d").to_string())
        }
        chrono::LocalResult::None => None,
    }
}

pub(super) struct ProcessIdentity {
    pub(super) image: String,
    pub(super) created_ms: i64,
}

pub(super) struct ActiveSession {
    pub(super) start_ms: i64,
    pub(super) game_id: String,
    pub(super) proc_name: String,
    pub(super) pid: Option<u32>,
    pub(super) created_ms: Option<i64>,
    active_ms: i64,
    last_tick_ms: i64,
    days: BTreeMap<String, i64>,
}

impl ActiveSession {
    // Starts a new open session for a game with no time counted yet.
    fn new(game_id: String, proc_name: String, start_ms: i64) -> Self {
        Self {
            start_ms,
            game_id,
            proc_name,
            pid: None,
            created_ms: None,
            active_ms: 0,
            last_tick_ms: start_ms,
            days: BTreeMap::new(),
        }
    }

    // Returns the process to resume tracking after a restart, only when it is provably the same game run.
    pub(super) fn resumable_pid(
        &self,
        by_name: Option<u32>,
        identify: impl Fn(u32) -> Option<ProcessIdentity>,
    ) -> Option<u32> {
        let same_image = |id: &ProcessIdentity| id.image.eq_ignore_ascii_case(&self.proc_name);
        let ran_then = |id: &ProcessIdentity| id.created_ms <= self.last_tick_ms;
        match (self.pid, self.created_ms) {
            (Some(pid), Some(created_ms)) => identify(pid)
                .filter(|id| same_image(id) && id.created_ms == created_ms)
                .map(|_| pid),
            (Some(pid), None) => match identify(pid) {
                Some(id) => (same_image(&id) && ran_then(&id)).then_some(pid),
                None => (by_name == Some(pid)).then_some(pid),
            },
            (None, _) => {
                let pid = by_name?;
                identify(pid)
                    .filter(|id| same_image(id) && ran_then(id))
                    .map(|_| pid)
            }
        }
    }

    // Adds the time since the last tick to the session and its day, capped so sleeps do not count.
    fn advance(&mut self, now_ms: i64, day: &str) {
        let delta = (now_ms - self.last_tick_ms).clamp(0, TICK_CAP_MS);
        self.last_tick_ms = now_ms;
        if delta == 0 {
            return;
        }
        self.active_ms += delta;
        *self.days.entry(day.to_string()).or_insert(0) += delta;
    }

    // Adds the time up to now to the session.
    fn advance_to_now(&mut self) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let day = local_day_key(now_ms).unwrap_or_else(current_date_key);
        self.advance(now_ms, &day);
    }

    // Turns the open session into the form saved in the checkpoint file.
    fn to_json(&self) -> Value {
        let mut value = json!({
            "gameId": self.game_id,
            "procName": self.proc_name,
            "startMs": self.start_ms,
            "activeMs": self.active_ms,
            "lastSeenMs": self.last_tick_ms,
            "days": self.days,
        });
        if let Some(pid) = self.pid {
            value["pid"] = json!(pid);
        }
        if let Some(created_ms) = self.created_ms {
            value["createdMs"] = json!(created_ms);
        }
        value
    }

    // Reads an open session back from the checkpoint file, or nothing when the entry is unusable.
    fn from_json(v: &Value) -> Option<Self> {
        let game_id = v.get("gameId")?.as_str()?.to_string();
        let start_ms = v.get("startMs")?.as_i64().filter(|ms| *ms > 0)?;
        if game_id.is_empty() || game_id.contains('.') {
            return None;
        }
        let days = v
            .get("days")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(day, ms)| Some((day.clone(), ms.as_i64()?.max(0))))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            start_ms,
            proc_name: v
                .get("procName")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            pid: v
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid != 0),
            created_ms: v
                .get("createdMs")
                .and_then(Value::as_i64)
                .filter(|ms| *ms > 0),
            active_ms: v.get("activeMs").and_then(Value::as_i64).unwrap_or(0).max(0),
            last_tick_ms: v
                .get("lastSeenMs")
                .and_then(Value::as_i64)
                .unwrap_or(start_ms),
            days,
            game_id,
        })
    }
}

// Adds a finished session to a game's playtime totals and history, or nothing when it is already there.
fn record_session(
    playtime: &mut serde_json::Map<String, Value>,
    session: &ActiveSession,
    end_ms: i64,
) -> Option<f64> {
    let num = |v: Option<&Value>| v.and_then(Value::as_f64).unwrap_or(0.0);
    let duration_ms = session.active_ms.max(0);
    let mut sessions = playtime
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if sessions
        .iter()
        .any(|s| s.get("startTime").and_then(Value::as_i64) == Some(session.start_ms))
    {
        return None;
    }

    let new_total = num(playtime.get("totalPlaytime")) + duration_ms as f64;
    let mut daily = playtime
        .get("dailyPlaytime")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (day, ms) in session.days.iter().filter(|(_, ms)| **ms > 0) {
        let day_total = num(daily.get(day)) + *ms as f64;
        daily.insert(day.clone(), json!(day_total));
    }
    let new_session_count = num(playtime.get("sessionCount")) + 1.0;

    let mut row = json!({
        "gameId": session.game_id,
        "startTime": session.start_ms,
        "endTime": end_ms.max(session.start_ms + duration_ms),
        "duration": duration_ms,
    });
    if session.days.len() > 1 {
        row["days"] = json!(session.days);
    }
    sessions.push(row);
    if sessions.len() > MAX_SESSIONS {
        let excess = sessions.len() - MAX_SESSIONS;
        sessions.drain(0..excess);
    }

    playtime.insert("totalPlaytime".to_string(), json!(new_total));
    playtime.insert("dailyPlaytime".to_string(), Value::Object(daily));
    playtime.insert(
        "mostRecentSession".to_string(),
        json!({ "startTime": session.start_ms, "duration": duration_ms }),
    );
    playtime.insert("sessionCount".to_string(), json!(new_session_count));
    playtime.insert("sessions".to_string(), Value::Array(sessions));
    Some(new_total)
}

struct LiveSession {
    game_id: String,
    start_ms: i64,
    active_ms: i64,
    last_ms: i64,
    days: BTreeMap<String, i64>,
}

pub struct PlaytimeTracker {
    sessions: Mutex<HashMap<String, ActiveSession>>,
    store: Option<PathBuf>,
    store_lock: Mutex<()>,
    last_checkpoint_ms: AtomicI64,
}

impl PlaytimeTracker {
    // Creates the tracker with no open sessions and its checkpoint file in the user data folder.
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            store: crate::backend::user_data_dir_before_setup()
                .map(|dir| dir.join(OPEN_SESSIONS_FILE)),
            store_lock: Mutex::new(()),
            last_checkpoint_ms: AtomicI64::new(0),
        }
    }

    // Opens a session for a game that has just started and saves a checkpoint.
    pub fn start_tracking(&self, game_id: &str, proc_name: &str) {
        let start_ms = chrono::Utc::now().timestamp_millis();
        log::info!("Playtime tracking started for {game_id}");
        self.sessions.lock().insert(
            game_id.to_string(),
            ActiveSession::new(game_id.to_string(), proc_name.to_string(), start_ms),
        );
        self.checkpoint();
    }

    // Records which process an open session belongs to, saving a checkpoint only when it changed.
    pub(super) fn set_process(&self, game_id: &str, pid: u32, created_ms: Option<i64>) {
        {
            let mut sessions = self.sessions.lock();
            let Some(session) = sessions.get_mut(game_id) else {
                return;
            };
            if session.pid == Some(pid) && session.created_ms == created_ms {
                return;
            }
            session.pid = Some(pid);
            session.created_ms = created_ms;
        }
        self.checkpoint();
    }

    // Counts time for every open session except the held ones and checkpoints once a minute.
    pub fn tick_holding(&self, held: &[String]) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        {
            let mut sessions = self.sessions.lock();
            if sessions.is_empty() {
                return;
            }
            let day = local_day_key(now_ms).unwrap_or_else(current_date_key);
            for (game_id, session) in sessions.iter_mut() {
                if !held.contains(game_id) {
                    session.advance(now_ms, &day);
                }
            }
        }
        let last = self.last_checkpoint_ms.load(Ordering::SeqCst);
        if now_ms < last || now_ms - last >= CHECKPOINT_INTERVAL_MS {
            self.checkpoint();
        }
    }

    // Ends a game's session at the given time and saves it, giving back its active time.
    pub fn stop_tracking_at(
        &self,
        app: &App,
        game_id: &str,
        ended_ms: i64,
    ) -> Option<i64> {
        let mut session = self.sessions.lock().remove(game_id)?;
        let end_ms = ended_ms.min(chrono::Utc::now().timestamp_millis());
        let day = local_day_key(end_ms).unwrap_or_else(current_date_key);
        session.advance(end_ms, &day);
        log::info!(
            "Playtime session ended ({game_id}). Active duration: {}s",
            session.active_ms / 1000
        );
        Self::save_session_data(app, &session, end_ms);
        self.checkpoint();
        Some(session.active_ms)
    }

    // Returns copies of the open sessions long enough to count, for the playtime page.
    fn live_sessions(&self) -> Vec<LiveSession> {
        self.sessions
            .lock()
            .values()
            .filter(|s| counts_as_session(s.active_ms))
            .map(|s| LiveSession {
                game_id: s.game_id.clone(),
                start_ms: s.start_ms,
                active_ms: s.active_ms,
                last_ms: s.last_tick_ms.max(s.start_ms),
                days: s.days.clone(),
            })
            .collect()
    }

    // Ends and saves every open session, used when the launcher exits.
    pub fn flush_all(&self, app: &App) {
        let drained: Vec<ActiveSession> = self.sessions.lock().drain().map(|(_, s)| s).collect();
        if drained.is_empty() {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        for mut session in drained {
            session.advance_to_now();
            log::info!(
                "Playtime session for {} saved on exit. Active duration: {}s",
                session.game_id,
                session.active_ms / 1000
            );
            Self::save_session_data(app, &session, now_ms);
        }
        self.checkpoint();
    }

    // Reads the sessions the last run left open, or none when there is no checkpoint file.
    pub(super) fn take_leftovers(&self) -> Vec<ActiveSession> {
        let Some(path) = self.store.as_ref() else {
            return Vec::new();
        };
        let _guard = self.store_lock.lock();
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                log::warn!("Could not read open playtime sessions: {e}");
                return Vec::new();
            }
        };
        serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(ActiveSession::from_json)
            .collect()
    }

    // Takes over a session left by the last run whose game is still running.
    pub(super) fn adopt(&self, mut session: ActiveSession) {
        session.last_tick_ms = chrono::Utc::now().timestamp_millis();
        log::info!(
            "Playtime session for {} resumed after a restart ({}s so far)",
            session.game_id,
            session.active_ms / 1000
        );
        self.sessions
            .lock()
            .entry(session.game_id.clone())
            .or_insert(session);
    }

    // Saves a session left by the last run, ending it at its last checkpoint.
    pub(super) fn close_leftover(&self, app: &App, session: &ActiveSession) {
        log::info!(
            "Playtime session for {} was left open by the last run. Closing it at its last checkpoint ({}s).",
            session.game_id,
            session.active_ms / 1000
        );
        Self::save_session_data(app, session, session.last_tick_ms);
    }

    // Writes the open sessions to the checkpoint file, removing it when none are open.
    pub fn checkpoint(&self) {
        let Some(path) = self.store.as_ref() else {
            return;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.last_checkpoint_ms.store(now_ms, Ordering::SeqCst);
        let open: Vec<Value> = self
            .sessions
            .lock()
            .values()
            .map(ActiveSession::to_json)
            .collect();
        let _guard = self.store_lock.lock();
        if open.is_empty() {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => log::warn!("Could not clear open playtime sessions: {e}"),
            }
            return;
        }
        let tmp = path.with_extension("json.tmp");
        let written = std::fs::write(&tmp, Value::Array(open).to_string())
            .map_err(|e| e.to_string())
            .and_then(|()| crate::backend::system::fs_util::finalize_replace(&tmp, path));
        if let Err(e) = written {
            log::warn!("Could not save open playtime sessions: {e}");
        }
    }

    // Adds a finished session to the game's saved playtime, skipping short or already recorded ones.
    fn save_session_data(app: &App, session: &ActiveSession, end_ms: i64) {
        let config = app.backend().config.clone();
        let game_id = &session.game_id;
        if !counts_as_session(session.active_ms) {
            log::info!(
                "Playtime session for {game_id} not recorded: {}s is under the {}s minimum.",
                session.active_ms / 1000,
                MIN_SESSION_MS / 1000
            );
            return;
        }

        let mut new_total = None;
        config.update(&format!("games.{game_id}.playtime"), |prev| {
            let mut playtime = prev.as_object().cloned().unwrap_or_default();
            new_total = record_session(&mut playtime, session, end_ms);
            if new_total.is_none() {
                return false;
            }
            *prev = Value::Object(playtime);
            true
        });
        let Some(new_total) = new_total else {
            log::info!(
                "Playtime session for {game_id} started at {} is already recorded.",
                session.start_ms
            );
            return;
        };
        config.flush();
        log::info!(
            "Saved session ({game_id}). New total playtime: {} minutes.",
            (new_total / 1000.0 / 60.0).round()
        );
    }
}

// Formats a timestamp as UTC ISO text, or nothing when it is out of range.
fn iso_utc(ms: i64) -> Option<String> {
    use chrono::TimeZone;
    match chrono::Utc.timestamp_millis_opt(ms) {
        chrono::LocalResult::Single(dt) => {
            Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        }
        _ => None,
    }
}

struct GameTotals {
    total_minutes: f64,
    sessions: f64,
    last_played_ms: Option<i64>,
}

// Tells whether a session with this start time is already in the game's saved history.
fn is_recorded(games_cfg: &Value, game_id: &str, start: i64) -> bool {
    games_cfg
        .get(game_id)
        .and_then(|g| g.get("playtime"))
        .and_then(|p| p.get("sessions"))
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter()
                .any(|s| s.get("startTime").and_then(Value::as_i64) == Some(start))
        })
}

// Returns a session's end time, using its start and length when the saved end is missing or wrong.
fn session_end(row: &Value, start: i64, duration_ms: f64) -> i64 {
    row.get("endTime")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v as i64)
        .filter(|end| *end >= start)
        .unwrap_or(start + duration_ms.max(0.0) as i64)
}

// Adds up each game's minutes, sessions and last play, plus daily minutes, counting running games.
fn collect(
    games_cfg: &Value,
    live: &[LiveSession],
) -> (
    HashMap<String, GameTotals>,
    HashMap<String, HashMap<String, f64>>,
) {
    let mut games: HashMap<String, GameTotals> = HashMap::new();
    let mut daily: HashMap<String, HashMap<String, f64>> = HashMap::new();

    let mut ids: Vec<&str> = games_cfg
        .as_object()
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    for session in live {
        if !ids.contains(&session.game_id.as_str()) {
            ids.push(&session.game_id);
        }
    }
    for id in ids {
        let pt = games_cfg
            .get(id)
            .and_then(|g| g.get("playtime"))
            .unwrap_or(&Value::Null);
        let open: Vec<&LiveSession> = live.iter().filter(|s| s.game_id == id).collect();
        let total = pt
            .get("totalPlaytime")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            + open.iter().map(|s| s.active_ms as f64).sum::<f64>();
        let sessions = pt
            .get("sessionCount")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            + open.len() as f64;
        let last = pt.get("mostRecentSession").and_then(|s| {
            let start = s.get("startTime").and_then(Value::as_i64)?;
            let duration = s.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            Some(session_end(s, start, duration))
        });
        games.insert(
            id.to_string(),
            GameTotals {
                total_minutes: (total / 60000.0).round(),
                sessions,
                last_played_ms: last,
            },
        );
        let mut day_ms: HashMap<&str, f64> = HashMap::new();
        if let Some(day_map) = pt.get("dailyPlaytime").and_then(|v| v.as_object()) {
            for (date, ms) in day_map {
                *day_ms.entry(date).or_insert(0.0) += ms.as_f64().unwrap_or(0.0);
            }
        }
        for session in &open {
            for (date, ms) in &session.days {
                *day_ms.entry(date).or_insert(0.0) += *ms as f64;
            }
        }
        for (date, ms) in day_ms {
            daily
                .entry(date.to_string())
                .or_default()
                .insert(id.to_string(), (ms / 60000.0).round());
        }
    }

    (games, daily)
}

struct SessionRow {
    start: i64,
    end: i64,
    game_id: String,
    minutes: f64,
    local: bool,
    live: bool,
}

// Lists all sessions newest first, with running ones added, and each game's longest session.
fn session_rows(
    games_cfg: &Value,
    live: &[LiveSession],
) -> (HashMap<String, f64>, Vec<SessionRow>) {
    let mut rows: Vec<SessionRow> = Vec::new();
    let mut local_keys: HashSet<(String, i64)> = HashSet::new();
    if let Some(map) = games_cfg.as_object() {
        for (id, g) in map {
            let Some(arr) = g
                .get("playtime")
                .and_then(|p| p.get("sessions"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for s in arr {
                let start = s.get("startTime").and_then(Value::as_i64).unwrap_or(0);
                let duration = s.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
                let min = duration / 60000.0;
                if start <= 0 || min <= 0.0 {
                    continue;
                }
                local_keys.insert((id.clone(), start));
                rows.push(SessionRow {
                    start,
                    end: session_end(s, start, duration),
                    game_id: id.clone(),
                    minutes: min,
                    local: true,
                    live: false,
                });
            }
        }
    }

    for session in live {
        if !local_keys.insert((session.game_id.clone(), session.start_ms)) {
            continue;
        }
        rows.push(SessionRow {
            start: session.start_ms,
            end: session.last_ms,
            game_id: session.game_id.clone(),
            minutes: session.active_ms as f64 / 60000.0,
            local: false,
            live: true,
        });
    }

    let mut longest: HashMap<String, f64> = HashMap::new();
    for row in &rows {
        let e = longest.entry(row.game_id.clone()).or_insert(0.0);
        *e = e.max(row.minutes);
    }

    rows.sort_by_key(|row| std::cmp::Reverse(row.start));
    (longest, rows)
}

// Turns a session row into the form the playtime page shows.
fn session_json(row: &SessionRow) -> Value {
    let mut value = json!({
        "gameId": row.game_id,
        "start": row.start,
        "end": row.end,
        "minutes": (row.minutes * 10.0).round() / 10.0,
        "local": row.local,
    });
    if row.live {
        value["live"] = json!(true);
    }
    value
}

// Returns when each game was last played, from its totals and its session rows.
fn last_played(rows: &[SessionRow], games: &HashMap<String, GameTotals>) -> HashMap<String, i64> {
    let mut out: HashMap<String, i64> = games
        .iter()
        .filter_map(|(id, g)| Some((id.clone(), g.last_played_ms?)))
        .collect();
    for row in rows {
        let at = out.entry(row.game_id.clone()).or_insert(row.end);
        *at = (*at).max(row.end);
    }
    out
}

// Returns up to the limit of sessions that started before the given time, and whether more remain.
fn session_page(rows: &[SessionRow], before: i64, limit: usize) -> (&[SessionRow], bool) {
    let rest = &rows[rows.partition_point(|row| row.start >= before)..];
    let n = limit.min(rest.len());
    (&rest[..n], rest.len() > n)
}

// Answers the playtime page's request for an older page of session history.
pub(in crate::backend) async fn get_playtime_sessions(app: &App, args: &[Value]) -> Result<Value, String> {
    let before = args
        .first()
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(i64::MAX, |v| v as i64);
    let config = app.backend().config.clone();
    let (_, rows) = session_rows(&config.get("games"), &[]);
    let (page, has_more) = session_page(&rows, before, RECENT_SESSIONS);
    Ok(crate::backend::ok_with(json!({
        "sessions": page.iter().map(session_json).collect::<Vec<_>>(),
        "hasMore": has_more,
    })))
}

// Removes a session from a game's playtime and takes its time off the totals, or nothing when not found.
fn remove_session(playtime: &mut serde_json::Map<String, Value>, start: i64) -> Option<f64> {
    let num = |v: Option<&Value>| v.and_then(Value::as_f64).unwrap_or(0.0);
    let start_of = |s: &Value| s.get("startTime").and_then(Value::as_i64);

    let sessions = playtime.get_mut("sessions")?.as_array_mut()?;
    let index = sessions.iter().position(|s| start_of(s) == Some(start))?;
    let removed = sessions.remove(index);
    let latest = sessions
        .iter()
        .max_by_key(|s| start_of(s).unwrap_or(0))
        .map(|s| json!({ "startTime": s.get("startTime"), "duration": s.get("duration") }));

    let duration = num(removed.get("duration")).max(0.0);
    let end = removed
        .get("endTime")
        .and_then(Value::as_i64)
        .unwrap_or(start + duration as i64);

    let total = (num(playtime.get("totalPlaytime")) - duration).max(0.0);
    playtime.insert("totalPlaytime".to_string(), json!(total));
    let count = (num(playtime.get("sessionCount")) - 1.0).max(0.0);
    playtime.insert("sessionCount".to_string(), json!(count));

    let slices: Vec<(String, f64)> = match removed.get("days").and_then(Value::as_object) {
        Some(days) => days
            .iter()
            .map(|(day, ms)| (day.clone(), ms.as_f64().unwrap_or(0.0).max(0.0)))
            .collect(),
        None => local_day_key(end).map(|day| (day, duration)).into_iter().collect(),
    };
    if let Some(daily) = playtime
        .get_mut("dailyPlaytime")
        .and_then(Value::as_object_mut)
    {
        for (day, slice) in slices {
            if let Some(ms) = daily.get(&day).and_then(Value::as_f64) {
                let left = (ms - slice).max(0.0);
                if left > 0.0 {
                    daily.insert(day, json!(left));
                } else {
                    daily.remove(&day);
                }
            }
        }
    }

    let recent_was_removed = playtime
        .get("mostRecentSession")
        .and_then(start_of)
        .is_some_and(|at| at == start);
    if recent_was_removed {
        match latest {
            Some(latest) => {
                playtime.insert("mostRecentSession".to_string(), latest);
            }
            None => {
                playtime.remove("mostRecentSession");
            }
        }
    }

    Some(duration)
}

// Deletes a session recorded on this PC, refusing one it cannot find.
pub(in crate::backend) async fn delete_session(app: &App, args: &[Value]) -> Result<Value, String> {
    let game_id = crate::backend::arg_str(args, 0).unwrap_or_default().to_string();
    let start = args
        .get(1)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(0, |v| v as i64);
    if game_id.is_empty() || game_id.contains('.') || start <= 0 {
        return Ok(crate::backend::err_response("That session could not be found."));
    }
    let state = app.backend();
    let config = state.config.clone();
    let key = format!("games.{game_id}.playtime");
    let mut removed = None;
    config.update(&key, |playtime| {
        removed = playtime
            .as_object_mut()
            .and_then(|playtime| remove_session(playtime, start));
        removed.is_some()
    });
    let Some(removed_ms) = removed else {
        return Ok(crate::backend::err_response(
            "That session could not be found. Only sessions recorded on this PC can be removed.",
        ));
    };
    config.flush();
    log::info!(
        "Removed playtime session ({game_id}) started at {start}, {}s long.",
        (removed_ms / 1000.0).round()
    );
    Ok(crate::backend::ok_response())
}

// Builds the playtime page's totals, daily minutes and recent sessions, including running games.
pub(in crate::backend) async fn get_playtime_data(app: &App) -> Result<Value, String> {
    let state = app.backend();
    let config = state.config.clone();
    let games_cfg = config.get("games");
    let live: Vec<LiveSession> = state
        .game
        .playtime
        .live_sessions()
        .into_iter()
        .filter(|s| !is_recorded(&games_cfg, &s.game_id, s.start_ms))
        .collect();
    let (games, daily) = collect(&games_cfg, &live);
    let (longest, rows) = session_rows(&games_cfg, &live);
    let last = last_played(&rows, &games);
    let last_iso = |id: &str| last.get(id).copied().and_then(iso_utc);

    let mut pill = serde_json::Map::new();
    let mut ids: Vec<&str> = game_profiles::GAME_IDS.to_vec();
    for id in games.keys() {
        if !ids.contains(&id.as_str()) {
            ids.push(id);
        }
    }
    for id in &ids {
        let g = games.get(*id);
        pill.insert(
            id.to_string(),
            json!({
                "allTimeMinutes": g.map_or(0.0, |g| g.total_minutes),
                "sessions": g.map_or(0.0, |g| g.sessions),
                "lastPlayed": last_iso(id),
            }),
        );
    }

    let sessions_total = rows.len();
    let recent_sessions: Vec<Value> = rows.iter().take(RECENT_SESSIONS).map(session_json).collect();

    let game_list: Vec<Value> = ids
        .iter()
        .map(|id| {
            let g = games.get(*id);
            let ls = longest.get(*id);
            json!({
                "id": id,
                "minutes": g.map_or(0.0, |g| g.total_minutes),
                "sessions": g.map_or(0.0, |g| g.sessions) as i64,
                "longestSessionMinutes": ls.map_or(0.0, |l| (l * 10.0).round() / 10.0),
            })
        })
        .collect();

    let cutoff = days_ago_key(372);
    let mut daily_out = serde_json::Map::new();
    for (date, per_game) in &daily {
        if date.as_str() < cutoff.as_str() {
            continue;
        }
        let mut m = serde_json::Map::new();
        for (gid, min) in per_game {
            if *min > 0.0 {
                m.insert(gid.clone(), json!(min));
            }
        }
        if !m.is_empty() {
            daily_out.insert(date.clone(), Value::Object(m));
        }
    }

    Ok(crate::backend::ok_with(json!({
        "pill": pill,
        "dashboard": {
            "games": game_list,
            "daily": Value::Object(daily_out),
            "recentSessions": recent_sessions,
            "sessionsTruncated": sessions_total > RECENT_SESSIONS,
        },
    })))
}

#[cfg(test)]
mod tests;
