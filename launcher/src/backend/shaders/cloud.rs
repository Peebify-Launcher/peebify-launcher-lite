// ------------ Shared Shaders ------------
// Trades shaders with peebify.net through a per-game index; a compile someone starts first fetches its game's newly
// shared ones. Wire records, server calls and the watcher are here; download.rs and upload.rs move them.

use std::collections::HashSet;
use std::future::Future;
use std::io::{Read, Write};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use peebify_helpers::shaders::dxbc::Container;
use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_helpers::shaders::rootsig::root_signature_ok;
use reqwest::header::{HeaderMap, ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use serde_json::Value;

use crate::backend::system::host::App;
use crate::backend::system::{api_config, http};
use super::download::{load_saved, Arrived};
use super::index::{parse_page, Page, FLAG_LAYOUTS};
use super::library::SHARED_FILE;
use super::service;
use super::status::{game_dir, game_enabled, share_flags};
use super::upload::{reply_of, Uploaded};

mod watcher;
pub(super) use watcher::{after_session, game_json, game_version, set_uploading, settings_changed, start, status};
use watcher::{settle_failure, should_request, sync_game, Caller, CLOUD};
pub(in crate::backend) use watcher::online_again;
pub use watcher::sync_now;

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
}

impl Server {
    // Returns a server handle for a game at the Peebify API address.
    fn new(game: &str) -> Server {
        Server { base: api_config::api_origin().trim_end_matches('/').to_string(), game: game.to_string() }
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
        let response = http::client()
            .post(self.url(&upload_tail(version)))
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(ACCEPT, "application/json")
            .timeout(UPLOAD_TIMEOUT)
            .body(body)
            .send()
            .await
            .map_err(reqwest_failure)?;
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

#[cfg(test)]
pub(super) mod tests;
