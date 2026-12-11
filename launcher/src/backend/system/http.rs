// ------------ HTTP and Network Helpers ------------
// The shared web clients with their DNS-over-HTTPS fallback, size-capped reads, retries, conditional GETs and a small
// TTL cache. It also runs the background monitor that tells the interface when the launcher goes online or offline.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
pub use peebify_transfer::net::{
    describe, host_and_port, http_status, note_protocol, permanent_client_status, retry_delay,
};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::Value;

use crate::backend::system::host::{self, App};

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(12);
pub const USER_AGENT: &str = concat!("PeebifyLauncher/", env!("CARGO_PKG_VERSION"));

// Returns a fresh client builder that falls back to DNS-over-HTTPS when Windows cannot look a host up.
pub fn builder() -> reqwest::ClientBuilder {
    plain_builder().dns_resolver(std::sync::Arc::new(Fallback))
}

// Returns a fresh client builder with the system's own lookups, installing the TLS crypto provider the first time.
#[allow(deprecated)]
fn plain_builder() -> reqwest::ClientBuilder {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::Client::builder()
}

// Returns the shared client for small requests, with a 30 second timeout and the launcher's user agent.
pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        build(
            builder()
                .timeout(HTTP_TIMEOUT)
                .tcp_nodelay(true)
                .pool_idle_timeout(Duration::from_secs(15))
                .user_agent(USER_AGENT),
        )
    })
}

// Returns the shared transfer runtime that downloads use, building it on first use.
pub fn shared_transfer() -> std::sync::Arc<peebify_transfer::TransferRuntime> {
    static SHARED: OnceLock<std::sync::Arc<peebify_transfer::TransferRuntime>> = OnceLock::new();
    std::sync::Arc::clone(SHARED.get_or_init(|| {
        peebify_transfer::TransferRuntime::new(
            build(peebify_transfer::net::bulk_client(builder(), USER_AGENT)),
            build(peebify_transfer::net::multiplexed_client(builder(), USER_AGENT)),
            peebify_transfer::RuntimeConfig::default(),
        )
    }))
}

// Returns the shared multiplexed client for file downloads, with a read timeout instead of a total one.
pub fn download_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        build(peebify_transfer::net::multiplexed_client(builder(), USER_AGENT).read_timeout(HTTP_TIMEOUT))
    })
}

// Builds a client from the builder, panicking only if the fixed options are rejected.
fn build(builder: reqwest::ClientBuilder) -> reqwest::Client {
    builder.build().expect("reqwest client construction cannot fail with these options")
}

pub struct ToolJob {
    gate: peebify_transfer::control::RunGate,
    tracker: peebify_transfer::progress::ProgressTracker,
}

impl ToolJob {
    // Creates a job for a tool download that stops when the given flag is set.
    pub fn new(cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            gate: peebify_transfer::control::RunGate::sharing(cancelled, false),
            tracker: peebify_transfer::progress::ProgressTracker::new(),
        }
    }
}

impl peebify_transfer::JobHooks for ToolJob {
    // Returns the job's run gate, which follows its cancel flag.
    fn gate(&self) -> &peebify_transfer::control::RunGate {
        &self.gate
    }

    // Returns the job's progress tracker.
    fn tracker(&self) -> &peebify_transfer::progress::ProgressTracker {
        &self.tracker
    }

    // Returns an empty install folder, since a tool download has none.
    fn install_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }

    // Checks whether the Peebify server can be reached.
    fn reaches_home(&self) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(reaches_home())
    }

    // Checks whether the host behind a link can be reached.
    fn can_reach(&self, url: &str) -> futures::future::BoxFuture<'static, bool> {
        let url = url.to_string();
        Box::pin(async move { can_reach(&url).await })
    }
}

pub const MAX_IN_MEMORY_RESPONSE: u64 = 32 * 1024 * 1024;
pub const MAX_FEED_RESPONSE: u64 = 8 * 1024 * 1024;

// Tells whether a debug override link is https, or plain http to this PC only.
#[cfg(debug_assertions)]
pub fn is_safe_override_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => matches!(
            parsed.host_str(),
            Some("localhost") | Some("127.0.0.1") | Some("[::1]") | Some("::1")
        ),
        _ => false,
    }
}

// Reads a whole response into memory, refusing bodies over 32 MB.
pub(crate) async fn read_capped(response: reqwest::Response, url: &str) -> Result<bytes::Bytes, String> {
    read_capped_to(response, url, MAX_IN_MEMORY_RESPONSE).await
}

// Reads a whole response into memory, refusing one that declares or sends more than the limit.
pub(crate) async fn read_capped_to(
    response: reqwest::Response,
    url: &str,
    limit: u64,
) -> Result<bytes::Bytes, String> {
    use futures::StreamExt;

    if let Some(len) = response.content_length() {
        if len > limit {
            return Err(format!(
                "Refusing {url}: it declares {len} bytes, over the {limit}-byte limit."
            ));
        }
    }

    let mut collected = bytes::BytesMut::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Stream error: {}", describe(&e)))?;
        if collected.len() as u64 + chunk.len() as u64 > limit {
            return Err(format!(
                "Refusing {url}: the response exceeded the {limit}-byte limit."
            ));
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(collected.freeze())
}

// Reads a capped response as text, dropping a leading byte order mark.
pub(crate) async fn read_text_capped(
    response: reqwest::Response,
    url: &str,
    limit: u64,
) -> Result<String, String> {
    let bytes = read_capped_to(response, url, limit).await?;
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes[..]);
    Ok(String::from_utf8_lossy(body).into_owned())
}

// Fetches a link as UTF-8 text, failing on any status but 200.
pub async fn get_text(url: &str) -> Result<String, String> {
    let response = client()
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Request error: {}", describe(&e)))?;
    let status = response.status().as_u16();
    note_reachable();
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }
    let bytes = read_capped(response, url).await?;
    String::from_utf8(bytes.to_vec()).map_err(|e| format!("Invalid UTF-8 from {url}: {e}"))
}

// Fetches a link and parses it as JSON.
pub async fn get_json(url: &str) -> Result<Value, String> {
    let text = get_text(url).await?;
    serde_json::from_str(&text).map_err(|e| format!("Invalid JSON from {url}: {e}"))
}

// Fetches a link as bytes over the download client, failing on any status but 200.
pub async fn get_bytes(url: &str) -> Result<bytes::Bytes, String> {
    let response = download_client()
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Request error: {}", describe(&e)))?;
    let status = response.status().as_u16();
    note_reachable();
    note_protocol(url, response.version());
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }
    read_capped(response, url).await
}

// Finds a file's size from a HEAD request, falling back to a one-byte range request.
pub async fn content_length(url: &str) -> Option<u64> {
    if let Some(length) = head_length(url).await {
        return Some(length);
    }
    ranged_length(url).await
}

// Reads a file's size from a HEAD request, or None when the server gives none.
async fn head_length(url: &str) -> Option<u64> {
    let response = download_client().head(url).send().await.ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

// Reads a file's size from a one-byte range request, or None when ranges are not served.
async fn ranged_length(url: &str) -> Option<u64> {
    let response = download_client()
        .get(url)
        .header(reqwest::header::RANGE, "bytes=0-0")
        .send()
        .await
        .ok()?;
    if response.status().as_u16() != 206 {
        return None;
    }
    let total = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(total_from_content_range);
    drop(response);
    total
}

// Reads the total size after the slash in a Content-Range header, or None when unknown.
fn total_from_content_range(value: &str) -> Option<u64> {
    let (_, total) = value.trim().rsplit_once('/')?;
    let total = total.trim();
    if total == "*" {
        return None;
    }
    total.parse().ok().filter(|n| *n > 0)
}

// Runs an operation until it succeeds, retrying with backoff but never on a permanent client error.
pub async fn with_retry<T, F, Fut>(
    mut operation: F,
    max_retries: u32,
    base_delay_ms: u64,
    label: &str,
) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let mut attempt = 1u32;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(e) => {
                if attempt >= max_retries || permanent_client_status(&e).is_some() {
                    return Err(e);
                }
                let delay = retry_delay(attempt, base_delay_ms);
                log::warn!(
                    "{label} failed (attempt {attempt}/{max_retries}): {e} — retrying in {}ms",
                    delay.as_millis()
                );
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        }
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

// Tells whether a DNS lookup for google.com succeeds within three seconds.
async fn resolves_google() -> bool {
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, tokio::net::lookup_host("google.com:443")).await,
        Ok(Ok(_))
    )
}

// Tells whether a TCP connection to the host opens within three seconds, looking its name up with the fallback.
async fn opens(host: &str, port: u16) -> bool {
    let Ok(Ok(ips)) = tokio::time::timeout(LOOKUP_TIMEOUT, lookup(host)).await else {
        return false;
    };
    let addrs: Vec<std::net::SocketAddr> = ips.into_iter().map(|ip| std::net::SocketAddr::new(ip, port)).collect();
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(&addrs[..])).await,
        Ok(Ok(_))
    )
}

// Tells whether a connection to the Peebify server can be opened.
pub async fn reaches_home() -> bool {
    match host_and_port(&super::remote_config::api_origin()) {
        Some((host, port)) => opens(&host, port).await,
        None => false,
    }
}

// Tells whether the PC is online, by reaching the Peebify server or resolving google.com.
pub async fn is_online() -> bool {
    let (reaches_home, resolves) = tokio::join!(reaches_home(), resolves_google());
    reaches_home || resolves
}

// Tells whether the host behind a link can be reached, or the PC is online when the link has no host.
pub async fn can_reach(url: &str) -> bool {
    match host_and_port(url) {
        Some((host, port)) => opens(&host, port).await,
        None => is_online().await,
    }
}

const ONLINE_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
const OFFLINE_CHECK_INTERVAL: Duration = Duration::from_secs(15);
const RESUME_SETTLE: Duration = Duration::from_secs(5);

static SETTLE_BEFORE_RECHECK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// Returns the signal that wakes the network monitor early.
fn monitor_wake() -> &'static tokio::sync::Notify {
    static WAKE: OnceLock<tokio::sync::Notify> = OnceLock::new();
    WAKE.get_or_init(tokio::sync::Notify::new)
}

// Wakes the network monitor when a request just succeeded while the launcher thought it was offline.
pub fn note_reachable() {
    if !is_online_cached() {
        monitor_wake().notify_one();
    }
}

// Wakes the network monitor when a request just failed while the launcher thought it was online.
pub fn note_unreachable() {
    if is_online_cached() {
        monitor_wake().notify_one();
    }
}

// Asks the network monitor to recheck shortly after the PC wakes from sleep.
pub fn recheck_after_resume() {
    SETTLE_BEFORE_RECHECK.store(true, std::sync::atomic::Ordering::SeqCst);
    monitor_wake().notify_one();
}

// Returns how long the monitor waits between checks, longer while online.
fn check_interval(is_online: bool) -> Duration {
    if is_online {
        ONLINE_CHECK_INTERVAL
    } else {
        OFFLINE_CHECK_INTERVAL
    }
}

// Returns the flag holding the last known online state, starting online.
fn online_state() -> &'static std::sync::atomic::AtomicBool {
    static STATE: OnceLock<std::sync::atomic::AtomicBool> = OnceLock::new();
    STATE.get_or_init(|| std::sync::atomic::AtomicBool::new(true))
}

// Tells whether the launcher was online at the last check, without checking again.
pub fn is_online_cached() -> bool {
    online_state().load(std::sync::atomic::Ordering::SeqCst)
}

// Stores the online state and tells the interface, running the reconnect work when it comes back.
fn apply_status(app: &App, is_online: bool, first: bool) {
    let was_online = online_state().swap(is_online, std::sync::atomic::Ordering::SeqCst);
    if !first && was_online == is_online {
        return;
    }
    if !first {
        log::info!(
            "Network status changed: {}",
            if is_online { "ONLINE" } else { "OFFLINE" }
        );
        if is_online {
            on_reconnect(app);
        }
    }
    let _ = app.emit(
        "network-status-changed",
        serde_json::json!({ "isOnline": is_online }),
    );
}

// Wakes the shader policy, mod tools, shader sharing, updater and game update checks once back online.
fn on_reconnect(app: &App) {
    crate::backend::system::remote_config::spawn_refresh(app);
    crate::backend::mods::xxmi_tools::wake();
    crate::backend::shaders::cloud::online_again(app);
    super::updater::recheck_after_reconnect(app);
    if let Some(state) = app.try_backend() {
        state.game_updater.resume_skipped_startup_sweep();
    }
}

// Checks the network now and returns whether the PC is online.
pub(in crate::backend) async fn network_recheck(app: &App) -> Result<Value, String> {
    let online = is_online().await;
    apply_status(app, online, false);
    Ok(crate::backend::ok_with(serde_json::json!({ "isOnline": online })))
}

// Starts the background loop that checks the network and tells the interface when it changes.
pub fn start_monitoring(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        log::info!("Connectivity monitoring started (every 5 minutes online, every 15 seconds offline)");
        let mut first = true;
        loop {
            let online = is_online().await;
            apply_status(&app, online, first);
            first = false;
            tokio::select! {
                _ = tokio::time::sleep(check_interval(online)) => {}
                _ = monitor_wake().notified() => {}
            }
            if SETTLE_BEFORE_RECHECK.swap(false, std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(RESUME_SETTLE).await;
            }
        }
    });
}

pub struct TtlCache<V> {
    entries: parking_lot::Mutex<Vec<(String, V, std::time::Instant)>>,
    ttl: Duration,
    max: usize,
}

impl<V: Clone> TtlCache<V> {
    // Creates an empty cache whose entries stay fresh for the given time, holding at most max entries.
    pub const fn new(ttl: Duration, max: usize) -> Self {
        Self {
            entries: parking_lot::Mutex::new(Vec::new()),
            ttl,
            max,
        }
    }

    // Returns a cached value while it is still fresh, or None.
    pub fn get(&self, key: &str) -> Option<V> {
        self.get_aged(key).and_then(|(v, fresh)| fresh.then_some(v))
    }

    // Returns a cached value with whether it is still fresh, keeping stale ones up to twice their age.
    pub fn get_aged(&self, key: &str) -> Option<(V, bool)> {
        let mut entries = self.entries.lock();
        self.purge(&mut entries);
        let (_, value, at) = entries.iter().find(|(k, _, _)| k == key)?;
        Some((value.clone(), at.elapsed() < self.ttl))
    }

    // Drops entries older than twice the cache's lifetime.
    fn purge(&self, entries: &mut Vec<(String, V, std::time::Instant)>) {
        let kept = self.ttl.saturating_mul(2);
        entries.retain(|(_, _, at)| at.elapsed() < kept);
    }

    // Removes one entry from the cache.
    pub fn remove(&self, key: &str) {
        self.entries.lock().retain(|(k, _, _)| k != key);
    }

    // Stores a value, replacing the same key or dropping the oldest entry when the cache is full.
    pub fn set(&self, key: &str, value: V) {
        let mut entries = self.entries.lock();
        self.purge(&mut entries);
        let now = std::time::Instant::now();
        if let Some(slot) = entries.iter_mut().find(|(k, _, _)| k == key) {
            slot.1 = value;
            slot.2 = now;
            return;
        }
        if entries.len() >= self.max {
            entries.remove(0);
        }
        entries.push((key.to_string(), value, now));
    }
}

#[derive(Debug, Clone)]
pub enum Conditional {
    Unchanged,
    Fresh { text: String, etag: Option<String> },
}

// Returns the etag without its weak prefix.
fn strong_etag(etag: &str) -> &str {
    let etag = etag.trim();
    etag.strip_prefix("W/").unwrap_or(etag)
}

// Fetches a feed as text unless the server says it is unchanged since the given etag.
pub async fn get_text_conditional(url: &str, etag: Option<&str>) -> Result<Conditional, String> {
    let mut request = client().get(url);
    if let Some(etag) = etag.map(strong_etag).filter(|e| !e.is_empty()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }

    let response = request
        .send()
        .await
        .map_err(|e| format!("Request error: {}", describe(&e)))?;

    let status = response.status().as_u16();
    note_reachable();
    if status == 304 {
        return Ok(Conditional::Unchanged);
    }
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }

    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(strong_etag)
        .filter(|e| !e.is_empty())
        .map(str::to_string);

    let text = read_text_capped(response, url, MAX_FEED_RESPONSE).await?;

    Ok(Conditional::Fresh { text, etag })
}

// Reads the seconds a Retry-After header asks to wait, or None when it is missing or a date.
pub fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

// Returns a random wait from zero up to the given length, so launchers told the same news don't all ask at once.
pub fn jitter(max: Duration) -> Duration {
    let ms = max.as_millis().min(u128::from(u64::MAX - 1)) as u64;
    Duration::from_millis((uuid::Uuid::new_v4().as_u128() % u128::from(ms + 1)) as u64)
}

// ------------ DNS Fallback ------------
// Looks host names up through Windows first and, when that lookup fails, asks Cloudflare and then Quad9 over HTTPS by
// their IP addresses, so no lookup is needed to reach them. Each answer is kept for its time to live.

const SERVERS: [&str; 2] = ["https://1.1.1.1/dns-query", "https://9.9.9.9/dns-query"];
const MESSAGE: &str = "application/dns-message";
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MIN_TTL_SECS: u32 = 30;
const MAX_TTL_SECS: u32 = 3600;
const MISS_TTL_SECS: u32 = 60;
const MAX_CACHED: usize = 256;
const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;

type LookupError = Box<dyn std::error::Error + Send + Sync>;

static CACHE: Mutex<Vec<(String, Vec<IpAddr>, Instant)>> = Mutex::new(Vec::new());

pub struct Fallback;

impl Resolve for Fallback {
    // Resolves the name through Windows, falling back to DNS-over-HTTPS when the system lookup fails.
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let ips = lookup(&host).await?;
            let addrs: Addrs = Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

// Returns a host's addresses from Windows, or from DNS-over-HTTPS when Windows cannot find it.
pub async fn lookup(host: &str) -> Result<Vec<IpAddr>, LookupError> {
    let kept = cached(host);
    if let Some(ips) = kept.as_ref().filter(|ips| !ips.is_empty()) {
        return Ok(ips.clone());
    }
    let failed = match tokio::net::lookup_host((host, 0)).await {
        Ok(addrs) => {
            let ips: Vec<IpAddr> = addrs.map(|addr| addr.ip()).collect();
            if !ips.is_empty() {
                return Ok(ips);
            }
            std::io::Error::other(format!("no addresses were found for {host}"))
        }
        Err(e) => e,
    };
    if kept.is_some() {
        return Err(Box::new(failed));
    }
    match over_https(host).await {
        Some((ips, ttl)) => {
            log::info!("{host} was found over DNS-over-HTTPS after the system lookup failed ({failed}).");
            remember(host, &ips, ttl.clamp(MIN_TTL_SECS, MAX_TTL_SECS));
            Ok(ips)
        }
        None => {
            remember(host, &[], MISS_TTL_SECS);
            Err(Box::new(failed))
        }
    }
}

// Returns the kept answer for a host while it is fresh, an empty list for a recent miss, or nothing.
fn cached(host: &str) -> Option<Vec<IpAddr>> {
    let now = Instant::now();
    let mut cache = CACHE.lock();
    cache.retain(|(_, _, until)| *until > now);
    cache.iter().find(|(name, _, _)| name.eq_ignore_ascii_case(host)).map(|(_, ips, _)| ips.clone())
}

// Keeps a host's answer for the given seconds, dropping the oldest one when the cache is full.
fn remember(host: &str, ips: &[IpAddr], ttl_secs: u32) {
    let until = Instant::now() + Duration::from_secs(u64::from(ttl_secs));
    let mut cache = CACHE.lock();
    cache.retain(|(name, _, _)| !name.eq_ignore_ascii_case(host));
    if cache.len() >= MAX_CACHED {
        cache.remove(0);
    }
    cache.push((host.to_string(), ips.to_vec(), until));
}

// Returns the client that talks to the DNS-over-HTTPS servers, which needs no lookup of its own.
fn dns_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        plain_builder()
            .timeout(QUERY_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .expect("reqwest client construction cannot fail with these options")
    })
}

// Asks Cloudflare, then Quad9 when Cloudflare cannot answer, for the host's IPv4 and then IPv6 addresses.
async fn over_https(host: &str) -> Option<(Vec<IpAddr>, u32)> {
    for server in SERVERS {
        let Some(v4) = ask(server, host, TYPE_A).await else {
            continue;
        };
        if !v4.0.is_empty() {
            return Some(v4);
        }
        return ask(server, host, TYPE_AAAA).await.filter(|(ips, _)| !ips.is_empty());
    }
    None
}

// Sends one DNS question to a DNS-over-HTTPS server and reads its answer, or nothing when it cannot answer.
async fn ask(server: &str, host: &str, kind: u16) -> Option<(Vec<IpAddr>, u32)> {
    let response = dns_client()
        .post(server)
        .header(reqwest::header::CONTENT_TYPE, MESSAGE)
        .header(reqwest::header::ACCEPT, MESSAGE)
        .body(question(host, kind)?)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    answers(&response.bytes().await.ok()?)
}

// Builds a DNS question in wire format for the host's records of one type, or nothing for a name DNS cannot carry.
fn question(host: &str, kind: u16) -> Option<Vec<u8>> {
    let mut out = vec![0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return None;
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    Some(out)
}

// Reads the addresses and their shortest time to live from a DNS answer, or nothing when it is malformed or failed.
fn answers(reply: &[u8]) -> Option<(Vec<IpAddr>, u32)> {
    let count = |at: usize| reply.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let code = reply.get(3)? & 0x0f;
    if code != 0 && code != 3 {
        return None;
    }
    let (questions, records) = (count(4)?, count(6)?);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(reply, at)? + 4;
    }
    let (mut ips, mut ttl) = (Vec::new(), u32::MAX);
    for _ in 0..records {
        at = skip_name(reply, at)?;
        let head = reply.get(at..at + 10)?;
        let kind = u16::from_be_bytes([head[0], head[1]]);
        let life = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        let len = usize::from(u16::from_be_bytes([head[8], head[9]]));
        let data = reply.get(at + 10..at + 10 + len)?;
        at += 10 + len;
        let ip = match kind {
            TYPE_A => <[u8; 4]>::try_from(data).ok().map(IpAddr::from),
            TYPE_AAAA => <[u8; 16]>::try_from(data).ok().map(IpAddr::from),
            _ => None,
        };
        if let Some(ip) = ip {
            ips.push(ip);
            ttl = ttl.min(life);
        }
    }
    Some((ips, ttl))
}

// Returns where a record goes on after its name, compressed or not, or nothing when the name runs off the end.
fn skip_name(reply: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *reply.get(at)? {
            0 => return Some(at + 1),
            len if len & 0xc0 == 0xc0 => return reply.get(at + 1).map(|_| at + 2),
            len => at += 1 + usize::from(len),
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jitter_stays_within_its_length() {
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
        for _ in 0..200 {
            assert!(jitter(Duration::from_secs(30)) <= Duration::from_secs(30));
        }
    }

    // ------------ HTTP and Network Helpers Tests ------------

    #[test]
    fn a_cache_lets_go_of_entries_twice_their_age() {
        let cache: TtlCache<u32> = TtlCache::new(Duration::from_millis(50), 4);
        cache.set("old", 1);
        std::thread::sleep(Duration::from_millis(120));
        cache.set("new", 2);
        assert!(cache.get_aged("old").is_none());
        assert_eq!(cache.get_aged("new").map(|(value, _)| value), Some(2));
    }

    #[test]
    fn a_content_range_total_is_read_after_the_slash() {
        assert_eq!(total_from_content_range("bytes 0-0/373564786"), Some(373_564_786));
        assert_eq!(total_from_content_range(" bytes 0-0/42 "), Some(42));
        assert_eq!(total_from_content_range("bytes 0-0/*"), None);
        assert_eq!(total_from_content_range("bytes 0-0/0"), None);
        assert_eq!(total_from_content_range("bytes 0-0"), None);
        assert_eq!(total_from_content_range("bytes 0-0/abc"), None);
    }

    #[test]
    fn a_weak_etag_is_sent_as_its_strong_form() {
        assert_eq!(strong_etag("W/\"585f8b\""), "\"585f8b\"");
        assert_eq!(strong_etag(" \"585f8b\" "), "\"585f8b\"");
        assert_eq!(strong_etag("W/"), "");
    }

    #[tokio::test]
    async fn a_refused_connection_names_its_cause() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let error = client()
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .expect_err("nothing listens on a port that was just released");
        let full = describe(&error);
        let short = peebify_transfer::net::describe_short(&error);
        assert!(full.starts_with(&error.to_string()), "{full}");
        assert!(full.len() > error.to_string().len(), "{full}");
        assert!(short.len() <= full.len(), "{short} vs {full}");
        assert_eq!(
            super::super::fs_util::classify(&format!("Request error: {full}")),
            super::super::fs_util::FailureKind::Network
        );
        assert!(!can_reach(&format!("http://127.0.0.1:{port}/")).await);
    }

    fn serve_once(response: Vec<u8>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = stream.write_all(&response);
        });
        format!("http://127.0.0.1:{port}/")
    }

    async fn fetch_capped(response: &[u8], limit: u64) -> Result<String, String> {
        let url = serve_once(response.to_vec());
        let response = client().get(&url).send().await.map_err(|e| describe(&e))?;
        read_text_capped(response, &url, limit).await
    }

    #[tokio::test]
    async fn capped_reads_refuse_bodies_over_the_limit() {
        let declared = b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\nConnection: close\r\n\r\n\
            0123456789012345678901234567890123456789012345678901234567890123";
        let error = fetch_capped(declared, 16).await.unwrap_err();
        assert!(error.contains("declares 64 bytes"), "{error}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
            20\r\n01234567890123456789012345678901\r\n0\r\n\r\n";
        let error = fetch_capped(chunked, 16).await.unwrap_err();
        assert!(error.contains("exceeded the 16-byte limit"), "{error}");

        let fits = b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n\xEF\xBB\xBF{\"a\"}";
        let text = fetch_capped(fits, 16).await.unwrap();
        assert_eq!(text, "{\"a\"}");
    }

    async fn calls_until_given_up(error: &str, max_retries: u32) -> u32 {
        let calls = std::sync::atomic::AtomicU32::new(0);
        let result: Result<(), String> = with_retry(
            || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::future::ready(Err(error.to_string()))
            },
            max_retries,
            0,
            "test",
        )
        .await;
        assert_eq!(result.unwrap_err(), error);
        calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_permanent_client_error_is_not_retried() {
        assert_eq!(calls_until_given_up("HTTP 404 for x", 3).await, 1);
        assert_eq!(calls_until_given_up("HTTP Error: 403 for URL x", 3).await, 1);
        assert_eq!(calls_until_given_up("HTTP 503 for x", 3).await, 3);
        assert_eq!(calls_until_given_up("Request error: timed out", 3).await, 3);
    }

    // ------------ DNS Fallback Tests ------------

    fn reply(answers: &[(u16, u32, &[u8])], code: u8) -> Vec<u8> {
        let mut out = vec![0, 0, 0x81, 0x80 | code, 0, 1, 0, answers.len() as u8, 0, 0, 0, 0];
        out.extend_from_slice(&question("cdn.example.com", TYPE_A).unwrap()[12..]);
        for (kind, ttl, data) in answers {
            out.extend_from_slice(&[0xc0, 12]);
            out.extend_from_slice(&kind.to_be_bytes());
            out.extend_from_slice(&1u16.to_be_bytes());
            out.extend_from_slice(&ttl.to_be_bytes());
            out.extend_from_slice(&(data.len() as u16).to_be_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn a_question_spells_the_name_as_labels() {
        let asked = question("cdn.example.com.", TYPE_AAAA).unwrap();
        assert_eq!(&asked[..12], &[0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&asked[12..], b"\x03cdn\x07example\x03com\x00\x00\x1c\x00\x01");
        assert!(question("a..b", TYPE_A).is_none());
        assert!(question(&"x".repeat(64), TYPE_A).is_none());
    }

    #[test]
    fn an_answer_gives_its_addresses_and_shortest_life_past_other_records() {
        let cname: &[u8] = &[0xc0, 12];
        let got = reply(&[(5, 10, cname), (TYPE_A, 300, &[104, 16, 1, 2]), (TYPE_A, 120, &[104, 16, 1, 3])], 0);
        let (ips, ttl) = answers(&got).unwrap();
        assert_eq!(ips, vec![IpAddr::from([104, 16, 1, 2]), IpAddr::from([104, 16, 1, 3])]);
        assert_eq!(ttl, 120);
        let six = reply(&[(TYPE_AAAA, 60, &[0x26, 0x06, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11])], 0);
        assert_eq!(answers(&six).unwrap().0, vec!["2606:4700::1111".parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn a_missing_name_is_empty_and_a_failed_or_cut_answer_is_nothing() {
        assert_eq!(answers(&reply(&[], 3)).unwrap().0, Vec::<IpAddr>::new());
        assert!(answers(&reply(&[], 2)).is_none());
        let whole = reply(&[(TYPE_A, 300, &[1, 2, 3, 4])], 0);
        assert!(answers(&whole[..whole.len() - 2]).is_none());
        assert!(answers(&[0, 0]).is_none());
    }

    #[test]
    fn a_kept_answer_lasts_its_life_and_a_miss_reads_as_empty() {
        remember("kept.example.test", &[IpAddr::from([10, 0, 0, 1])], 60);
        remember("gone.example.test", &[], 60);
        remember("old.example.test", &[IpAddr::from([10, 0, 0, 2])], 0);
        assert_eq!(cached("KEPT.example.test"), Some(vec![IpAddr::from([10, 0, 0, 1])]));
        assert_eq!(cached("gone.example.test"), Some(Vec::new()));
        assert_eq!(cached("old.example.test"), None);
        assert_eq!(cached("never.example.test"), None);
    }
}
