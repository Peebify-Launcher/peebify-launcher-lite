// ------------ Shared Shaders ------------
// Trades shaders with peebify.net through a per-game index; a compile someone starts first fetches its game's newly
// shared ones. Wire records, server calls, the watcher and the index are here; share.rs moves them.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use parking_lot::Mutex;
use peebify_helpers::shaders::dxbc::Container;
use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_helpers::shaders::rootsig::root_signature_ok;
use reqwest::header::{HeaderMap, ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::shaders::cache::{profile_api, profile_apis};
use crate::backend::shaders::library::SHARED_FILE;
use crate::backend::shaders::service;
use crate::backend::shaders::share::{
    clear_old_parts, download, game_running, listed_index, load_saved, on_sink, reply_of, sync_index, takes_layouts,
    upload, Arrived, Fetched, Saved, Sink, Uploaded,
};
use crate::backend::shaders::status::{game_dir, game_enabled, game_path, own_share_flags, share_flags};
use crate::backend::system::host::{self, App};
use crate::backend::system::{http, remote_config};

const EVENT: &str = "shader-cloud";
const INDEX_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const KIND_BLOB: u8 = b'B';
pub(super) const KIND_ITEM: u8 = b'I';
pub(super) const KIND_LAYOUT: u8 = b'L';
pub(super) const HEAD: usize = 31;
pub(super) const MAX_REFS: usize = 16;
pub(super) const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;
const MIN_ITEM_BYTES: usize = 6;
pub(super) const MAX_ITEM_BYTES: usize = pack::MAX_ITEM_BYTES;
pub(super) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_RATIO: u64 = 128;
const JSON_LIMIT: u64 = 4 * 1024 * 1024;
const INSTALL_HEADER: &str = "x-peebify-install";
const SAID_LIMIT: u64 = 64 * 1024;
const MAX_SAID: usize = 200;
const FIRST_CHECK: Duration = Duration::from_secs(20);
const SESSION_SETTLE: Duration = Duration::from_secs(5);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MINUTE_MS: i64 = 60 * 1000;
const SYNC_EVERY_MS: i64 = 30 * MINUTE_MS;
const OFFLINE_RETRY_MS: i64 = 5 * MINUTE_MS;
const ERROR_LADDER_MS: [i64; 4] = [10 * MINUTE_MS, 60 * MINUTE_MS, 4 * 60 * MINUTE_MS, 12 * 60 * MINUTE_MS];
const UNAVAILABLE_RETRY_MS: i64 = 60 * MINUTE_MS;
const LONGEST_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
const SHORTEST_WAIT: Duration = Duration::from_secs(60);
const UNSAID_WAIT: Duration = Duration::from_secs(60 * 60);
const COMPILE_FETCH: Duration = Duration::from_secs(20);
const FETCHED_LATELY_MS: i64 = 10 * MINUTE_MS;
const STOP_CHECK: Duration = Duration::from_millis(250);
const MIB: u64 = 1024 * 1024;

// ------------ Wire Records ------------
// One entry in an upload body or segment: kind, key, sizes, the blob keys an item uses, then the gzipped bytes (a D3D11
// input layout names just its vertex shader). Every record is checked in full before anything keeps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Reject {
    Kind,
    Size,
    Ratio,
    Refs,
    Gzip,
    Key,
    Container,
    Item,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub(super) kind: u8,
    pub(super) key: Key,
    pub(super) refs: Vec<Key>,
    pub(super) raw: Vec<u8>,
}

impl Entry {
    // Returns the entry's bytes as the local pack stores them, framing a blob as a pack record.
    pub(super) fn pack_bytes(&self) -> Vec<u8> {
        if self.kind == KIND_BLOB {
            pack::encode(&Record::Blob { key: self.key, bytes: &self.raw })
        } else {
            self.raw.clone()
        }
    }
}

// Gzips bytes at level 6, giving an empty result if compressing fails.
pub(super) fn gzip(raw: &[u8]) -> Vec<u8> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::new(6));
    let _ = packed.write_all(raw);
    packed.finish().unwrap_or_default()
}

// Unzips a record's bytes, or nothing unless they come out at exactly the stated length.
fn gunzip(gz: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    let mut decoder = GzDecoder::new(gz);
    let mut raw = Vec::with_capacity(raw_len);
    (&mut decoder).take(raw_len as u64 + 1).read_to_end(&mut raw).ok()?;
    (raw.len() == raw_len && decoder.into_inner().is_empty()).then_some(raw)
}

// Reads a little-endian 32-bit number at the given offset.
pub(super) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

// Reads the 20-byte key at the given offset.
pub(super) fn key_at(bytes: &[u8], at: usize) -> Key {
    bytes[at..at + 20].try_into().expect("20 bytes")
}

// Builds one wire record from its kind, key, sizes, referenced keys and gzipped bytes.
pub(super) fn wire(kind: u8, key: &Key, raw_len: usize, refs: &[Key], gz: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEAD + 20 * refs.len() + gz.len());
    out.push(kind);
    out.extend_from_slice(key);
    out.extend_from_slice(&(raw_len as u32).to_le_bytes());
    out.extend_from_slice(&(gz.len() as u32).to_le_bytes());
    out.extend_from_slice(&(refs.len() as u16).to_le_bytes());
    for r in refs {
        out.extend_from_slice(r);
    }
    out.extend_from_slice(gz);
    out
}

// Builds a wire record for raw bytes, keying them by their SHA-1 and gzipping them.
pub(super) fn encode_entry(kind: u8, raw: &[u8], refs: &[Key]) -> Vec<u8> {
    wire(kind, &pack::sha1_of(raw), raw.len(), refs, &gzip(raw))
}

// Returns a record's full length, or the length still needed when the buffer is too short.
pub(super) fn record_len(buf: &[u8]) -> Result<usize, usize> {
    if buf.len() < HEAD {
        return Err(HEAD);
    }
    let gz_len = u32_at(buf, 25) as usize;
    let refs = u16::from_le_bytes([buf[29], buf[30]]) as usize;
    let len = HEAD + 20 * refs + gz_len;
    if buf.len() < len {
        Err(len)
    } else {
        Ok(len)
    }
}

// Tells whether bytes form exactly one shader container, with a sound root signature if it is one.
pub(super) fn whole_container(raw: &[u8]) -> bool {
    Container::parse(raw)
        .is_some_and(|c| c.bytes().len() == raw.len() && (!c.is_root_signature() || root_signature_ok(&c)))
}

// Returns the allowed unpacked sizes for a record kind, or nothing for an unknown kind.
pub(super) fn raw_sizes(kind: u8) -> Option<RangeInclusive<usize>> {
    match kind {
        KIND_BLOB => Some(1..=MAX_BLOB_BYTES),
        KIND_ITEM => Some(MIN_ITEM_BYTES..=MAX_ITEM_BYTES),
        KIND_LAYOUT => Some(MIN_ITEM_BYTES..=pack::MAX_LAYOUT_BYTES),
        _ => None,
    }
}

// Checks a wire record in full and returns its entry, or why it was turned away.
pub(super) fn decode_entry(record: &[u8]) -> Result<Entry, Reject> {
    if record_len(record) != Ok(record.len()) {
        return Err(Reject::Size);
    }
    let kind = record[0];
    let key = key_at(record, 1);
    let raw_len = u32_at(record, 21) as usize;
    let ref_count = u16::from_le_bytes([record[29], record[30]]) as usize;
    let named: Vec<Key> = (0..ref_count).map(|i| key_at(record, HEAD + 20 * i)).collect();
    let gz = &record[HEAD + 20 * ref_count..];
    let sizes = raw_sizes(kind).ok_or(Reject::Kind)?;
    if !sizes.contains(&raw_len) {
        return Err(Reject::Size);
    }
    if (gz.len() as u64) * MAX_RATIO < raw_len as u64 {
        return Err(Reject::Ratio);
    }
    let counted = match kind {
        KIND_BLOB => ref_count == 0,
        KIND_LAYOUT => ref_count == 1,
        _ => (1..=MAX_REFS).contains(&ref_count),
    };
    if !counted {
        return Err(Reject::Refs);
    }
    let raw = gunzip(gz, raw_len).ok_or(Reject::Gzip)?;
    if pack::sha1_of(&raw) != key {
        return Err(Reject::Key);
    }
    let refs = if kind == KIND_BLOB {
        if !whole_container(&raw) {
            return Err(Reject::Container);
        }
        Vec::new()
    } else {
        let keys = match (kind, pack::decode_framed(&raw)) {
            (KIND_ITEM, Some(item @ (Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_)))) => item.keys(),
            (KIND_LAYOUT, Some(layout @ Record::Layout11(_))) => layout.keys(),
            _ => return Err(Reject::Item),
        };
        if named.iter().collect::<HashSet<_>>() != keys.iter().collect::<HashSet<_>>() {
            return Err(Reject::Refs);
        }
        keys
    };
    Ok(Entry { kind, key, refs, raw })
}

// ------------ Talking To peebify.net ------------
// An answer is offline, unavailable, paused (a 403), a wait the server asked for (a 429, or a 503 saying how long) or
// an error in the server's own words; an upload can also find the game's database full or a batch refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Synced,
    Checking,
    Offline,
    Unavailable,
    Off,
    Paused,
    Waiting,
    Error,
}

impl State {
    // Returns the name the page uses for this sharing state.
    fn as_str(self) -> &'static str {
        match self {
            State::Synced => "synced",
            State::Checking => "checking",
            State::Offline => "offline",
            State::Unavailable => "unavailable",
            State::Off => "off",
            State::Paused => "paused",
            State::Waiting => "waiting",
            State::Error => "error",
        }
    }
}

// Returns paused when the user's own sharing is on but switched off from outside, else off.
fn switched_off((upload, download): (bool, bool)) -> State {
    if upload || download {
        State::Paused
    } else {
        State::Off
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PausedBy {
    Policy,
    Server,
}

// Returns the log line for what paused sharing, only when it differs from the last one.
fn paused_line(before: Option<PausedBy>, now: PausedBy) -> Option<&'static str> {
    (before != Some(now)).then_some(match now {
        PausedBy::Policy => "peebify.net's launcher policy has shader sharing switched off, so nothing is sent or read",
        PausedBy::Server => "peebify.net answered that shader sharing is switched off, so nothing is sent or read",
    })
}

// Notes what paused sharing and logs it once per change.
fn tell_paused(by: PausedBy) {
    let before = CLOUD.lock().paused.replace(by);
    if let Some(line) = paused_line(before, by) {
        log::info!("shaders: {line}");
    }
}

// Returns the wait before the next pass for a state, stepping back further after each error.
fn wait_after(state: State, partly: bool, failures: usize) -> (i64, usize) {
    match state {
        State::Synced => (SYNC_EVERY_MS, 0),
        State::Error if !partly => (ERROR_LADDER_MS[failures.min(ERROR_LADDER_MS.len() - 1)], failures + 1),
        State::Error | State::Checking | State::Off | State::Paused | State::Waiting => (SYNC_EVERY_MS, failures),
        State::Offline => (OFFLINE_RETRY_MS, failures),
        State::Unavailable => (UNAVAILABLE_RETRY_MS, failures),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Failure {
    Offline(String),
    Unavailable,
    Off,
    Throttled(Duration),
    Error(String),
}

impl Failure {
    // Returns the sharing state this failure leaves the page in.
    fn state(&self) -> State {
        match self {
            Failure::Offline(_) => State::Offline,
            Failure::Unavailable => State::Unavailable,
            Failure::Off => State::Paused,
            Failure::Throttled(_) => State::Waiting,
            Failure::Error(_) => State::Error,
        }
    }
}

// Turns a server status code into a failure, with any wait the server asked for.
fn status_failure(code: u16, first_call: bool, wait: Option<Duration>) -> Failure {
    match (code, wait) {
        (403, _) => Failure::Off,
        (404, _) if first_call => Failure::Unavailable,
        (429, wait) => Failure::Throttled(wait.unwrap_or(UNSAID_WAIT).max(SHORTEST_WAIT)),
        (503, Some(wait)) => Failure::Throttled(wait.max(SHORTEST_WAIT)),
        (502..=504 | 520..=530, _) => Failure::Offline(format!("the server answered {code}")),
        _ => Failure::Error(format!("the server answered {code}")),
    }
}

// Reads the server's Retry-After header as a wait of at most a day, in seconds or as a date.
fn retry_wait(headers: &HeaderMap, now_ms: i64) -> Option<Duration> {
    let text = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let ms = match text.parse::<i64>() {
        Ok(secs) => secs.saturating_mul(1000),
        Err(_) => chrono::DateTime::parse_from_rfc2822(text).ok()?.timestamp_millis().saturating_sub(now_ms),
    };
    Some(Duration::from_millis(ms.max(0) as u64).min(LONGEST_WAIT))
}

#[derive(Default, Debug, PartialEq)]
struct Said {
    error: Option<String>,
    reason: Option<String>,
}

// Reads the server's error and reason from its JSON reply, dropping links and keeping it short.
fn said(body: &[u8]) -> Said {
    let reply: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let error = reply["error"].as_str().map(|text| {
        let words: Vec<&str> = text.split_whitespace().filter(|word| !word.contains("://")).collect();
        words.join(" ").chars().take(MAX_SAID).collect::<String>()
    });
    Said { error: error.filter(|text| !text.is_empty()), reason: reply["reason"].as_str().map(str::to_string) }
}

// Reads what the server said in a small reply, empty when it can't be read.
async fn read_said(response: reqwest::Response) -> Said {
    read_body(response, SAID_LIMIT).await.map(|body| said(&body)).unwrap_or_default()
}

// Adds the server's own words to an error failure, leaving other failures as they are.
fn with_said(failure: Failure, said: Option<String>) -> Failure {
    match (failure, said) {
        (Failure::Error(why), Some(text)) => Failure::Error(format!("{why}: {text}")),
        (failure, _) => failure,
    }
}

// Turns a failed server answer into a failure, with its wait and its own words.
pub(super) async fn answer_failure(response: reqwest::Response, first_call: bool) -> Failure {
    let (code, wait) = (response.status().as_u16(), retry_wait(response.headers(), crate::backend::now_ms()));
    with_said(status_failure(code, first_call, wait), read_said(response).await.error)
}

// Returns offline for connect, timeout or cut-off failures, else an error with the text.
fn net_failure(connect: bool, timeout: bool, cut: bool, text: String) -> Failure {
    if connect || timeout || cut {
        Failure::Offline(text)
    } else {
        Failure::Error(text)
    }
}

// Turns a network error into an offline or error failure with a short description.
pub(super) fn reqwest_failure(e: reqwest::Error) -> Failure {
    let (connect, timeout, cut) = (e.is_connect(), e.is_timeout(), e.is_body() || e.is_request());
    net_failure(connect, timeout, cut, peebify_transfer::net::describe_short(&e.without_url()))
}

// Tells whether adding more bytes stays within a limit.
fn within(limit: u64, have: u64, more: u64) -> bool {
    have.saturating_add(more) <= limit
}

// Reads an answer's body, failing once it would grow past the limit.
async fn read_body(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>, Failure> {
    let too_large = || Failure::Error("the server's answer was too large".into());
    if response.content_length().is_some_and(|len| !within(limit, 0, len)) {
        return Err(too_large());
    }
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(reqwest_failure)? {
        if !within(limit, out.len() as u64, chunk.len() as u64) {
            return Err(too_large());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

// Turns a refused upload into a full database, a refused batch, or sharing switched off.
fn refusal(code: u16, said: Said) -> Result<Uploaded, Failure> {
    match (code, said.reason.as_deref()) {
        (403, Some("off")) => Err(Failure::Off),
        (403, _) => Ok(Uploaded { full: true, said: said.error, ..Uploaded::default() }),
        _ => Ok(Uploaded { refused: true, said: said.error, ..Uploaded::default() }),
    }
}

// Returns the upload address tail, with the game version when one can be labelled.
fn upload_tail(version: Option<&str>) -> String {
    match version.and_then(pack::version_label) {
        Some(v) => format!("upload?version={}", v.replace('+', "%2B")),
        None => "upload".to_string(),
    }
}

pub(super) struct Server {
    base: String,
    pub(super) game: String,
    install: Option<String>,
}

impl Server {
    // Returns a server handle for a game at the Peebify API address, naming this install when it has an id to send.
    fn new(game: &str, install: Option<String>) -> Server {
        let base = remote_config::api_origin().trim_end_matches('/').to_string();
        Server { base, game: game.to_string(), install }
    }

    // Returns the full address of a call under the game's shared shader path.
    pub(super) fn url(&self, tail: &str) -> String {
        format!("{}/api/shaders/{}/{tail}", self.base, self.game)
    }

    // Fetches one page of the game's shared shader index after the given entry.
    pub(super) async fn entries(&self, after: u32) -> Result<Page, Failure> {
        let response = http::download_client()
            .get(self.url(&format!("entries?after={after}&format=2&flags={FLAG_LAYOUTS}")))
            .header(ACCEPT, "application/octet-stream")
            .send()
            .await
            .map_err(reqwest_failure)?;
        if response.status().as_u16() != 200 {
            return Err(answer_failure(response, true).await);
        }
        let body = read_body(response, INDEX_LIMIT).await?;
        parse_page(&body).ok_or_else(|| Failure::Error("the shared shader index could not be read".into()))
    }

    // Uploads a body of records and returns what the server took or why it refused.
    pub(super) async fn send(&self, body: Vec<u8>, version: Option<&str>) -> Result<Uploaded, Failure> {
        let mut request = http::client()
            .post(self.url(&upload_tail(version)))
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(ACCEPT, "application/json")
            .timeout(UPLOAD_TIMEOUT);
        if let Some(install) = &self.install {
            request = request.header(INSTALL_HEADER, install.as_str());
        }
        let response = request.body(body).send().await.map_err(reqwest_failure)?;
        match response.status().as_u16() {
            200 => reply_of(&read_body(response, JSON_LIMIT).await?),
            code @ (400 | 403 | 413) => refusal(code, read_said(response).await),
            _ => Err(answer_failure(response, false).await),
        }
    }
}

// ------------ Before A Compile ------------
// A compile someone asks for first fetches its game's newly shared entries for up to 20 seconds, unless peebify.net is
// holding Peebify off or the game was checked lately. What a fetch cut short saved is offered to the plan.

// Tells whether the server is holding requests off, or a failed pass's wait hasn't passed yet.
fn holding_off(state: State, next: Instant, read_hold: Option<Instant>, now: Instant) -> bool {
    let failed = matches!(state, State::Offline | State::Unavailable | State::Paused | State::Error);
    !should_request(now, read_hold) || (failed && now < next)
}

// Returns how long a compile may wait for shared shaders, or nothing when it shouldn't fetch.
fn fetch_plan(
    download: bool,
    online: bool,
    held: bool,
    now_ms: i64,
    checked_at_ms: Option<i64>,
    asked: bool,
) -> Option<Duration> {
    let lately = checked_at_ms.is_some_and(|at| now_ms.saturating_sub(at) < FETCHED_LATELY_MS);
    (download && online && !held && asked && !lately).then_some(COMPILE_FETCH)
}

// Runs work for at most the cap, giving nothing when it runs out of time or is stopped.
async fn capped<T>(cap: Duration, cancel: &AtomicBool, work: impl Future<Output = T>) -> Option<T> {
    let stopped = async {
        while !cancel.load(Ordering::Acquire) {
            tokio::time::sleep(STOP_CHECK).await;
        }
    };
    tokio::select! {
        done = tokio::time::timeout(cap, work) => done.ok(),
        () = stopped => None,
    }
}

// Fetches a game's newly shared shaders before a compile someone asked for, for up to 20 seconds.
pub(super) async fn fetch_for_compile(app: &App, game_id: &str, cancel: &AtomicBool, asked: bool) -> Arrived {
    let (upload, download) = share_flags(app);
    let download = download && game_enabled(app, game_id);
    let held = {
        let cloud = CLOUD.lock();
        holding_off(cloud.status.state, cloud.next, cloud.read_hold, Instant::now())
    };
    let dir = game_dir(app, game_id);
    let checked = load_saved(&dir).checked_at_ms;
    let Some(cap) =
        fetch_plan(download, http::is_online_cached(), held, crate::backend::now_ms(), checked, asked)
    else {
        return Arrived::default();
    };
    let shared = || std::fs::metadata(dir.join(SHARED_FILE)).map(|m| m.len()).ok();
    let before = shared();
    match capped(cap, cancel, sync_game(app, game_id, (upload, download), Caller::Compile)).await {
        Some(Ok(arrived)) => return arrived,
        Some(Err(Failure::Error(e))) => {
            log::warn!("shaders: {game_id}: shared shaders couldn't be fetched before the compile: {e}")
        }
        Some(Err(Failure::Unavailable)) => log::info!("shaders: peebify.net does not share shaders for {game_id} yet"),
        Some(Err(failure)) => settle_failure(app, failure),
        None if cancel.load(Ordering::Acquire) => {}
        None => log::info!("shaders: {game_id}: shared shaders: no answer in time, compiling without them"),
    }
    if shared() != before {
        service(app).after_shared(game_id);
    }
    Arrived::default()
}

// ------------ The Watcher ------------
// Checks each installed game with shaders after start, every half hour and when something changes, one game at a time
// in its own turn: downloads first, uploads while no game runs. A game as its last quiet pass left it is skipped.

struct Status {
    state: State,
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

struct Cloud {
    status: Status,
    local: HashMap<String, Counts>,
    flags: Option<(bool, bool)>,
    published: Option<Value>,
    next: Instant,
    read_hold: Option<Instant>,
    upload_hold: Option<Instant>,
    failures: usize,
    paused: Option<PausedBy>,
}

static CLOUD: LazyLock<Mutex<Cloud>> = LazyLock::new(|| {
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
fn game_turn(game_id: &str) -> Arc<tokio::sync::Mutex<()>> {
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
    crate::backend::library::launch::local_game_version_for(game_profiles::profile(game_id), &path)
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
fn should_request(now: Instant, hold: Option<Instant>) -> bool {
    hold.is_none_or(|until| now >= until)
}

// Tells whether an upload failure ends the whole pass rather than just this game's upload.
fn upload_ends_pass(failure: &Failure) -> bool {
    !matches!(failure, Failure::Throttled(_) | Failure::Error(_))
}

// Tells whether a game's upload may follow how its download went.
fn upload_after(download: &Result<Fetched, Failure>) -> bool {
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
enum Caller {
    Watcher,
    Compile,
}

// Logs shared shaders that arrived and passes them on when the watcher fetched them.
fn announce(caller: Caller, game_id: &str, arrived: Arrived, hook: impl FnOnce(Arrived)) -> Arrived {
    if arrived.entries > 0 {
        log::info!("shaders: {game_id}: received {} shared shaders", arrived.entries);
        if caller == Caller::Watcher {
            hook(arrived);
        }
    }
    arrived
}

// Downloads and uploads one game's shared shaders in its own turn, skipping it when nothing changed.
async fn sync_game(
    app: &App,
    game_id: &str,
    (upload_on, download_on): (bool, bool),
    caller: Caller,
) -> Result<Arrived, Failure> {
    let turn = game_turn(game_id).lock_owned().await;
    let dir = game_dir(app, game_id);
    let server = Server::new(game_id, remote_config::upload_install_id(app));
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
    let unmarked = super::recorder::unmarked(game_id);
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
                if sent.accepted + sent.duplicates + sent.waiting + sent.rejected > 0 {
                    log::info!(
                        "shaders: {game_id}: sent {} new shared shaders ({} were already there, {} wait for another \
                         sender and go again later, {} turned away)",
                        sent.accepted,
                        sent.duplicates,
                        sent.waiting,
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
fn sync_plan<'a>(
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
fn settle_failure(app: &App, failure: Failure) {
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
fn should_wake(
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
pub(in crate::backend) fn settings_changed(app: &App) {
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

// ------------ Shared Shader Index ------------
// The server's per-game list of shared entries as pages arrive, and the copy of it kept in shared-index.bin.

pub(super) const INDEX_FILE: &str = "shared-index.bin";
pub(super) const INDEX_ENTRY: usize = 44;
pub(super) const PACK_OVERHEAD: u64 = 25;
pub(super) const FLAG_FILE_REFS: u8 = 1;
pub(super) const FLAG_STATE_OBJECTS: u8 = 2;
pub(super) const FLAG_LAYOUTS: u8 = 4;
const INDEX_MAGIC: &[u8; 4] = b"PBSI";

// ------------ Index Pages ------------
// Every shared entry of a game with its key, kind, version and segment place; a format 2 page adds the epoch and flags
// for what the server takes. The request says this build reads input layouts, so they are listed to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Listed {
    pub(super) n: u32,
    pub(super) key: Key,
    pub(super) kind: u8,
    pub(super) version: u16,
    pub(super) segment: u32,
    pub(super) at: u32,
    pub(super) bytes: u32,
    pub(super) raw: u32,
}

impl Listed {
    // Reads one 44-byte entry of the shared index.
    pub(super) fn parse(b: &[u8]) -> Listed {
        Listed {
            n: u32_at(b, 0),
            key: key_at(b, 4),
            kind: b[24],
            version: u16::from_le_bytes([b[26], b[27]]),
            segment: u32_at(b, 28),
            at: u32_at(b, 32),
            bytes: u32_at(b, 36),
            raw: u32_at(b, 40),
        }
    }

    // Returns the byte offset just past this entry in its segment.
    pub(super) fn end(&self) -> u64 {
        self.at as u64 + self.bytes as u64
    }

    // Returns the bytes this entry takes on disk once kept, counting a blob's pack header.
    pub(super) fn cost(&self) -> u64 {
        disk_cost(self.kind != KIND_BLOB, self.raw as u64)
    }

    // Tells whether the entry's kind, sizes and segment make sense.
    fn sound(&self) -> bool {
        let raw = raw_sizes(self.kind).is_some_and(|sizes| sizes.contains(&(self.raw as usize)));
        raw && (HEAD..=MAX_BODY_BYTES).contains(&(self.bytes as usize)) && self.segment >= 1
    }
}

// Returns the bytes an entry takes on disk, adding the pack header when it is a blob.
pub(super) fn disk_cost(item: bool, raw: u64) -> u64 {
    if item {
        raw
    } else {
        raw + PACK_OVERHEAD
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Page {
    pub(super) revision: u32,
    pub(super) epoch: u32,
    pub(super) flags: u8,
    pub(super) versions: Vec<(u16, String)>,
    pub(super) entries: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Paged {
    Done,
    More(u32),
    Stuck,
    Restarted,
}

// Tells whether a page ends the list, asks for more after its last entry, or is stuck by not rising.
pub(super) fn paging(page: &Page, cursor: u32) -> Paged {
    let mut last = None;
    for n in page.entries.chunks_exact(INDEX_ENTRY).map(|e| u32_at(e, 0)) {
        if n <= last.unwrap_or(cursor) {
            return Paged::Stuck;
        }
        last = Some(n);
    }
    last.map_or(Paged::Done, Paged::More)
}

// Reads an index page in format 1 or 2, or gives nothing when it is cut short or unknown.
pub(super) fn parse_page(bytes: &[u8]) -> Option<Page> {
    if bytes.get(..4)? != INDEX_MAGIC {
        return None;
    }
    let revision = u32_at(bytes.get(5..9)?, 0);
    let (epoch, flags, versions_at) = match *bytes.get(4)? {
        1 => (0, 0, 9),
        2 => (u32_at(bytes.get(9..13)?, 0), *bytes.get(13)?, 14),
        _ => return None,
    };
    let listed = bytes.get(versions_at..versions_at + 2)?;
    let mut at = versions_at + 2;
    let mut versions = Vec::new();
    for _ in 0..u16::from_le_bytes([listed[0], listed[1]]) {
        let head = bytes.get(at..at + 3)?;
        let (id, len) = (u16::from_le_bytes([head[0], head[1]]), head[2] as usize);
        let label = std::str::from_utf8(bytes.get(at + 3..at + 3 + len)?).ok()?;
        versions.push((id, label.to_string()));
        at += 3 + len;
    }
    let count = u32_at(bytes.get(at..at + 4)?, 0) as usize;
    let entries = bytes.get(at + 4..)?;
    (entries.len() == count * INDEX_ENTRY).then(|| Page { revision, epoch, flags, versions, entries: entries.to_vec() })
}

// ------------ The Saved Copy ------------
// Only what is new since the last check is asked for; a copy whose entries don't rise or make sense, or from before the
// server rebuilt the game's entries, is read again from the start.

// Reads the saved index, empty when missing and nothing when its entries do not rise or make sense.
pub(super) fn load_index(dir: &Path) -> std::io::Result<Option<Vec<Listed>>> {
    let bytes = match std::fs::read(dir.join(INDEX_FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    let index: Vec<Listed> = bytes.chunks_exact(INDEX_ENTRY).map(Listed::parse).collect();
    let rising = index.windows(2).all(|pair| pair[0].n < pair[1].n);
    Ok((rising && index.iter().all(Listed::sound)).then_some(index))
}

// Returns the number of the last whole entry in the saved index, or 0 when there is none.
pub(super) fn last_listed(dir: &Path) -> u32 {
    let path = dir.join(INDEX_FILE);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let whole = len - len % INDEX_ENTRY as u64;
    if whole == 0 {
        return 0;
    }
    let mut last = [0u8; INDEX_ENTRY];
    File::open(&path)
        .and_then(|mut f| f.seek(SeekFrom::Start(whole - INDEX_ENTRY as u64)).and_then(|_| f.read_exact(&mut last)))
        .map_or(0, |()| Listed::parse(&last).n)
}

// Adds entries to the saved index, first dropping any half-written entry at its end.
pub(super) fn append_index(dir: &Path, entries: &[u8]) -> std::io::Result<()> {
    let path = dir.join(INDEX_FILE);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut file = OpenOptions::new().create(true).write(true).truncate(false).open(&path)?;
    file.set_len(len - len % INDEX_ENTRY as u64)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(entries)
}

// ------------ Tests ------------

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;

    use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso};

    use crate::backend::shaders::share::Fetched;

    use super::{announce, game_turn, should_wake, sync_plan, upload_after, upload_ends_pass, *};

    // ------------ Shared Shaders Tests ------------
    // Wire records and their framing and checks, upload refusals, server answers and errors, the sharing switches and
    // pauses, and when the watcher wakes and a compile fetches.

    pub(crate) fn container(extra: u8) -> Vec<u8> {
        let mut body = b"SHEX".to_vec();
        body.extend(4u32.to_le_bytes());
        body.extend([0x50, 0, 1, extra]);
        let base = 36u32;
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        for v in [1u32, base + body.len() as u32, 1, base] {
            out.extend(v.to_le_bytes());
        }
        out.extend(body);
        out
    }

    fn graphics(root: Key, vs: Key, ps: Key) -> GraphicsPso {
        GraphicsPso {
            root_signature: root,
            shaders: [vs, ps, d3d12::NONE, d3d12::NONE, d3d12::NONE],
            blend: d3d12::default_blend(),
            sample_mask: u32::MAX,
            rasterizer: d3d12::default_rasterizer(),
            depth_stencil: d3d12::default_depth_stencil(),
            input: Vec::new(),
            ib_strip_cut: 0,
            topology: 3,
            num_render_targets: 1,
            rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
            dsv_format: 0,
            sample_count: 1,
            sample_quality: 0,
            node_mask: 0,
            flags: 0,
        }
    }

    pub(crate) fn key_of(raw: &[u8]) -> Key {
        pack::sha1_of(raw)
    }

    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-cloud-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn decode(record: &[u8]) -> Result<Entry, Reject> {
        assert_eq!(record_len(record), Ok(record.len()));
        decode_entry(record)
    }

    #[test]
    fn records_round_trip_for_blobs_and_items() {
        let blob = container(1);
        let entry = decode(&encode_entry(KIND_BLOB, &blob, &[])).unwrap();
        assert_eq!(entry, Entry { kind: KIND_BLOB, key: key_of(&blob), refs: Vec::new(), raw: blob.clone() });
        assert_eq!(entry.pack_bytes(), pack::encode(&Record::Blob { key: key_of(&blob), bytes: &blob }));

        let record = Record::Graphics12(Box::new(graphics([1; 20], [2; 20], [3; 20])));
        let raw = pack::encode(&record);
        let entry = decode(&encode_entry(KIND_ITEM, &raw, &record.keys())).unwrap();
        assert_eq!((entry.kind, entry.key), (KIND_ITEM, key_of(&raw)));
        assert_eq!(entry.refs, record.keys());
        assert_eq!(entry.pack_bytes(), raw, "an item is kept as the exact pack record");
    }

    #[test]
    fn an_item_names_exactly_the_keys_it_uses_and_a_state_object_is_one_too() {
        use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
        let compute =
            Record::Compute12(ComputePso { root_signature: [1; 20], shader: [4; 20], node_mask: 0, flags: 0 });
        let item = pack::encode(&compute);
        assert!(decode(&encode_entry(KIND_ITEM, &item, &[[4; 20], [1; 20]])).is_ok(), "in any order");
        assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[[1; 20]])), Err(Reject::Refs), "a subset");
        assert_eq!(
            decode(&encode_entry(KIND_ITEM, &item, &[[1; 20], [4; 20], [6; 20]])),
            Err(Reject::Refs),
            "a superset"
        );
        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::GlobalRoot([1; 20]), Subobject::Library { dxil: [2; 20], exports: Vec::new() }],
        }));
        let raw = pack::encode(&object);
        let entry = decode(&encode_entry(KIND_ITEM, &raw, &object.keys())).unwrap();
        assert_eq!((entry.refs.clone(), entry.pack_bytes()), (vec![[1; 20], [2; 20]], raw));
    }

    #[test]
    fn a_root_signature_blob_is_taken_only_within_bounds() {
        let signature = |version: u32| {
            let part: Vec<u8> = [version, 0, 24, 0, 24, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
            let mut out = b"DXBC".to_vec();
            out.extend([0u8; 16]);
            for v in [1u32, 44 + part.len() as u32, 1, 36] {
                out.extend(v.to_le_bytes());
            }
            out.extend(b"RTS0");
            out.extend((part.len() as u32).to_le_bytes());
            out.extend(part);
            out
        };
        assert!(whole_container(&signature(2)));
        assert!(decode(&encode_entry(KIND_BLOB, &signature(1), &[])).is_ok());
        assert_eq!(decode(&encode_entry(KIND_BLOB, &signature(9), &[])), Err(Reject::Container), "an unknown version");
        assert!(whole_container(&container(1)), "a shader is no root signature and isn't held to its rules");
    }

    #[test]
    fn an_upload_refusal_is_read_by_kind_in_the_servers_own_words() {
        let full = said(
            br#"{"error":"The shared shader database for this game is full.","code":"forbidden","reason":"full"}"#,
        );
        let held = refusal(403, full).unwrap();
        assert!(held.full && !held.refused);
        assert_eq!(held.said.as_deref(), Some("The shared shader database for this game is full."));
        assert_eq!(
            refusal(403, said(br#"{"error":"Shader sharing is switched off.","reason":"off"}"#)),
            Err(Failure::Off)
        );
        let unsaid =
            refusal(403, said(br#"{"error":"The shared shader database for this game is full.","code":"forbidden"}"#));
        assert!(unsaid.unwrap().full, "an older server's full answer has no reason, and its index read went through");
        assert!(refusal(403, said(b"")).unwrap().full, "a 403 without a body");
        for code in [400, 413] {
            let turned = refusal(code, said(br#"{"error":"That upload is not in the right shape."}"#)).unwrap();
            assert!(turned.refused && !turned.full, "{code}");
        }

        let linked = said(br#"{"error":"Read https://peebify.net/help?token=1 before trying again."}"#);
        assert_eq!(linked.error.as_deref(), Some("Read before trying again."), "web addresses are left out");
        assert_eq!(said(&[b'a'; 10]).error, None);
        let failed = with_said(Failure::Error("the server answered 500".into()), Some("Internal server error.".into()));
        assert_eq!(failed, Failure::Error("the server answered 500: Internal server error.".into()));
        assert_eq!(with_said(Failure::Off, Some("Shader sharing is switched off.".into())), Failure::Off);
    }

    #[test]
    fn an_input_layout_names_exactly_its_vertex_shader_and_reads_back_as_the_pack_reads_it() {
        use crate::backend::shaders::share::tests::layout;
        let vs = [7u8; 20];
        let raw = pack::encode(&layout(vs));
        let entry = decode(&encode_entry(KIND_LAYOUT, &raw, &[vs])).unwrap();
        assert_eq!((entry.kind, entry.refs.clone(), entry.pack_bytes()), (KIND_LAYOUT, vec![vs], raw.clone()));
        assert_eq!(decode(&encode_entry(KIND_LAYOUT, &raw, &[])), Err(Reject::Refs), "no ref");
        assert_eq!(
            decode(&encode_entry(KIND_LAYOUT, &raw, &[vs, vs])),
            Err(Reject::Refs),
            "two refs, even the same one"
        );
        assert_eq!(decode(&encode_entry(KIND_LAYOUT, &raw, &[[8; 20]])), Err(Reject::Refs), "another shader");
        let mut long = raw.clone();
        long.resize(pack::MAX_LAYOUT_BYTES + 1, b'A');
        assert_eq!(decode(&encode_entry(KIND_LAYOUT, &long, &[vs])), Err(Reject::Size), "larger than any layout");
        let mut spaced = raw.clone();
        spaced[33] = b' ';
        assert_eq!(
            decode(&encode_entry(KIND_LAYOUT, &spaced, &[vs])),
            Err(Reject::Item),
            "a semantic name with a space"
        );
        assert_eq!(decode(&encode_entry(KIND_ITEM, &raw, &[vs])), Err(Reject::Item), "a layout isn't a pipeline");
        let compute = pack::encode(&Record::Compute12(ComputePso {
            root_signature: [1; 20],
            shader: vs,
            node_mask: 0,
            flags: 0,
        }));
        assert_eq!(decode(&encode_entry(KIND_LAYOUT, &compute, &[vs])), Err(Reject::Item), "nor a pipeline a layout");
        assert_eq!(decode(&encode_entry(KIND_LAYOUT, &compute, &[[1; 20], vs])), Err(Reject::Refs));
        let one = &pack::encode(&layout([9; 20]))[..];
        assert!(raw_sizes(KIND_LAYOUT).unwrap().contains(&one.len()));
    }

    #[test]
    fn a_record_is_framed_only_once_all_of_it_is_there() {
        let a = encode_entry(KIND_BLOB, &container(2), &[]);
        assert_eq!(record_len(&a[..10]), Err(HEAD));
        assert_eq!(record_len(&a[..HEAD + 1]), Err(a.len()));
        let mut two = a.clone();
        two.extend(&a);
        assert_eq!(record_len(&two), Ok(a.len()));
    }

    #[test]
    fn every_rule_turns_a_bad_record_away() {
        let blob = container(3);
        let key = key_of(&blob);
        let gz = gzip(&blob);
        assert_eq!(decode(&wire(b'X', &key, blob.len(), &[], &gz)), Err(Reject::Kind));
        assert_eq!(decode(&wire(KIND_BLOB, &key_of(&[]), 0, &[], &gzip(&[]))), Err(Reject::Size));
        assert_eq!(decode(&wire(KIND_BLOB, &key, MAX_BLOB_BYTES + 1, &[], &gz)), Err(Reject::Size));
        assert_eq!(decode(&encode_entry(KIND_BLOB, &vec![0u8; 200_000], &[])), Err(Reject::Ratio));
        assert_eq!(decode(&wire(KIND_BLOB, &key, blob.len(), &[[1; 20]], &gz)), Err(Reject::Refs));
        assert_eq!(decode(&wire(KIND_BLOB, &key, blob.len() + 1, &[], &gz)), Err(Reject::Gzip));
        assert_eq!(decode(&wire(KIND_BLOB, &[7; 20], blob.len(), &[], &gz)), Err(Reject::Key));
        assert_eq!(decode(&encode_entry(KIND_BLOB, b"plain bytes, not a shader at all", &[])), Err(Reject::Container));

        let compute =
            Record::Compute12(ComputePso { root_signature: [1; 20], shader: [4; 20], node_mask: 0, flags: 0 });
        let item = pack::encode(&compute);
        assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[])), Err(Reject::Refs));
        assert_eq!(
            decode(&encode_entry(KIND_ITEM, &item, &[[1; 20], [6; 20]])),
            Err(Reject::Refs),
            "a ref not in the item"
        );
        let mut tag = item.clone();
        tag[0] = b'x';
        assert_eq!(decode(&encode_entry(KIND_ITEM, &tag, &[[1; 20]])), Err(Reject::Item));
    }

    #[test]
    fn answers_and_errors_become_the_right_state() {
        assert_eq!(status_failure(403, true, None), Failure::Off);
        assert_eq!(status_failure(404, true, None), Failure::Unavailable);
        assert!(matches!(status_failure(404, false, None), Failure::Error(_)));
        for code in [502, 503, 504, 520, 525, 530] {
            assert_eq!(status_failure(code, false, None).state(), State::Offline, "{code}");
        }
        for code in [400, 500, 501, 505, 519, 531] {
            assert_eq!(status_failure(code, true, None).state(), State::Error, "{code}");
        }
        let wait = Duration::from_secs(90);
        assert_eq!(status_failure(429, true, Some(wait)), Failure::Throttled(wait));
        assert_eq!(
            status_failure(429, true, Some(Duration::ZERO)),
            Failure::Throttled(SHORTEST_WAIT),
            "Retry-After: 0"
        );
        assert_eq!(status_failure(503, false, Some(Duration::ZERO)), Failure::Throttled(SHORTEST_WAIT));
        assert_eq!(
            status_failure(429, false, None),
            Failure::Throttled(UNSAID_WAIT),
            "a 429 that doesn't say waits an hour"
        );
        assert_eq!(status_failure(503, false, Some(wait)), Failure::Throttled(wait), "a 503 that says how long");
        assert_eq!(status_failure(429, true, None).state(), State::Waiting);
        assert_eq!(net_failure(true, false, false, "refused".into()), Failure::Offline("refused".into()));
        assert_eq!(net_failure(false, false, false, "bad".into()), Failure::Error("bad".into()));
    }

    #[test]
    fn sharing_the_player_switched_off_is_off_and_sharing_peebify_net_switched_off_is_paused() {
        assert_eq!(switched_off((false, false)), State::Off);
        assert_eq!(switched_off((true, false)), State::Paused);
        assert_eq!(switched_off((false, true)), State::Paused);
        assert_eq!(status_failure(403, true, None).state(), State::Paused, "an index read refused");
        assert_eq!(State::Paused.as_str(), "paused");
        assert_eq!(wait_after(State::Paused, false, 2), (SYNC_EVERY_MS, 2));
    }

    #[test]
    fn a_pause_by_peebify_net_is_logged_once_with_its_reason_until_it_changes() {
        let policy = paused_line(None, PausedBy::Policy).unwrap();
        assert!(policy.contains("policy") && policy.contains("switched off"), "{policy}");
        assert_eq!(paused_line(Some(PausedBy::Policy), PausedBy::Policy), None, "not again on every pass");
        let answered = paused_line(Some(PausedBy::Policy), PausedBy::Server).unwrap();
        assert!(answered.contains("answered"), "{answered}");
        assert_eq!(paused_line(Some(PausedBy::Server), PausedBy::Server), None);
    }

    #[test]
    fn the_watcher_wakes_for_a_policy_change_or_when_the_pc_comes_back_online_after_an_offline_pass() {
        let on = Some((true, true));
        assert!(should_wake(on, (false, false), false, true, true), "peebify.net turned sharing off");
        assert!(should_wake(Some((false, false)), (true, true), false, true, true), "and on again");
        assert!(should_wake(on, (true, true), true, false, true), "back online after an offline pass");
        assert!(!should_wake(on, (true, true), true, true, true), "the server was offline, not the PC");
        assert!(!should_wake(on, (true, true), true, false, false), "still offline");
        assert!(!should_wake(on, (true, true), false, false, true), "online again, but the pass wasn't offline");
        assert!(!should_wake(None, (true, true), false, true, true), "before the first pass");
    }

    #[test]
    fn a_compile_fetches_only_when_asked_for_online_not_held_off_and_not_checked_lately() {
        let now = 1_000_000_000;
        let old = Some(now - 11 * MINUTE_MS);
        assert_eq!(fetch_plan(true, true, false, now, old, true), Some(COMPILE_FETCH));
        assert_eq!(fetch_plan(true, true, false, now, None, true), Some(COMPILE_FETCH), "never checked");
        assert_eq!(fetch_plan(false, true, false, now, old, true), None, "downloading is off");
        assert_eq!(fetch_plan(true, false, false, now, old, true), None, "offline");
        assert_eq!(fetch_plan(true, true, true, now, old, true), None, "peebify.net holds Peebify off");
        assert_eq!(fetch_plan(true, true, false, now, old, false), None, "in the background or before a launch");
        assert_eq!(fetch_plan(true, true, false, now, Some(now - 9 * MINUTE_MS), true), None, "checked lately");

        let at = Instant::now();
        let later = at + Duration::from_secs(30 * 60);
        assert!(!holding_off(State::Synced, later, None, at), "the next pass after a sync is no hold");
        assert!(!holding_off(State::Checking, later, None, at));
        assert!(holding_off(State::Offline, later, None, at));
        assert!(holding_off(State::Error, later, None, at));
        assert!(holding_off(State::Paused, later, None, at));
        assert!(!holding_off(State::Offline, at, None, at + Duration::from_secs(1)), "its retry came");
        assert!(holding_off(State::Synced, later, Some(later), at), "a wait peebify.net asked for");
    }

    #[test]
    fn a_compile_keeps_what_arrived_and_only_the_watcher_announces_it() {
        let arrived = Arrived { entries: 3, blobs: 1, items: 2, layouts: 0 };
        let kept = announce(Caller::Compile, "bd2", arrived, |_| panic!("a compile's fetch announces nothing"));
        assert_eq!(kept, arrived);
        let mut heard = None;
        announce(Caller::Watcher, "bd2", arrived, |a| heard = Some(a));
        assert_eq!(heard, Some(arrived));
        announce(Caller::Watcher, "bd2", Arrived::default(), |_| panic!("nothing arrived"));
    }

    #[tokio::test]
    async fn a_compile_gives_up_on_a_game_whose_turn_is_taken_and_goes_on() {
        let turn = || async { game_turn("cloud-test-turn").lock_owned().await };
        let held = turn().await;
        let go = AtomicBool::new(false);
        let started = Instant::now();
        assert!(capped(Duration::from_millis(100), &go, turn()).await.is_none());
        assert!(started.elapsed() < Duration::from_secs(5));
        let stop = AtomicBool::new(true);
        assert_eq!(capped(Duration::from_secs(60), &stop, std::future::pending::<u8>()).await, None, "Stop ends it");
        drop(held);
        assert!(capped(Duration::from_secs(5), &go, turn()).await.is_some());
    }

    #[test]
    fn a_game_uploads_after_its_download_unless_the_server_could_not_be_read() {
        assert!(upload_after(&Ok(Fetched { finished: true, chosen: 0 })));
        assert!(upload_after(&Ok(Fetched { finished: false, chosen: 3 })), "a download that was stopped");
        assert!(upload_after(&Err(Failure::Error("a segment".into()))));
        assert!(!upload_after(&Err(Failure::Offline("cut".into()))));
        assert!(!upload_after(&Err(Failure::Throttled(Duration::from_secs(60)))));
        assert!(!upload_after(&Err(Failure::Off)));
    }

    #[test]
    fn a_retry_after_is_read_as_seconds_or_a_date_and_kept_within_a_day() {
        let now = chrono::DateTime::parse_from_rfc2822("Wed, 21 Oct 2026 07:28:00 GMT").unwrap().timestamp_millis();
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, value.parse().unwrap());
            retry_wait(&headers, now)
        };
        assert_eq!(with("120"), Some(Duration::from_secs(120)));
        assert_eq!(with(" 7 "), Some(Duration::from_secs(7)));
        assert_eq!(with("Wed, 21 Oct 2026 07:30:30 GMT"), Some(Duration::from_secs(150)), "an HTTP date");
        assert_eq!(with("Wed, 21 Oct 2026 07:00:00 GMT"), Some(Duration::ZERO), "a date already past");
        assert_eq!(with("999999"), Some(LONGEST_WAIT));
        assert_eq!(with("Fri, 30 Oct 2026 07:28:00 GMT"), Some(LONGEST_WAIT));
        assert_eq!(with("soon"), None);
        assert_eq!(with("-5"), Some(Duration::ZERO), "a negative wait counts as none");
        assert_eq!(retry_wait(&HeaderMap::new(), now), None);
    }

    #[test]
    fn a_pass_where_nothing_synced_waits_longer_each_time_and_any_full_sync_starts_over() {
        let mut failures = 0;
        let mut waits = Vec::new();
        for _ in 0..5 {
            let (ms, next) = wait_after(State::Error, false, failures);
            waits.push(ms / MINUTE_MS);
            failures = next;
        }
        assert_eq!(waits, vec![10, 60, 240, 720, 720]);
        assert_eq!(wait_after(State::Error, true, failures), (SYNC_EVERY_MS, failures), "some games synced: no step");
        assert_eq!(wait_after(State::Offline, false, failures), (OFFLINE_RETRY_MS, failures));
        assert_eq!(wait_after(State::Unavailable, false, failures), (60 * MINUTE_MS, failures));
        assert_eq!(wait_after(State::Synced, false, failures), (SYNC_EVERY_MS, 0));
        assert_eq!(wait_after(State::Error, false, 0).0, 10 * MINUTE_MS);
    }

    #[test]
    fn a_server_wait_holds_every_pass_however_it_was_started_and_an_upload_wait_leaves_downloads_going() {
        let now = Instant::now();
        assert!(should_request(now, None));
        assert!(!should_request(now, Some(now + Duration::from_secs(60))), "a setting changed during the wait");
        assert!(should_request(now + Duration::from_secs(60), Some(now + Duration::from_secs(60))));
        assert!(!upload_ends_pass(&status_failure(429, false, None)), "downloads still run");
        assert!(!upload_ends_pass(&Failure::Error("bad".into())));
        assert!(upload_ends_pass(&Failure::Offline("cut".into())));
        assert!(upload_ends_pass(&Failure::Off));
        assert!(within(INDEX_LIMIT, INDEX_LIMIT - 10, 10));
        assert!(!within(INDEX_LIMIT, INDEX_LIMIT - 10, 11), "an index page longer than the cap is refused");
        assert!(!within(INDEX_LIMIT, 0, u64::MAX));
    }

    #[test]
    fn a_game_turned_off_on_its_own_downloads_nothing_and_is_left_out_when_nothing_else_goes() {
        let installed = ["bd2", "re1999", "arknights"];
        let on = |id: &str| id != "re1999";
        assert_eq!(
            sync_plan(&installed, (true, true), on),
            vec![("bd2", true, true), ("re1999", true, false), ("arknights", true, true)]
        );
        assert_eq!(sync_plan(&installed, (false, true), on), vec![("bd2", false, true), ("arknights", false, true)]);
        assert!(sync_plan(&installed, (false, false), on).is_empty());
    }

    #[test]
    fn the_upload_names_its_game_version_only_when_the_server_would_take_it() {
        assert_eq!(upload_tail(Some("5.1.0")), "upload?version=5.1.0");
        assert_eq!(upload_tail(Some(" 1.2+hotfix ")), "upload?version=1.2%2Bhotfix");
        assert_eq!(upload_tail(Some("1.0 beta")), "upload");
        assert_eq!(upload_tail(Some("")), "upload");
        assert_eq!(upload_tail(Some(&"9".repeat(33))), "upload");
        assert_eq!(upload_tail(None), "upload");
    }

    // ------------ Shared Shader Index Tests ------------

    pub(crate) fn listed(n: u32, key: Key, version: u16, segment: u32, at: u32, bytes: u32, raw: u32) -> Listed {
        Listed { n, key, kind: KIND_BLOB, version, segment, at, bytes, raw }
    }

    pub(crate) fn entry_bytes(e: &Listed) -> Vec<u8> {
        let mut out = e.n.to_le_bytes().to_vec();
        out.extend(e.key);
        out.extend([e.kind, 0]);
        out.extend(e.version.to_le_bytes());
        for v in [e.segment, e.at, e.bytes, e.raw] {
            out.extend(v.to_le_bytes());
        }
        out
    }

    pub(crate) fn page_in(format: u8, revision: u32, epoch: u32, versions: &[(u16, &str)], entries: &[Listed]) -> Vec<u8> {
        let mut out = INDEX_MAGIC.to_vec();
        out.push(format);
        out.extend(revision.to_le_bytes());
        if format == 2 {
            out.extend(epoch.to_le_bytes());
            out.push(FLAG_FILE_REFS | FLAG_STATE_OBJECTS);
        }
        out.extend((versions.len() as u16).to_le_bytes());
        for (id, label) in versions {
            out.extend(id.to_le_bytes());
            out.push(label.len() as u8);
            out.extend(label.as_bytes());
        }
        out.extend((entries.len() as u32).to_le_bytes());
        for e in entries {
            out.extend(entry_bytes(e));
        }
        out
    }

    pub(crate) fn page_bytes(revision: u32, versions: &[(u16, &str)], entries: &[Listed]) -> Vec<u8> {
        page_in(1, revision, 0, versions, entries)
    }

    #[test]
    fn a_saved_copy_listing_input_layouts_checks_out_and_a_layout_costs_its_record() {
        use crate::backend::shaders::cloud::KIND_LAYOUT;
        let dir = crate::backend::shaders::cloud::tests::temp("index-layouts");
        let layout = Listed { kind: KIND_LAYOUT, ..listed(2, [2; 20], 1, 1, 40, 60, 58) };
        append_index(&dir, &[entry_bytes(&listed(1, [1; 20], 1, 1, 0, 40, 30)), entry_bytes(&layout)].concat()).unwrap();
        assert_eq!(load_index(&dir).unwrap().map(|index| index.len()), Some(2), "a kind this build reads");
        assert_eq!(layout.cost(), 58, "no blob header in shared.pack");
        let oversized = Listed { n: 3, raw: peebify_helpers::shaders::pack::MAX_LAYOUT_BYTES as u32 + 1, ..layout };
        append_index(&dir, &entry_bytes(&oversized)).unwrap();
        assert_eq!(load_index(&dir).unwrap(), None, "a layout larger than any can be");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_index_page_reads_back_as_the_server_wrote_it_in_either_format() {
        let entries = [listed(1, [1; 20], 1, 1, 0, 40, 30), listed(2, [2; 20], 2, 1, 40, 50, 60)];
        let versions = [(1, "5.0.0"), (2, "5.1.0")];
        for (format, epoch, flags) in [(1, 0, 0), (2, 77, FLAG_FILE_REFS | FLAG_STATE_OBJECTS)] {
            let bytes = page_in(format, 7, 77, &versions, &entries);
            let page = parse_page(&bytes).unwrap();
            assert_eq!((page.revision, page.epoch, page.flags, page.entries.len() / INDEX_ENTRY), (7, epoch, flags, 2));
            assert_eq!(page.versions, vec![(1, "5.0.0".to_string()), (2, "5.1.0".to_string())]);
            let read: Vec<Listed> = page.entries.chunks_exact(INDEX_ENTRY).map(Listed::parse).collect();
            assert_eq!(read, entries);
            assert!(parse_page(&bytes[..bytes.len() - 1]).is_none(), "a cut page");
            for cut in 0..bytes.len() - INDEX_ENTRY * 2 - 4 {
                assert!(parse_page(&bytes[..cut]).is_none(), "a page cut in its header at {cut}");
            }
        }
        let empty = parse_page(&page_in(2, 3, 9, &[], &[])).unwrap();
        assert_eq!((empty.revision, empty.epoch, empty.versions.len(), empty.entries.len()), (3, 9, 0, 0));
        assert_eq!(parse_page(&page_bytes(3, &[], &[])).unwrap().epoch, 0, "format 1 is the first epoch");

        let mut other = page_bytes(7, &versions, &entries);
        other[4] = 3;
        assert!(parse_page(&other).is_none(), "a format this build doesn't know");
        assert!(parse_page(b"{\"revision\":1}").is_none());
    }
}
