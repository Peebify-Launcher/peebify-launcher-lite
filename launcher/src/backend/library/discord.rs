// ------------ Discord Rich Presence ------------
// Shows the running game on the player's Discord profile over Discord's local IPC pipe, and lists the signed in
// Discord accounts so the player can pick which one shows it.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

use crate::backend::library::game_profiles;
use crate::backend::system::host::{self, App};
use crate::backend::system::http::TtlCache;

const APP_ID: &str = "1538610589276967014";
const SITE_URL: &str = "https://peebify.net";
const LAUNCHER_ASSET: &str = "peebify";

const PIPE_COUNT: u32 = 10;
const PIPE_READ_WRITE: u32 = 0x3;

const MAX_FRAME_BYTES: usize = 1024 * 1024;

const REPLY_BUDGET: Duration = Duration::from_millis(1500);
const SCAN_BUDGET: Duration = Duration::from_millis(2500);
const SCAN_TTL: Duration = Duration::from_secs(20);

static SCAN_CACHE: TtlCache<Vec<Value>> = TtlCache::new(SCAN_TTL, 1);

const RETRY_INTERVAL: Duration = Duration::from_secs(90);

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;

struct Client {
    pipe: File,
    pipe_index: u32,
    user_id: String,
    user_name: String,
    user_tag: String,
    avatar: String,
}

static SESSION: AtomicU64 = AtomicU64::new(0);

// Returns the shared slot that holds the open Discord connection, if any.
fn presence() -> &'static Mutex<Option<Client>> {
    static PRESENCE: OnceLock<Mutex<Option<Client>>> = OnceLock::new();
    PRESENCE.get_or_init(|| Mutex::new(None))
}

// Locks the Discord connection slot, carrying on even when an earlier holder panicked.
fn lock() -> MutexGuard<'static, Option<Client>> {
    match presence().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// Returns a fresh nonce that is unique within this launcher process.
fn nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "peebify-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// Writes one framed message with its opcode and length header to the Discord pipe.
fn write_frame(pipe: &mut File, opcode: u32, payload: &Value) -> Result<(), String> {
    let body = payload.to_string();
    let mut frame = Vec::with_capacity(body.len() + 8);
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body.as_bytes());
    pipe.write_all(&frame).map_err(|e| e.to_string())
}

// Returns how many bytes are waiting in the pipe, or nothing when Discord closed it.
fn buffered(pipe: &File) -> Option<u32> {
    let mut available: u32 = 0;
    let peeked = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle() as _,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    (peeked != 0).then_some(available)
}

// Waits until the pipe holds the given number of bytes, failing on a closed pipe or the deadline.
fn wait_for(pipe: &File, bytes: usize, deadline: Instant) -> Result<(), String> {
    loop {
        match buffered(pipe) {
            None => return Err("Discord closed the pipe".to_string()),
            Some(available) if available as usize >= bytes => return Ok(()),
            Some(_) => {}
        }
        if Instant::now() >= deadline {
            return Err("Discord did not answer in time".to_string());
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

// Reads the body length from a frame header, refusing frames over the size limit.
fn frame_length(header: &[u8; 8]) -> Result<usize, String> {
    let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(format!("Discord sent an oversized frame ({length} bytes)"));
    }
    Ok(length)
}

// Reads one whole frame from Discord before the deadline and parses its JSON body.
fn read_frame(pipe: &mut File, deadline: Instant) -> Result<Value, String> {
    wait_for(pipe, 8, deadline)?;
    let mut header = [0u8; 8];
    pipe.read_exact(&mut header).map_err(|e| e.to_string())?;
    let length = frame_length(&header)?;
    wait_for(pipe, length, deadline)?;
    let mut body = vec![0u8; length];
    pipe.read_exact(&mut body).map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

// Returns the Discord user's avatar link, or the default avatar Discord picks when they have none.
fn avatar_url(user: &Value, user_id: &str) -> String {
    let hash = user
        .get("avatar")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !hash.is_empty() {
        let ext = if hash.starts_with("a_") { "gif" } else { "png" };
        return format!("https://cdn.discordapp.com/avatars/{user_id}/{hash}.{ext}?size=128");
    }
    let legacy = user
        .get("discriminator")
        .and_then(Value::as_str)
        .and_then(|d| d.parse::<u64>().ok())
        .filter(|d| *d > 0);
    let index = match legacy {
        Some(d) => d % 5,
        None => user_id.parse::<u64>().map(|id| (id >> 22) % 6).unwrap_or(0),
    };
    format!("https://cdn.discordapp.com/embed/avatars/{index}.png")
}

// Opens one Discord pipe, does the handshake and returns the client with the signed in user's details.
fn open_client(index: u32, deadline: Instant) -> Result<Client, String> {
    let path = format!(r"\\?\pipe\discord-ipc-{index}");
    let mut pipe = OpenOptions::new()
        .access_mode(PIPE_READ_WRITE)
        .open(&path)
        .map_err(|e| e.to_string())?;

    write_frame(
        &mut pipe,
        OP_HANDSHAKE,
        &json!({ "v": 1, "client_id": APP_ID }),
    )?;
    let reply = read_frame(&mut pipe, deadline)?;
    if reply.get("evt").and_then(Value::as_str) != Some("READY") {
        return Err(format!("handshake rejected: {reply}"));
    }

    let user = reply.pointer("/data/user").cloned().unwrap_or(Value::Null);
    let user_id = user
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let user_tag = user
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let user_name = user
        .get("global_name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match user_tag.as_str() {
            "" => "Discord user".to_string(),
            tag => tag.to_string(),
        });
    let avatar = avatar_url(&user, &user_id);

    Ok(Client {
        pipe,
        pipe_index: index,
        user_id,
        user_name,
        user_tag,
        avatar,
    })
}

// Connects to the Discord app signed in to the chosen account, or any account when none is chosen.
fn connect(preferred: &str, quiet: bool) -> Option<Client> {
    let deadline = Instant::now() + SCAN_BUDGET;
    let mut found_other = false;
    for index in 0..PIPE_COUNT {
        let Ok(client) = open_client(index, deadline.min(Instant::now() + REPLY_BUDGET)) else {
            continue;
        };
        if preferred.is_empty() || client.user_id == preferred {
            log::info!("Discord rich presence connected (pipe {index}).");
            return Some(client);
        }
        found_other = true;
    }
    if !found_other {
        log::debug!("Discord presence not connected (is Discord running?)");
    } else if quiet {
        log::debug!(
            "Discord presence retry skipped: your chosen account is not signed in here (a different account was found)."
        );
    } else {
        log::info!(
            "Discord presence skipped: your chosen account is not signed in here (a different account was found)."
        );
    }
    None
}

// Formats the total playtime as hours and minutes played, or nothing under an hour.
fn total_playtime_line(total_minutes: i64) -> String {
    if total_minutes < 60 {
        return String::new();
    }
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if minutes == 0 {
        format!("{hours}h played")
    } else {
        format!("{hours}h {minutes}m played")
    }
}

// Tells whether Discord accepted the activity, logging the reason when it rejected it.
fn report_reply(reply: &Value) -> Published {
    if reply.get("evt").and_then(Value::as_str) == Some("ERROR") {
        let message = reply
            .pointer("/data/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        log::warn!("Discord rejected the activity: {message}");
        return Published::Rejected;
    }
    if reply.pointer("/data/assets/large_image").is_none() {
        log::debug!(
            "Discord dropped the presence artwork: no matching art asset on the Discord app."
        );
    }
    Published::Ok
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Published {
    Ok,
    Rejected,
    Failed,
}

impl Published {
    // Returns the short word the log uses for this publish outcome.
    fn label(self) -> &'static str {
        match self {
            Published::Ok => "ok",
            Published::Rejected => "rejected",
            Published::Failed => "failed",
        }
    }
}

// Describes which pipe the presence went over and whether the connection was new, for the log.
fn connection_summary(pipe_index: Option<u32>, fresh: bool) -> String {
    match pipe_index {
        Some(index) => format!(
            "pipe {index}, {} connection",
            if fresh { "new" } else { "reused" }
        ),
        None => "not connected".to_string(),
    }
}

// Builds the Discord activity for a running game with its artwork, start time and playtime line.
fn playing_activity(game_name: &str, icon_key: &str, started_unix: i64, total_minutes: i64) -> Value {
    let mut activity = json!({
        "details": game_name,
        "timestamps": { "start": started_unix },
        "assets": {
            "large_image": icon_key,
            "large_text": game_name,
            "small_image": LAUNCHER_ASSET,
            "small_text": "Peebify Launcher",
        },
        "buttons": [{ "label": "Get Peebify", "url": SITE_URL }],
    });
    let played = total_playtime_line(total_minutes);
    if !played.is_empty() {
        activity["state"] = json!(played);
    }
    activity
}

// Sends an activity, reconnecting once if a reused pipe was closed, and tells whether the link is new.
fn publish(
    state: &mut Option<Client>,
    preferred: &str,
    activity: Value,
    quiet: bool,
) -> (Published, bool) {
    let stale = state
        .as_ref()
        .is_some_and(|client| !preferred.is_empty() && client.user_id != preferred);
    if stale {
        *state = None;
    }
    let mut reused = state.is_some();
    let mut fresh = false;
    loop {
        if state.is_none() {
            *state = connect(preferred, quiet);
            fresh = state.is_some();
        }
        match exchange(state, activity.clone()) {
            Some(Ok(reply)) => return (report_reply(&reply), fresh),
            Some(Err(e)) => {
                *state = None;
                if reused {
                    log::info!("Discord presence pipe was closed ({e}), reconnecting.");
                    reused = false;
                    continue;
                }
                log::info!("Discord presence update failed: {e}");
                return (Published::Failed, fresh);
            }
            None => return (Published::Failed, fresh),
        }
    }
}

// Returns the current presence session number, which moves on every time the presence is cleared.
fn session() -> u64 {
    SESSION.load(Ordering::SeqCst)
}

// Shows the game as playing on Discord and tells whether the update reached Discord.
fn set_playing(
    preferred: &str,
    game_name: &str,
    icon_key: &str,
    started_unix: i64,
    total_minutes: i64,
) -> bool {
    let mut state = lock();
    let activity = playing_activity(game_name, icon_key, started_unix, total_minutes);
    let (outcome, fresh) = publish(&mut state, preferred, activity, false);
    log::info!(
        "Discord presence for {game_name}: {} ({}).",
        outcome.label(),
        connection_summary(state.as_ref().map(|c| c.pipe_index), fresh)
    );
    outcome != Published::Failed
}

// Tries the playing presence again unless it was cleared or is already connected meanwhile.
fn retry_playing(
    session: u64,
    preferred: &str,
    game_name: &str,
    icon_key: &str,
    started_unix: i64,
    total_minutes: i64,
) -> bool {
    let mut state = lock();
    let connected = state
        .as_ref()
        .is_some_and(|client| preferred.is_empty() || client.user_id == preferred);
    if SESSION.load(Ordering::SeqCst) != session || connected {
        return true;
    }
    let activity = playing_activity(game_name, icon_key, started_unix, total_minutes);
    publish(&mut state, preferred, activity, true).0 != Published::Failed
}

// Clears the presence on Discord and ends the current session, so pending retries stop.
fn clear() {
    let mut state = lock();
    SESSION.fetch_add(1, Ordering::SeqCst);
    if let Some(Err(e)) = exchange(&mut state, Value::Null) {
        log::debug!("Discord presence clear failed: {e}");
        *state = None;
    }
}

// Closes the Discord connection on exit without waiting if another thread holds it.
pub(crate) fn shutdown() {
    let Ok(mut state) = presence().try_lock() else {
        return;
    };
    if let Some(mut client) = state.take() {
        let _ = write_frame(&mut client.pipe, OP_CLOSE, &json!({}));
    }
}

static WORKER: parking_lot::Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>> =
    parking_lot::Mutex::new(None);

// Tells whether Discord presence is on, which it is unless the player turned it off.
fn presence_enabled(app: &App) -> bool {
    app.backend().config.get("behavior.discordPresence") != Value::Bool(false)
}

// Returns the Discord account the player chose to show presence on, or empty for any.
fn discord_account(app: &App) -> String {
    app.backend()
        .config
        .get("behavior.discordAccount")
        .as_str()
        .unwrap_or_default()
        .to_string()
}

// Returns the game the presence should show and when it started, or nothing when none runs.
fn presence_target(app: &App) -> Option<(String, i64)> {
    app.backend().game.presence_target()
}

// Asks the presence worker to show the current state, starting the worker on first use.
pub(in crate::backend) fn refresh(app: &App) {
    let mut slot = WORKER.lock();
    if slot.as_ref().is_some_and(|tx| tx.send(()).is_ok()) {
        return;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let _ = tx.send(());
    *slot = Some(tx);
    drop(slot);
    let app = app.clone();
    host::spawn(async move {
        while rx.recv().await.is_some() {
            while rx.try_recv().is_ok() {}
            show_running_game(&app).await;
        }
    });
}

// Shows the running game on Discord or clears it, retrying every 90 seconds while Discord is unreachable.
async fn show_running_game(app: &App) {
    let Some((id, started_ms)) = presence_target(app).filter(|_| presence_enabled(app)) else {
        let _ = host::spawn_blocking(clear).await;
        return;
    };
    let name = game_profiles::display_name(game_profiles::profile(&id)).to_string();
    let icon = game_profiles::base_id(game_profiles::profile(&id)).to_string();
    let preferred = discord_account(app);
    let total_minutes = (app
        .backend()
        .config
        .get(&format!("games.{id}.playtime.totalPlaytime"))
        .as_f64()
        .unwrap_or(0.0)
        / 60000.0)
        .round() as i64;
    let started_unix = started_ms / 1000;
    let session = session();
    let (p, n, i) = (preferred.clone(), name.clone(), icon.clone());
    let delivered = host::spawn_blocking(move || {
        set_playing(&p, &n, &i, started_unix, total_minutes)
    })
    .await
    .unwrap_or(true);
    if delivered {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        loop {
            tokio::time::sleep(RETRY_INTERVAL).await;
            let still_current = presence_target(&app).is_some_and(|(t, _)| t == id);
            let same_account = discord_account(&app) == preferred;
            if !still_current || !same_account || !presence_enabled(&app) {
                break;
            }
            let (p, n, i) = (preferred.clone(), name.clone(), icon.clone());
            let delivered = host::spawn_blocking(move || {
                retry_playing(session, &p, &n, &i, started_unix, total_minutes)
            })
            .await
            .unwrap_or(true);
            if delivered {
                break;
            }
        }
    });
}

// Tells whether a settings change touched the presence switch or the chosen Discord account.
pub(in crate::backend) fn settings_changed(before: &Value, after: &Value) -> bool {
    ["discordPresence", "discordAccount"]
        .iter()
        .any(|k| after[*k] != before[*k])
}

// Sends an activity over the open connection and returns Discord's reply, or nothing when not connected.
fn exchange(state: &mut Option<Client>, activity: Value) -> Option<Result<Value, String>> {
    let client = state.as_mut()?;
    let payload = json!({
        "cmd": "SET_ACTIVITY",
        "args": { "pid": std::process::id(), "activity": activity },
        "nonce": nonce(),
    });
    let deadline = Instant::now() + REPLY_BUDGET;
    Some(
        write_frame(&mut client.pipe, OP_FRAME, &payload)
            .and_then(|()| read_frame(&mut client.pipe, deadline)),
    )
}

// Lists the distinct Discord accounts signed in on this PC by opening every pipe.
fn scan_clients() -> Vec<Value> {
    let started = Instant::now();
    let deadline = started + SCAN_BUDGET;
    let mut seen: Vec<String> = Vec::new();
    let mut clients = Vec::new();
    for index in 0..PIPE_COUNT {
        let Ok(mut client) = open_client(index, deadline.min(Instant::now() + REPLY_BUDGET)) else {
            continue;
        };
        let known = seen.contains(&client.user_id);
        let _ = write_frame(&mut client.pipe, OP_CLOSE, &json!({}));
        if known {
            continue;
        }
        seen.push(client.user_id.clone());
        clients.push(json!({
            "id": client.user_id,
            "name": client.user_name,
            "tag": client.user_tag,
            "avatar": client.avatar,
        }));
    }
    log::debug!(
        "Discord client scan found {} account(s) in {} ms.",
        clients.len(),
        started.elapsed().as_millis()
    );
    clients
}

// Returns the signed in Discord accounts, from a short lived cache unless a fresh scan is forced.
pub(in crate::backend) async fn list_clients(args: &[Value]) -> Result<Value, String> {
    let force = args.first().and_then(Value::as_bool).unwrap_or(false);
    if !force {
        if let Some(cached) = SCAN_CACHE.get("clients") {
            return Ok(crate::backend::ok_with(json!({ "clients": cached })));
        }
    }
    let clients = host::spawn_blocking(scan_clients)
        .await
        .unwrap_or_default();
    SCAN_CACHE.set("clients", clients.clone());
    Ok(crate::backend::ok_with(json!({ "clients": clients })))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Discord Rich Presence Tests ------------

    #[test]
    fn frame_length_rejects_oversized_frames() {
        let mut header = [0u8; 8];
        header[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(frame_length(&header).is_err());
        header[4..8].copy_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_le_bytes());
        assert!(frame_length(&header).is_err());
    }
}
