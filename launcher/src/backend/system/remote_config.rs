// ------------ Remote Config ------------
// Everything the launcher asks of Peebify's server, only while Peebify online content is on: the remote config, the
// shader switches of its policy, the signed game endpoint list, and the anonymous usage check-in with crash reports.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::backend::system::config::LauncherConfig;
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http, logger};

// ------------ API Config ------------
// Fetches the launcher's remote config from peebify.net, which names the news and slogan endpoints per game.
// A copy on disk lasts an hour, is refreshed only while online content is on, and is used when offline.

const CACHE_FILE_NAME: &str = "api-config-cache.json";
const CACHE_DURATION_MS: i64 = 1000 * 60 * 60;
const REFRESH_POLL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

pub const DEFAULT_API_CONFIG_URL: &str = "https://peebify.net/launcher/api.json";

// Returns the remote config address, honoring a safe override only in debug builds.
pub fn api_config_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("PEEBIFY_API_CONFIG_URL") {
        if http::is_safe_override_url(&url) {
            return url;
        }
        log::warn!(
            "Ignoring PEEBIFY_API_CONFIG_URL: only https (or localhost) origins are accepted."
        );
    }
    DEFAULT_API_CONFIG_URL.to_string()
}

// Tells whether Peebify online content is on, counting it as on before the backend is ready.
pub fn peebify_content_on(app: &App) -> bool {
    app.try_backend()
        .is_none_or(|s| s.config.get("behavior.peebifyContent") != Value::Bool(false))
}

// Returns the origin of the remote config address, falling back to peebify.net when it can't be parsed.
pub fn api_origin() -> String {
    url::Url::parse(&api_config_url())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| "https://peebify.net".to_string())
}

#[derive(Default)]
struct Inner {
    config: Option<Value>,
    last_fetched: Option<i64>,
    etag: Option<String>,
}

pub struct ApiConfig {
    cache_file: PathBuf,
    inner: RwLock<Inner>,
    save_lock: Mutex<()>,
}

impl ApiConfig {
    // Creates an empty remote config holder that keeps its copy in the user data folder.
    pub fn new(user_data: &Path) -> Arc<Self> {
        Arc::new(Self {
            cache_file: user_data.join(CACHE_FILE_NAME),
            inner: RwLock::new(Inner::default()),
            save_lock: Mutex::new(()),
        })
    }

    // Tells whether a remote config is held, from the server or the disk copy.
    pub fn is_loaded(&self) -> bool {
        self.inner.read().config.is_some()
    }

    // Loads the disk copy and fetches a fresh config once it is an hour old, keeping the copy on failure.
    pub async fn initialize(self: &Arc<Self>) -> Result<(), String> {
        self.load_from_cache();

        if !self.should_refresh() {
            log::info!("API config: using the cache ({})", self.cache_age_label());
            return Ok(());
        }

        match self.fetch_and_cache().await {
            Ok(()) => Ok(()),
            Err(e) if self.is_loaded() => {
                log::warn!(
                    "API config refresh failed, serving the cache ({}): {e}",
                    self.cache_age_label()
                );
                Ok(())
            }
            Err(e) => Err(format!(
                "no API config from {} and nothing cached: {e}",
                api_config_url()
            )),
        }
    }

    // Starts a loop that refreshes the config when its copy expires, while online and content is on.
    pub fn start_periodic_refresh(self: &Arc<Self>, app: App) {
        let me = Arc::clone(self);
        host::spawn(async move {
            loop {
                tokio::time::sleep(me.next_refresh_in()).await;
                if !http::is_online_cached() || !peebify_content_on(&app) || !me.should_refresh() {
                    continue;
                }
                if let Err(e) = me.fetch_and_cache().await {
                    log::warn!("Periodic API config refresh failed: {e}");
                }
            }
        });
    }

    // Returns how old the held config is, for the log.
    fn cache_age_label(&self) -> String {
        match self.inner.read().last_fetched {
            Some(last) => format_age(chrono::Utc::now().timestamp_millis() - last),
            None => "age unknown".to_string(),
        }
    }

    // Loads the config, its time and its ETag from the disk copy, ignoring a missing or invalid file.
    fn load_from_cache(&self) {
        match std::fs::read_to_string(&self.cache_file) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(cached) => {
                    let config = cached.get("config").cloned();
                    let timestamp = cached.get("timestamp").and_then(|v| v.as_i64());
                    let etag = cached
                        .get("etag")
                        .and_then(Value::as_str)
                        .filter(|e| !e.is_empty())
                        .map(str::to_string);
                    if let (Some(config), Some(timestamp)) =
                        (config.filter(|c| !c.is_null()), timestamp)
                    {
                        if !validate_config(&config) {
                            log::warn!("Ignoring an API config cache with an invalid structure");
                            return;
                        }
                        let mut inner = self.inner.write();
                        inner.config = Some(config);
                        inner.last_fetched = Some(timestamp);
                        inner.etag = etag;
                        log::debug!("Loaded API config from cache");
                    }
                }
                Err(e) => log::warn!("Failed to load API config cache: {e}"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Failed to load API config cache: {e}"),
        }
    }

    // Writes the held config, its time and its ETag to the disk copy, logging a failure.
    fn save_to_cache(&self) {
        let _guard = self.save_lock.lock();
        let payload = {
            let inner = self.inner.read();
            json!({ "config": inner.config, "timestamp": inner.last_fetched, "etag": inner.etag })
        };
        let write = || -> Result<(), String> {
            let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
            super::fs_util::write_atomic(&self.cache_file, text.as_bytes())
        };
        match write() {
            Ok(()) => log::debug!("Saved API config to cache"),
            Err(e) => log::warn!("Failed to save API config cache: {e}"),
        }
    }

    // Returns how long to wait until the held config expires, or the polling gap when there is none.
    fn next_refresh_in(&self) -> std::time::Duration {
        let inner = self.inner.read();
        let last = inner.last_fetched.filter(|_| inner.config.is_some());
        refresh_wait(last, chrono::Utc::now().timestamp_millis())
    }

    // Tells whether the config should be fetched again: none is held or the copy is over an hour old.
    fn should_refresh(&self) -> bool {
        let inner = self.inner.read();
        let (Some(_), Some(last)) = (&inner.config, inner.last_fetched) else {
            return true;
        };
        cache_expired(last, chrono::Utc::now().timestamp_millis())
    }

    // Fetches the config with its ETag, keeping the held one when unchanged and saving a new valid one.
    async fn fetch_and_cache(&self) -> Result<(), String> {
        let url = api_config_url();
        let known = self.inner.read().etag.clone();
        log::debug!("Fetching API config from {url}");

        let fetched = http::with_retry(
            || http::get_text_conditional(&url, known.as_deref()),
            3,
            1000,
            "API config fetch",
        )
        .await?;

        let (text, etag) = match fetched {
            http::Conditional::Unchanged => {
                self.inner.write().last_fetched = Some(chrono::Utc::now().timestamp_millis());
                self.save_to_cache();
                log::info!("API config unchanged (304), keeping the cached copy");
                return Ok(());
            }
            http::Conditional::Fresh { text, etag } => (text, etag),
        };

        let config: Value =
            serde_json::from_str(&text).map_err(|e| format!("Invalid API config JSON: {e}"))?;
        if !validate_config(&config) {
            return Err("Invalid API config structure from server".to_string());
        }

        {
            let mut inner = self.inner.write();
            inner.config = Some(config);
            inner.last_fetched = Some(chrono::Utc::now().timestamp_millis());
            inner.etag = etag;
        }
        self.save_to_cache();
        log::info!("API config fetched and cached successfully");
        Ok(())
    }

    // Returns one game's section of the config, using the default game when none is named.
    fn client_section(&self, client_key: Option<&str>) -> Option<Value> {
        let inner = self.inner.read();
        let clients = inner.config.as_ref()?.get("clients")?;
        let key = client_key
            .filter(|k| !k.is_empty())
            .unwrap_or(crate::backend::library::game_profiles::DEFAULT_GAME_ID);
        clients.get(key).cloned()
    }

    // Returns the address a game's config section names, or none when it is missing or empty.
    fn url_for_client(&self, client_key: Option<&str>, section: &str) -> Option<String> {
        self.client_section(client_key)?
            .get(section)?
            .get("url")?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    // Returns the news and notices address for a game, or none.
    pub fn news_url_for_client(&self, client_key: Option<&str>) -> Option<String> {
        self.url_for_client(client_key, "news-notices")
    }

    // Returns the wallpapers and slogan address for a game, or none.
    pub fn wallpapers_slogan_url_for_client(&self, client_key: Option<&str>) -> Option<String> {
        self.url_for_client(client_key, "wallpapers-slogan")
    }
}

// Tells whether a config has the clients list with a news address for Wuthering Waves.
fn validate_config(config: &Value) -> bool {
    let Some(clients) = config.get("clients").filter(|c| c.is_object()) else {
        log::error!("Missing clients in API config");
        return false;
    };
    let Some(wuwa) = clients.get("wuwa") else {
        log::error!("Missing clients.wuwa in API config");
        return false;
    };
    let has_news_url = wuwa
        .get("news-notices")
        .and_then(|s| s.get("url"))
        .and_then(|u| u.as_str())
        .is_some_and(|u| !u.is_empty());
    if !has_news_url {
        log::error!("Missing news-notices.url for WUWA in API config");
        return false;
    }
    log::debug!("API config structure validated successfully");
    true
}

// Tells whether a config fetched at this time has expired, counting a time in the future as expired.
fn cache_expired(last: i64, now: i64) -> bool {
    last > now || now - last > CACHE_DURATION_MS
}

// Returns the wait until a refresh is due, just past the copy's expiry or the polling gap.
fn refresh_wait(last: Option<i64>, now: i64) -> std::time::Duration {
    match last {
        Some(last) if !cache_expired(last, now) => {
            std::time::Duration::from_millis((last + CACHE_DURATION_MS - now + 1000) as u64)
        }
        _ => REFRESH_POLL,
    }
}

// Formats a config age in minutes or hours for the log.
fn format_age(age_ms: i64) -> String {
    let minutes = age_ms.max(0) / 60_000;
    if minutes < 60 {
        format!("age {minutes}m")
    } else {
        format!("age {}h", minutes / 60)
    }
}

// ------------ Game Endpoints ------------
// While online content is on, a list signed with its own keys ({api origin}/launcher/endpoints-lite.json) may move a
// feed address within its publisher's hosts below. Anything missing, expired, older or refused keeps the built-in one.

const ENDPOINTS_NAME: &str = "endpoints-lite.json";
const ENDPOINTS_SAVED: &str = "game-endpoints.json";
const ENDPOINTS_PAYLOAD: &str = "peebify-endpoints-v1";
const ENDPOINTS_SCHEMA: u64 = 1;
const ENDPOINTS_MAX_AHEAD_SECS: i64 = 90 * 24 * 60 * 60;
const ENDPOINTS_MAX_LIST: usize = 16;
const ENDPOINTS_MAX_TOKEN: usize = 64;
const ENDPOINTS_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
const ENDPOINTS_FIRST_WAIT: std::time::Duration = std::time::Duration::from_secs(45);
const ENDPOINTS_ASK_GAP: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const ENDPOINT_PUBLIC_KEYS: [&str; 2] = [
    "1zIoCPKHlg6jPH/kik83wuLea6QMToLygc+UykV72mc=",
    "xi3XQ+ZUhc5O4xN1GyEzjvCUMpbpA6G7naRm5SCR+VY=",
];

const ENDPOINT_HOSTS: [(&str, &[&str]); 15] = [
    ("hypApiUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("buildUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("patchBuildUrl", &["hoyoverse.com", "mihoyo.com"]),
    ("gameConfigUrl", &["kurogame.com", "aki-game.com"]),
    ("hgApiUrl", &["gryphline.com", "hypergryph.com"]),
    ("hgWebApiUrl", &["gryphline.com", "hypergryph.com"]),
    ("ysApiUrl", &["yo-star.com"]),
    ("gf2ConfigUrl", &["sunborngame.com", "haoplay.com"]),
    ("bdStarterConfigUrl", &["pmang.cloud"]),
    ("bpHotUpdateUrls", &["sl916.com", "bluepoch.com"]),
    ("bpActivityUrls", &["sl916.com", "bluepoch.com"]),
    ("nteResUrls", &["perfectworld.com", "wmupd.com"]),
    ("nteLauncherUrls", &["perfectworld.com", "wmupd.com"]),
    ("dnaCdns", &["dna-panstudio.com"]),
    ("spApiUrls", &["silverpalacegame.com", "elementagames.com"]),
];

const ENDPOINT_TOKENS: [&str; 6] = ["hypLauncherId", "hypLanguage", "hoyoBiz", "hoyoGameId", "nteBranch", "nteAppId"];

#[derive(Clone, Debug, PartialEq)]
struct Endpoints {
    serial: u64,
    expires_at: i64,
    games: Map<String, Value>,
}

struct EndpointStore {
    held: Option<Endpoints>,
    body: String,
    sig: String,
    etag: Option<String>,
    checked_at: i64,
    highest: u64,
    file: Option<PathBuf>,
}

static ENDPOINTS: RwLock<EndpointStore> = RwLock::new(EndpointStore {
    held: None,
    body: String::new(),
    sig: String::new(),
    etag: None,
    checked_at: 0,
    highest: 0,
    file: None,
});
static ENDPOINTS_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
static ENDPOINTS_ASKED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static ENDPOINTS_REFUSED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static ENDPOINTS_ON: AtomicBool = AtomicBool::new(false);

// Decodes the endpoint list's public keys built in, skipping broken ones.
fn endpoint_keys() -> Vec<ed25519_dalek::VerifyingKey> {
    use base64::Engine;
    ENDPOINT_PUBLIC_KEYS
        .iter()
        .filter_map(|key| {
            let bytes: [u8; 32] = base64::engine::general_purpose::STANDARD.decode(key).ok()?.try_into().ok()?;
            ed25519_dalek::VerifyingKey::from_bytes(&bytes).ok()
        })
        .collect()
}

// Builds the exact bytes a list signature covers: the format, serial, expiry and the SHA-512 of the list text.
fn endpoints_payload(serial: u64, expires_at: i64, body: &[u8]) -> Vec<u8> {
    use sha2::Digest;
    let digest = hex::encode(sha2::Sha512::digest(body));
    format!("{ENDPOINTS_PAYLOAD}\n{serial}\n{expires_at}\n{digest}").into_bytes()
}

// Reads and checks a signed list: its signature under a built-in key, its schema, serial and expiry, and its keys.
fn read_endpoints(
    body: &str,
    sig: &str,
    keys: &[ed25519_dalek::VerifyingKey],
    now_secs: i64,
) -> Result<Endpoints, String> {
    use base64::Engine;
    let list: Value = serde_json::from_str(body).map_err(|e| format!("the endpoint list is not JSON: {e}"))?;
    if list["schema"].as_u64() != Some(ENDPOINTS_SCHEMA) {
        return Err("the endpoint list has an unknown schema".into());
    }
    let serial = list["serial"].as_u64().filter(|serial| *serial > 0).ok_or("the endpoint list has no serial")?;
    let expires_at = list["expiresAt"].as_i64().ok_or("the endpoint list has no expiry")?;
    let signature: [u8; 64] = base64::engine::general_purpose::STANDARD
        .decode(sig.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or("the endpoint list's signature is malformed")?;
    let signature = ed25519_dalek::Signature::from_bytes(&signature);
    let payload = endpoints_payload(serial, expires_at, body.as_bytes());
    if !keys.iter().any(|key| key.verify_strict(&payload, &signature).is_ok()) {
        return Err("the endpoint list's signature does not verify".into());
    }
    if expires_at <= now_secs {
        return Err(format!("the endpoint list {serial} has expired"));
    }
    if expires_at > now_secs + ENDPOINTS_MAX_AHEAD_SECS {
        return Err(format!("the endpoint list {serial} claims to last too long"));
    }
    let games = list["games"]
        .as_object()
        .ok_or("the endpoint list has no games")?
        .iter()
        .filter_map(|(game, values)| {
            let kept: Map<String, Value> = values
                .as_object()?
                .iter()
                .filter(|(key, value)| endpoint_shape_ok(key, value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            (!kept.is_empty()).then(|| (game.clone(), Value::Object(kept)))
        })
        .collect();
    Ok(Endpoints { serial, expires_at, games })
}

// Tells whether a list value has the shape its key takes: a plain token, an https address or a short address list.
fn endpoint_shape_ok(key: &str, value: &Value) -> bool {
    if ENDPOINT_TOKENS.contains(&key) {
        return value.as_str().is_some_and(plain_token);
    }
    if !ENDPOINT_HOSTS.iter().any(|(name, _)| *name == key) {
        return false;
    }
    let https = |item: &Value| item.as_str().is_some_and(|url| url.trim().starts_with("https://"));
    match value {
        Value::String(_) => https(value),
        Value::Array(items) => !items.is_empty() && items.len() <= ENDPOINTS_MAX_LIST && items.iter().all(https),
        _ => false,
    }
}

// Tells whether a token is 1-64 letters, digits, dots, dashes or underscores.
fn plain_token(text: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    !text.is_empty() && text.len() <= ENDPOINTS_MAX_TOKEN && text.chars().all(plain)
}

// Tells whether a filled-in value may stand for the key: a plain token, or https on one of the key's own hosts.
pub fn endpoint_allowed(key: &str, value: &str) -> bool {
    if ENDPOINT_TOKENS.contains(&key) {
        return plain_token(value);
    }
    let Some((_, hosts)) = ENDPOINT_HOSTS.iter().find(|(name, _)| *name == key) else {
        return false;
    };
    let Ok(url) = url::Url::parse(value.trim()) else {
        return false;
    };
    let plain = url.scheme() == "https" && url.username().is_empty() && url.password().is_none();
    let Some(host) = url.host_str().map(str::to_ascii_lowercase).filter(|_| plain && url.port().is_none()) else {
        return false;
    };
    hosts.iter().any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

// Returns the value the held signed list sets for a game's key, while content is on and the list has not expired.
pub fn signed_endpoint(game_id: &str, key: &str) -> Option<Value> {
    if !ENDPOINTS_ON.load(Ordering::SeqCst) {
        return None;
    }
    let store = ENDPOINTS.read();
    let list = store.held.as_ref().filter(|list| list.expires_at > chrono::Utc::now().timestamp())?;
    list.games.get(game_id)?.get(key).cloned()
}

// Logs once that a value from the signed list was refused, so the built-in one is used.
pub fn note_refused_endpoint(game_id: &str, key: &str) {
    let named = format!("{game_id}.{key}");
    let mut refused = ENDPOINTS_REFUSED.lock();
    if !refused.contains(&named) {
        log::warn!("The signed endpoint list's {named} is not allowed for that key, so the built-in value is used.");
        refused.push(named);
    }
}

// Decides whether a checked list replaces the held one: an older serial is refused, and only a newer one replaces.
fn endpoints_take(highest: u64, held: Option<&Endpoints>, fresh: &Endpoints) -> Result<bool, String> {
    if fresh.serial < highest {
        return Err(format!("the endpoint list {} is older than {highest}, which was already seen", fresh.serial));
    }
    Ok(held.is_none_or(|held| fresh.serial > held.serial))
}

// Loads the saved endpoint list at start-up, keeping it only while its signature and expiry still check out.
pub(crate) fn load_endpoints(user_data: &Path, content_on: bool) {
    ENDPOINTS_ON.store(content_on, Ordering::SeqCst);
    let file = user_data.join(ENDPOINTS_SAVED);
    let saved = std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let mut store = ENDPOINTS.write();
    store.file = Some(file);
    let Some(saved) = saved else {
        return;
    };
    store.highest = saved["highestSerial"].as_u64().unwrap_or(0);
    store.checked_at = saved["checkedAt"].as_i64().unwrap_or(0);
    let (body, sig) = (saved["body"].as_str().unwrap_or(""), saved["sig"].as_str().unwrap_or(""));
    if body.is_empty() {
        return;
    }
    match read_endpoints(body, sig, &endpoint_keys(), chrono::Utc::now().timestamp()) {
        Ok(list) => {
            log::info!("Using the saved endpoint list {} for {} game(s).", list.serial, list.games.len());
            store.highest = store.highest.max(list.serial);
            store.held = Some(list);
            (store.body, store.sig) = (body.to_string(), sig.to_string());
            store.etag = saved["etag"].as_str().filter(|etag| !etag.is_empty()).map(str::to_string);
        }
        Err(e) => log::info!("The saved endpoint list is not used: {e}"),
    }
}

// Writes the held list, its signature, ETag, last check and the highest serial seen to the saved copy.
fn save_endpoints(store: &EndpointStore) {
    let Some(file) = store.file.as_ref() else {
        return;
    };
    let saved = json!({
        "body": store.body,
        "sig": store.sig,
        "etag": store.etag,
        "checkedAt": store.checked_at,
        "highestSerial": store.highest,
    });
    if let Err(e) = fs_util::write_atomic(file, saved.to_string().as_bytes()) {
        log::warn!("Could not save the endpoint list: {e}");
    }
}

// Fetches the endpoint list with its ETag and its signature, keeping the held list unless a newer valid one arrives.
async fn fetch_endpoints() -> Result<(), String> {
    let url = format!("{}/launcher/{ENDPOINTS_NAME}", api_origin());
    let known = {
        let store = ENDPOINTS.read();
        store.etag.clone().filter(|_| store.held.is_some())
    };
    let fetched = http::get_text_conditional(&url, known.as_deref()).await;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (body, etag) = match fetched {
        Ok(http::Conditional::Unchanged) => {
            let mut store = ENDPOINTS.write();
            store.checked_at = now_ms;
            save_endpoints(&store);
            return Ok(());
        }
        Ok(http::Conditional::Fresh { text, etag }) => (text, etag),
        Err(e) => {
            ENDPOINTS.write().checked_at = now_ms;
            return Err(e);
        }
    };
    let sig = http::get_text(&format!("{url}.sig")).await?;
    let list = read_endpoints(&body, &sig, &endpoint_keys(), now_ms / 1000);
    let mut store = ENDPOINTS.write();
    store.checked_at = now_ms;
    let taken = list.and_then(|list| {
        let take = endpoints_take(store.highest, store.held.as_ref(), &list)?;
        Ok((list, take))
    });
    let list = match taken {
        Ok((list, true)) => list,
        Ok((_, false)) => {
            store.etag = etag;
            save_endpoints(&store);
            return Ok(());
        }
        Err(e) => {
            save_endpoints(&store);
            return Err(e);
        }
    };
    log::info!("Took the endpoint list {} for {} game(s).", list.serial, list.games.len());
    store.highest = store.highest.max(list.serial);
    store.held = Some(list);
    (store.body, store.sig, store.etag) = (body, sig, etag);
    ENDPOINTS_REFUSED.lock().clear();
    save_endpoints(&store);
    Ok(())
}

// Asks for the endpoint list again after a game feed call failed, at most once an hour.
pub fn endpoints_wanted() {
    let mut asked = ENDPOINTS_ASKED.lock();
    if asked.is_some_and(|at| at.elapsed() < ENDPOINTS_ASK_GAP) {
        return;
    }
    *asked = Some(std::time::Instant::now());
    ENDPOINTS_WAKE.notify_one();
}

// Returns how long to wait until the daily endpoint check is due.
fn endpoints_wait(checked_at: i64, now_ms: i64) -> std::time::Duration {
    let due = checked_at.saturating_add(ENDPOINTS_EVERY_MS);
    let left = if checked_at > now_ms { 0 } else { due.saturating_sub(now_ms).max(0) };
    std::time::Duration::from_millis(left as u64).max(ENDPOINTS_FIRST_WAIT)
}

// Uses or sets aside the endpoint list as online content is turned on or off, and fetches it once it is on.
pub(crate) fn follow_content(app: &App) {
    let on = peebify_content_on(app);
    if ENDPOINTS_ON.swap(on, Ordering::SeqCst) != on && on {
        ENDPOINTS_WAKE.notify_one();
    }
}

// Starts the loop that fetches the endpoint list daily and when a game feed call failed, while content is on.
pub(crate) fn start_endpoints(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            let wait = endpoints_wait(ENDPOINTS.read().checked_at, chrono::Utc::now().timestamp_millis());
            let _ = tokio::time::timeout(wait, ENDPOINTS_WAKE.notified()).await;
            let on = peebify_content_on(&app);
            ENDPOINTS_ON.store(on, Ordering::SeqCst);
            if !on || !http::is_online_cached() {
                continue;
            }
            match fetch_endpoints().await {
                Ok(()) => {}
                Err(e) if e.contains("HTTP 404") => log::debug!("No endpoint list is published: {e}"),
                Err(e) => log::info!("The endpoint list was not taken: {e}"),
            }
        }
    });
}

// ------------ Old Game Overrides ------------
// Earlier versions kept per-game feed addresses from the unsigned server policy in a file. Nothing reads them any more,
// so a copy left behind is deleted at start-up.

const OLD_OVERRIDES_FILE: &str = "game-overrides.json";

// Deletes the game overrides file an earlier version saved, if one is left.
pub(crate) fn drop_old_overrides(user_data: &Path) {
    match std::fs::remove_file(user_data.join(OLD_OVERRIDES_FILE)) {
        Ok(()) => log::info!("Deleted the old game overrides file; only built-in game addresses are used."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("Could not delete the old game overrides file: {e}"),
    }
}

// ------------ Launcher Policy ------------
// The shader switches of peebify.net's launcher policy (may the recorder and the traversal fix run, are shaders shared)
// Read at start, on reconnect and every hour, only while Peebify online content is on.

const SHADER_KEYS: [(&str, &str); 5] = [
    ("features", "shaderRecorder"),
    ("shaders", "recorderBlocked"),
    ("shaders", "sharing"),
    ("features", "traversalFix"),
    ("shaders", "traversalBlocked"),
];
const REFRESH_EVERY: Duration = Duration::from_secs(60 * 60);

pub struct Policy {
    inner: RwLock<Option<Value>>,
    failure_logged: AtomicBool,
}

impl Policy {
    // Creates an empty policy, so every switch reads its fallback until the server answers.
    pub fn new() -> Arc<Self> {
        Arc::new(Self { inner: RwLock::new(None), failure_logged: AtomicBool::new(false) })
    }

    // Takes the shader switches of a new policy and tells whether they differ from the ones held.
    pub fn adopt(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let part = shader_part(&value);
        let mut guard = self.inner.write();
        if guard.as_ref() == Some(&part) {
            return false;
        }
        *guard = Some(part);
        true
    }

    // Reads one value from a section of the held policy, or nothing when it is missing.
    fn at<T>(&self, section: &str, key: &str, pick: impl Fn(&Value) -> Option<T>) -> Option<T> {
        self.inner.read().as_ref()?.get(section)?.get(key).and_then(pick)
    }

    // Tells whether the shader recorder may run for a game, unless turned off everywhere or for that game.
    pub fn shader_recorder(&self, game_id: &str) -> bool {
        let blocked = self
            .at("shaders", "recorderBlocked", |v| v.as_array().cloned())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(game_id)));
        self.at("features", "shaderRecorder", Value::as_bool).unwrap_or(true) && !blocked
    }

    // Tells whether the traversal fix may run for a game, unless turned off everywhere or for that game.
    pub fn traversal_fix(&self, game_id: &str) -> bool {
        let blocked = self
            .at("shaders", "traversalBlocked", |v| v.as_array().cloned())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(game_id)));
        self.at("features", "traversalFix", Value::as_bool).unwrap_or(true) && !blocked
    }

    // Tells whether the server allows shader sharing, which it does unless turned off.
    pub fn shader_sharing(&self) -> bool {
        self.at("shaders", "sharing", Value::as_bool).unwrap_or(true)
    }
}

// Copies only the shader switches out of a full launcher policy.
fn shader_part(policy: &Value) -> Value {
    let mut part = json!({ "features": {}, "shaders": {} });
    for (section, key) in SHADER_KEYS {
        if let Some(value) = policy.get(section).and_then(|s| s.get(key)) {
            part[section][key] = value.clone();
        }
    }
    part
}

// ------------ Refresh ------------
// Fetches {api origin}/launcher/policy.json and keeps its shader part; a failed fetch keeps the one before.

// Loads the launcher policy while online content is on and acts when its shader switches change.
pub(crate) async fn refresh(app: &App) {
    let Some(state) = app.try_backend() else {
        return;
    };
    if !http::is_online_cached() || !peebify_content_on(app) {
        return;
    }
    let url = format!("{}/launcher/policy.json", api_origin());
    match http::get_json(&url).await {
        Ok(value) if value.is_object() => {
            state.policy.failure_logged.store(false, Ordering::SeqCst);
            crate::backend::shaders::recorder::save_verdict(&state.user_data, &value);
            if state.policy.adopt(value) {
                log::info!("Adopted new shader switches from {url}.");
                crate::backend::shaders::recorder::policy_changed(app);
                crate::backend::shaders::cloud::settings_changed(app);
            }
        }
        Ok(_) => {
            state.policy.failure_logged.store(false, Ordering::SeqCst);
            log::warn!("The launcher policy from {url} is not a JSON object, so the previous one stays.");
        }
        Err(e) if !state.policy.failure_logged.swap(true, Ordering::SeqCst) => {
            log::warn!("Could not load the launcher policy: {e}")
        }
        Err(e) => log::info!("Could not load the launcher policy: {e}"),
    }
}

// Loads the launcher policy in the background.
pub(crate) fn spawn_refresh(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        refresh(&app).await;
    });
}

// Starts the background loop that loads the policy now and again every hour.
pub(crate) fn start(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            refresh(&app).await;
            tokio::time::sleep(REFRESH_EVERY).await;
        }
    });
}

// ------------ Usage Check-In ------------
// An anonymous check-in to {api origin}/api/launcher/checkin at start and then every interval the server names: a
// random install id, the version, and the starts and crashes since the last one it took.

const EDITION: &str = "lite";
const CHANNEL: &str = "stable";
const INSTALL_ID_KEY: &str = "installId";
const RECORD_KEY: &str = "checkIn";
const STARTS: &str = "starts";
const CHECK_IN_INTERVAL_MS: i64 = 12 * 60 * 60 * 1000;
const ROUND_EVERY: Duration = Duration::from_secs(10 * 60);
const MAX_USAGE_COUNT: u64 = 1000;
const MAX_REPLY: u64 = 64 * 1024;

static USAGE_ON: AtomicBool = AtomicBool::new(false);
static ROUND_BUSY: AtomicBool = AtomicBool::new(false);
static CHECK_IN_SUPPORTED: AtomicBool = AtomicBool::new(true);
static CHECK_IN_FAILURE_LOGGED: AtomicBool = AtomicBool::new(false);

struct Usage {
    starts: u64,
    crashes: u64,
}

struct RoundGuard;

impl Drop for RoundGuard {
    // Lets the next round run once this one ends, also when it ends by a panic.
    fn drop(&mut self) {
        ROUND_BUSY.store(false, Ordering::SeqCst);
    }
}

// Tells whether the usage check-in may run: it and Peebify online content are both on, counting a missing one as on.
fn usage_allowed(get: impl Fn(&str) -> Value) -> bool {
    get("behavior.usageCheckIn") != Value::Bool(false) && get("behavior.peebifyContent") != Value::Bool(false)
}

// Builds the check-in body with install id, version, channel, build type, platform, edition and counts.
fn check_in_body(install_id: &str, version: &str, usage: &Usage) -> Value {
    json!({
        "installId": install_id,
        "appVersion": version,
        "channel": CHANNEL,
        "buildType": crate::backend::BUILD_TYPE,
        "platform": std::env::consts::OS,
        "edition": EDITION,
        "starts": usage.starts.min(MAX_USAGE_COUNT),
        "crashes": usage.crashes.min(MAX_USAGE_COUNT),
    })
}

// Tells whether a check-in is due: always for a new version, otherwise once the saved interval has passed.
fn check_in_due(record: &Value, version: &str, now: i64) -> bool {
    if record.get("lastVersion").and_then(Value::as_str) != Some(version) {
        return true;
    }
    let last = record.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
    let interval =
        record.get("intervalMs").and_then(Value::as_i64).filter(|ms| *ms > 0).unwrap_or(CHECK_IN_INTERVAL_MS);
    last == 0 || last > now || now - last >= interval
}

// Returns the interval the server's reply names for the next check-in, or the default.
fn next_interval(reply: &Value) -> i64 {
    reply.get("nextCheckinMs").and_then(Value::as_i64).filter(|ms| *ms > 0).unwrap_or(CHECK_IN_INTERVAL_MS)
}

// Adds one launcher start to the saved check-in record.
fn add_start(record: &mut Map<String, Value>) {
    let starts = record.get(STARTS).and_then(Value::as_u64).unwrap_or(0);
    record.insert(STARTS.to_string(), json!(starts.saturating_add(1)));
}

// Takes the starts a check-in carried off the saved record, keeping any counted while it was out.
fn forget_starts(record: &mut Map<String, Value>, carried: u64) {
    let starts = record.get(STARTS).and_then(Value::as_u64).unwrap_or(0);
    record.insert(STARTS.to_string(), json!(starts.saturating_sub(carried)));
}

// Notes in the saved record when and from which version the server last answered, with its interval when it gave one.
fn stamp(record: &mut Map<String, Value>, now: i64, version: &str, interval: Option<i64>) {
    record.insert("lastAt".to_string(), json!(now));
    record.insert("lastVersion".to_string(), json!(version));
    if let Some(interval) = interval {
        record.insert("intervalMs".to_string(), json!(interval));
    }
}

// Changes the saved check-in record in the config, saving only when it really changed.
fn change_record(config: &Arc<LauncherConfig>, change: impl FnOnce(&mut Map<String, Value>)) {
    config.update(RECORD_KEY, |slot| {
        let mut record = slot.as_object().cloned().unwrap_or_default();
        change(&mut record);
        let next = Value::Object(record);
        let changed = *slot != next;
        *slot = next;
        changed
    });
}

// Returns the install id the check-in sends, making and saving a random one the first time.
fn ensure_install_id(config: &Arc<LauncherConfig>) -> String {
    if let Value::String(id) = config.get(INSTALL_ID_KEY) {
        if (16..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return id;
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    config.set(INSTALL_ID_KEY, json!(id));
    id
}

// Returns the install id that names shader uploads, only while usage and crash reports and online content are on.
pub(crate) fn upload_install_id(app: &App) -> Option<String> {
    let state = app.try_backend()?;
    usage_allowed(|key| state.config.get(key)).then(|| ensure_install_id(&state.config))
}

// Posts a JSON body and returns the status with the parsed reply, or null when the reply is not JSON.
async fn post_json(url: &str, body: &Value) -> Result<(u16, Value), String> {
    let response = http::client()
        .post(url)
        .header("Accept", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    http::note_reachable();
    let text = http::read_text_capped(response, url, MAX_REPLY).await.unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

// Logs a failed check-in as a warning the first time in a row and quietly after that.
fn note_check_in_failure(detail: &str) {
    if CHECK_IN_FAILURE_LOGGED.swap(true, Ordering::SeqCst) {
        log::info!("The usage check-in failed again: {detail}");
    } else {
        log::warn!("The usage check-in failed: {detail}");
    }
}

// Sends the check-in when due, saving when to send the next and taking what it carried off the counts.
async fn check_in(config: &Arc<LauncherConfig>) {
    if !CHECK_IN_SUPPORTED.load(Ordering::SeqCst) {
        return;
    }
    let now = chrono::Utc::now().timestamp_millis();
    let record = config.get(RECORD_KEY);
    if !check_in_due(&record, host::VERSION, now) {
        return;
    }
    let starts = record.get(STARTS).and_then(Value::as_u64).unwrap_or(0);
    let marks = crash_marks();
    let usage = Usage { starts, crashes: marks.len() as u64 };
    let body = check_in_body(&ensure_install_id(config), host::VERSION, &usage);
    match post_json(&format!("{}/api/launcher/checkin", api_origin()), &body).await {
        Ok((200, reply)) => {
            CHECK_IN_FAILURE_LOGGED.store(false, Ordering::SeqCst);
            let interval = next_interval(&reply);
            change_record(config, |record| {
                stamp(record, now, host::VERSION, Some(interval));
                forget_starts(record, starts);
            });
            clear_crash_marks(&marks);
        }
        Ok((404 | 501, _)) => {
            CHECK_IN_SUPPORTED.store(false, Ordering::SeqCst);
            log::info!("This server does not take usage check-ins, so none are sent until the next start.");
        }
        Ok((429, _)) => change_record(config, |record| stamp(record, now, host::VERSION, None)),
        Ok((status, _)) => note_check_in_failure(&format!("HTTP {status}")),
        Err(e) => note_check_in_failure(&e),
    }
}

// Checks in when due and sends the saved crash reports, or drops every count and report while the check-in is off.
async fn usage_round(app: &App) {
    let Some(state) = app.try_backend() else {
        return;
    };
    if ROUND_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let _guard = RoundGuard;
    let allowed = usage_allowed(|key| state.config.get(key));
    USAGE_ON.store(allowed, Ordering::SeqCst);
    if !allowed {
        change_record(&state.config, |record| forget_starts(record, u64::MAX));
        clear_crash_marks(&crash_marks());
        drop_saved_reports();
        return;
    }
    if !http::is_online_cached() {
        return;
    }
    check_in(&state.config).await;
    send_crash_reports().await;
}

// Follows a change to the check-in or online content setting at once, then runs a usage round in the background.
pub(crate) fn spawn_usage_round(app: &App) {
    if let Some(state) = app.try_backend() {
        USAGE_ON.store(usage_allowed(|key| state.config.get(key)), Ordering::SeqCst);
    }
    let app = app.clone();
    host::spawn(async move {
        usage_round(&app).await;
    });
}

// Counts this launcher start while the check-in may run, then starts the rounds: now and every ten minutes.
pub(crate) fn start_check_ins(app: &App) {
    let Some(state) = app.try_backend() else {
        return;
    };
    let _ = CRASH_DIR.set(state.user_data.join(CRASH_DIR_NAME));
    let allowed = usage_allowed(|key| state.config.get(key));
    USAGE_ON.store(allowed, Ordering::SeqCst);
    if allowed {
        change_record(&state.config, add_start);
    }
    let app = app.clone();
    host::spawn(async move {
        loop {
            usage_round(&app).await;
            tokio::time::sleep(ROUND_EVERY).await;
        }
    });
}

// ------------ Crash Reports ------------
// The panic hook saves a short report of each panic, without user folders, shares or names, and a mark the check-in
// counts. Reports go to {api origin}/api/launcher/crash with the usage rounds; none is saved or sent while it is off.

const CRASH_DIR_NAME: &str = "crash-reports";
const MARK_EXTENSION: &str = "mark";
const MAX_MARKS: usize = 1000;
const MAX_KEPT: usize = 5;
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_THREAD: usize = 80;
const MAX_MESSAGE: usize = 2000;
const MAX_LOCATION: usize = 300;
const MAX_BACKTRACE: usize = 48 * 1024;
const USER_TOKEN: &str = "<user>";
const PC_TOKEN: &str = "<pc>";
const HOST_TOKEN: &str = "<host>";
const SHARE_TOKEN: &str = "<share>";
const PLACEHOLDERS: [&str; 5] = [logger::PROFILE_TOKEN, USER_TOKEN, PC_TOKEN, HOST_TOKEN, SHARE_TOKEN];

static CRASH_DIR: OnceLock<PathBuf> = OnceLock::new();
static CRASHES_SUPPORTED: AtomicBool = AtomicBool::new(true);

// Cuts a text to at most the given number of characters.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => text[..cut].to_string(),
        None => text.to_string(),
    }
}

// Returns where the path segment starting at a byte position ends: at a separator, quote, space, colon or bracket.
fn segment_end(text: &str, from: usize) -> usize {
    text[from..]
        .find(|c: char| matches!(c, '\\' | '/' | '"' | '\'' | ' ' | '\n' | '\r' | '\t' | ':' | ')' | ']'))
        .map_or(text.len(), |len| from + len)
}

// Counts the path separators starting at a byte position.
fn separators_at(bytes: &[u8], from: usize) -> usize {
    bytes[from.min(bytes.len())..].iter().take_while(|b| matches!(**b, b'\\' | b'/')).count()
}

// Tells whether a path can begin at a byte position: at the start of the text or after a space, quote or bracket.
fn path_starts_at(bytes: &[u8], at: usize) -> bool {
    at == 0 || matches!(bytes[at - 1], b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'(' | b'[' | b'=' | b',')
}

// Hides each user folder in a text: a drive's Users\<name> becomes the profile placeholder, elsewhere just the name.
fn hide_user_folders(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut search) = (0, 0);
    while let Some(found) = lower[search..].find("users").map(|at| at + search) {
        let after = found + "users".len();
        search = after;
        let mut start = found;
        while start > copied && matches!(bytes[start - 1], b'\\' | b'/') {
            start -= 1;
        }
        let name = after + separators_at(bytes, after);
        let name_end = segment_end(text, name);
        if start == found || name == after || name_end == name {
            continue;
        }
        let drive = start >= copied + 2
            && bytes[start - 1] == b':'
            && bytes[start - 2].is_ascii_alphabetic()
            && (start == 2 || !bytes[start - 3].is_ascii_alphanumeric());
        if drive {
            out.push_str(&text[copied..start - 2]);
            out.push_str(logger::PROFILE_TOKEN);
        } else if &text[found..after] == "Users" || path_starts_at(bytes, start) {
            out.push_str(&text[copied..name]);
            out.push_str(USER_TOKEN);
        } else {
            continue;
        }
        copied = name_end;
        search = name_end;
    }
    out.push_str(&text[copied..]);
    out
}

// Replaces the host and share of each network path (\\host\share, also \\?\UNC\host\share) with placeholders.
fn hide_shares(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut at) = (0, 0);
    while at < bytes.len() {
        let lead = if path_starts_at(bytes, at) { bytes[at..].iter().take_while(|b| **b == b'\\').count() } else { 0 };
        if lead < 2 {
            at += 1;
            continue;
        }
        let mut host = at + lead;
        let mut host_end = segment_end(text, host);
        if matches!(&text[host..host_end], "?" | ".") {
            let next = host_end + separators_at(bytes, host_end);
            let next_end = segment_end(text, next);
            if !text[next..next_end].eq_ignore_ascii_case("unc") {
                at = next.max(at + lead);
                continue;
            }
            host = next_end + separators_at(bytes, next_end);
            host_end = segment_end(text, host);
        }
        if host_end == host {
            at = host.max(at + lead);
            continue;
        }
        let share = host_end + separators_at(bytes, host_end);
        let share_end = segment_end(text, share);
        out.push_str(&text[copied..host]);
        out.push_str(HOST_TOKEN);
        copied = host_end;
        if share > host_end && share_end > share {
            out.push_str(&text[host_end..share]);
            out.push_str(SHARE_TOKEN);
            copied = share_end;
        }
        at = copied;
    }
    out.push_str(&text[copied..]);
    out
}

// Replaces each name of three characters or more anywhere in a text, ignoring ASCII case, never inside a placeholder.
fn hide_names(text: &str, names: &[(&str, &str)]) -> String {
    let mut names: Vec<(&str, &str)> = names
        .iter()
        .map(|(name, token)| (name.trim(), *token))
        .filter(|(name, _)| name.chars().count() >= 3)
        .collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let bytes = text.as_bytes();
    let found_at = |at: usize, word: &str| {
        bytes.get(at..at + word.len()).is_some_and(|part| part.eq_ignore_ascii_case(word.as_bytes()))
            && text.is_char_boundary(at)
            && text.is_char_boundary(at + word.len())
    };
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut at) = (0, 0);
    while at < bytes.len() {
        if let Some(token) = PLACEHOLDERS.iter().find(|token| bytes[at..].starts_with(token.as_bytes())) {
            at += token.len();
            continue;
        }
        match names.iter().find(|(name, _)| found_at(at, *name)) {
            Some((name, token)) => {
                out.push_str(&text[copied..at]);
                out.push_str(token);
                at += name.len();
                copied = at;
            }
            None => at += 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}

// Hides the user's own folder, every other user folder, network shares and the given user and PC names in a text.
fn scrub_with(text: &str, user: &str, pc: &str) -> String {
    let paths = hide_shares(&hide_user_folders(&logger::mask_profile(text)));
    hide_names(&paths, &[(user, USER_TOKEN), (pc, PC_TOKEN)])
}

// Hides user folders, network shares and this PC's Windows user and computer names in a text.
fn scrub(text: &str) -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let pc = std::env::var("COMPUTERNAME").unwrap_or_default();
    scrub_with(text, &user, &pc)
}

// Builds the report the server takes from a panic's thread, place, message and backtrace.
fn crash_report(thread: &str, location: &str, message: &str, backtrace: &str, at_ms: i64) -> Value {
    json!({
        "appVersion": host::VERSION,
        "buildType": crate::backend::BUILD_TYPE,
        "channel": CHANNEL,
        "edition": EDITION,
        "os": format!("Windows build {}", logger::windows_build()),
        "thread": clip(thread, MAX_THREAD),
        "message": clip(&scrub(message), MAX_MESSAGE),
        "location": clip(&scrub(location), MAX_LOCATION),
        "backtrace": clip(&scrub(backtrace), MAX_BACKTRACE),
        "occurredAt": at_ms,
    })
}

// Returns the files in a folder with the given extension.
fn files_in(dir: &Path, extension: &str) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == extension))
        .collect()
}

// Deletes the reports past the newest few and those older than a month, and returns the ones kept, newest first.
fn prune_reports(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(PathBuf, SystemTime)> = files_in(dir, "json")
        .into_iter()
        .filter_map(|path| {
            let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect();
    found.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    let mut kept = Vec::new();
    for (path, modified) in found {
        let stale = modified.elapsed().is_ok_and(|age| age > MAX_AGE);
        if stale || kept.len() >= MAX_KEPT {
            let _ = std::fs::remove_file(&path);
        } else {
            kept.push(path);
        }
    }
    kept
}

// Returns the marks of crashes since the last check-in that carried them, one per crash.
fn crash_marks() -> Vec<PathBuf> {
    CRASH_DIR.get().map(|dir| files_in(dir, MARK_EXTENSION)).unwrap_or_default()
}

// Deletes crash marks once a check-in carried them or the check-in is off.
fn clear_crash_marks(marks: &[PathBuf]) {
    for path in marks {
        let _ = std::fs::remove_file(path);
    }
}

// Deletes every saved crash report, so none made before the check-in was turned off is sent later.
fn drop_saved_reports() {
    for path in CRASH_DIR.get().map(|dir| files_in(dir, "json")).unwrap_or_default() {
        let _ = std::fs::remove_file(path);
    }
}

// Saves a panic's report and a mark for the check-in's crash count while the check-in is on, from the panic hook.
pub(crate) fn record_crash(thread: &str, location: &str, message: &str, backtrace: &str) {
    let Some(dir) = CRASH_DIR.get().filter(|_| USAGE_ON.load(Ordering::SeqCst)) else {
        return;
    };
    let at_ms = chrono::Utc::now().timestamp_millis();
    let report = crash_report(thread, location, message, backtrace, at_ms);
    if fs_util::write_atomic(&dir.join(format!("crash-{at_ms}.json")), report.to_string().as_bytes()).is_err() {
        return;
    }
    if files_in(dir, MARK_EXTENSION).len() < MAX_MARKS {
        let _ = std::fs::write(dir.join(format!("crash-{at_ms}.{MARK_EXTENSION}")), b"");
    }
    prune_reports(dir);
}

// Sends the saved reports oldest first, deleting each one the server took or refused, until one has to wait.
async fn send_crash_reports() {
    let Some(dir) = CRASH_DIR.get() else {
        return;
    };
    if !CRASHES_SUPPORTED.load(Ordering::SeqCst) {
        return;
    }
    let url = format!("{}/api/launcher/crash", api_origin());
    for path in prune_reports(dir).into_iter().rev() {
        let report = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let Some(report) = report.filter(Value::is_object) else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        match post_json(&url, &report).await {
            Ok((200, _)) => {
                log::info!("Sent a crash report from {}.", path.display());
                let _ = std::fs::remove_file(&path);
            }
            Ok((400 | 413, _)) => {
                log::warn!("The server refused a crash report, so it is deleted: {}.", path.display());
                let _ = std::fs::remove_file(&path);
            }
            Ok((404 | 405 | 501, _)) => {
                CRASHES_SUPPORTED.store(false, Ordering::SeqCst);
                log::info!("This server does not take crash reports, so none are sent until the next start.");
                return;
            }
            Ok((status, _)) => {
                log::info!("A crash report waits for later: HTTP {status}");
                return;
            }
            Err(e) => {
                log::info!("A crash report waits for later: {e}");
                return;
            }
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // ------------ API Config Tests ------------

    #[test]
    fn validate_config_needs_only_news() {
        let config = json!({
            "clients": { "wuwa": { "news-notices": { "url": "https://example.com/news.json" } } }
        });
        assert!(validate_config(&config));
        assert!(!validate_config(&json!({ "clients": { "wuwa": {} } })));
    }

    fn cached_api(name: &str, client: &str, age_ms: i64) -> (PathBuf, Arc<ApiConfig>) {
        let dir = std::env::temp_dir().join(format!("peebify-api-config-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = json!({ "clients": { client: { "news-notices": { "url": "https://example.com/news.json" } } } });
        let stamp = chrono::Utc::now().timestamp_millis() - age_ms;
        std::fs::write(
            dir.join(CACHE_FILE_NAME),
            json!({ "config": config, "timestamp": stamp, "etag": "abc" }).to_string(),
        )
        .unwrap();
        let api = ApiConfig::new(&dir);
        api.load_from_cache();
        (dir, api)
    }

    #[test]
    fn load_from_cache_reads_a_stale_file_and_skips_an_invalid_one() {
        let (dir, api) = cached_api("stale", "wuwa", CACHE_DURATION_MS * 2);
        assert!(api.is_loaded());
        assert!(api.should_refresh());
        let news = Some("https://example.com/news.json");
        assert_eq!(api.news_url_for_client(Some("wuwa")).as_deref(), news);
        assert_eq!(api.news_url_for_client(None).as_deref(), news);
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, api) = cached_api("invalid", "osLive", 0);
        assert!(!api.is_loaded());
        assert!(api.should_refresh());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Game Endpoints Tests ------------

    const NOW: i64 = 1_800_000_000;

    fn signing_key(seed: u8) -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
    }

    fn signed_list(key: &ed25519_dalek::SigningKey, serial: u64, expires_at: i64, games: Value) -> (String, String) {
        use base64::Engine;
        use ed25519_dalek::Signer;
        let body = json!({ "schema": 1, "serial": serial, "expiresAt": expires_at, "games": games }).to_string();
        let signature = key.sign(&endpoints_payload(serial, expires_at, body.as_bytes()));
        (body, base64::engine::general_purpose::STANDARD.encode(signature.to_bytes()))
    }

    #[test]
    fn a_signed_list_is_read_and_a_changed_or_foreign_one_is_refused() {
        let key = signing_key(3);
        let keys = [key.verifying_key()];
        let games = json!({ "wuwa": { "gameConfigUrl": "https://cn.kurogame.com/index.json" } });
        let (body, sig) = signed_list(&key, 4, NOW + 3600, games.clone());
        let list = read_endpoints(&body, &sig, &keys, NOW).unwrap();
        assert_eq!((list.serial, list.games.len()), (4, 1));
        let tampered = body.replace("cn.kurogame", "xx.kurogame");
        assert!(read_endpoints(&tampered, &sig, &keys, NOW).unwrap_err().contains("does not verify"));
        let (foreign_body, foreign_sig) = signed_list(&signing_key(4), 4, NOW + 3600, games);
        assert!(read_endpoints(&foreign_body, &foreign_sig, &keys, NOW).is_err());
        assert!(read_endpoints(&body, "not base64!", &keys, NOW).is_err());
    }

    #[test]
    fn an_expired_or_far_off_list_is_refused() {
        let key = signing_key(5);
        let keys = [key.verifying_key()];
        let (body, sig) = signed_list(&key, 2, NOW - 1, json!({}));
        assert!(read_endpoints(&body, &sig, &keys, NOW).unwrap_err().contains("expired"));
        let (body, sig) = signed_list(&key, 2, NOW + ENDPOINTS_MAX_AHEAD_SECS + 60, json!({}));
        assert!(read_endpoints(&body, &sig, &keys, NOW).unwrap_err().contains("too long"));
    }

    #[test]
    fn an_older_serial_is_refused_and_only_a_newer_one_replaces() {
        let list = |serial| Endpoints { serial, expires_at: NOW, games: Map::new() };
        assert!(endpoints_take(7, Some(&list(7)), &list(6)).is_err());
        assert_eq!(endpoints_take(7, Some(&list(7)), &list(7)), Ok(false));
        assert_eq!(endpoints_take(7, Some(&list(7)), &list(8)), Ok(true));
        assert_eq!(endpoints_take(7, None, &list(7)), Ok(true));
        assert!(endpoints_take(9, None, &list(8)).is_err());
    }

    #[test]
    fn only_built_in_keys_on_their_publishers_hosts_are_kept() {
        let key = signing_key(6);
        let games = json!({
            "wuwa": { "gameConfigUrl": "https://x.kurogame.com/i.json", "madeUpUrl": "https://kurogame.com/" },
            "nte": { "nteBranch": "PC_150", "nteAppId": "12 34" },
            "dna": { "dnaCdns": [] }
        });
        let (body, sig) = signed_list(&key, 1, NOW + 60, games);
        let list = read_endpoints(&body, &sig, &[key.verifying_key()], NOW).unwrap();
        assert_eq!(list.games["wuwa"], json!({ "gameConfigUrl": "https://x.kurogame.com/i.json" }));
        assert_eq!(list.games["nte"], json!({ "nteBranch": "PC_150" }));
        assert!(!list.games.contains_key("dna"));

        assert!(endpoint_allowed("gameConfigUrl", "https://prod-cn-alicdn-gamestarter.kurogame.com/a/index.json"));
        assert!(endpoint_allowed("gameConfigUrl", "https://kurogame.com/index.json"));
        assert!(endpoint_allowed("gf2ConfigUrl", "https://gf2-launcher-jp.haoplay.com/flexible_config?version=1.0.2"));
        for refused in [
            "https://evilkurogame.com/index.json",
            "https://kurogame.com.evil.example/index.json",
            "http://prod.kurogame.com/index.json",
            "https://user@prod.kurogame.com/index.json",
            "https://prod.kurogame.com:8443/index.json",
            "https://sg-hyp-api.hoyoverse.com/x",
        ] {
            assert!(!endpoint_allowed("gameConfigUrl", refused), "{refused}");
        }
        assert!(endpoint_allowed("hypApiUrl", "https://hyp-api.mihoyo.com/hyp/hyp-connect/api"));
        assert!(endpoint_allowed("nteBranch", "PC_140") && !endpoint_allowed("nteBranch", "../PC"));
        assert!(!endpoint_allowed("executableName", "HTGame.exe"));
    }

    #[test]
    fn the_built_in_endpoint_keys_decode() {
        assert_eq!(endpoint_keys().len(), ENDPOINT_PUBLIC_KEYS.len());
    }

    #[test]
    fn the_daily_check_waits_for_its_day_but_never_less_than_the_first_wait() {
        let day = ENDPOINTS_EVERY_MS;
        assert_eq!(endpoints_wait(0, NOW * 1000), ENDPOINTS_FIRST_WAIT);
        assert_eq!(endpoints_wait(NOW * 1000, NOW * 1000).as_millis(), day as u128);
        assert_eq!(endpoints_wait(NOW * 1000 + 5, NOW * 1000), ENDPOINTS_FIRST_WAIT);
    }

    #[test]
    fn a_left_over_overrides_file_is_deleted() {
        let dir = std::env::temp_dir().join(format!("pb-old-overrides-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(OLD_OVERRIDES_FILE), "{}").unwrap();
        drop_old_overrides(&dir);
        assert!(!dir.join(OLD_OVERRIDES_FILE).exists());
        drop_old_overrides(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Launcher Policy Tests ------------

    #[test]
    fn only_the_shader_switches_are_kept_and_they_default_to_on() {
        let policy = Policy::new();
        assert!(policy.shader_recorder("zzz"), "the recorder is on until the policy turns it off");
        assert!(policy.shader_sharing(), "sharing is on until the policy turns it off");
        assert!(policy.adopt(json!({
            "features": { "shaderRecorder": true, "clipRecording": false },
            "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false },
            "minimumVersion": "9.9.9"
        })));
        assert_eq!(
            *policy.inner.read(),
            Some(json!({ "features": { "shaderRecorder": true }, "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false } }))
        );
        assert!(!policy.shader_recorder("hsr") && policy.shader_recorder("zzz"));
        assert!(!policy.shader_sharing());
        assert!(policy.adopt(json!({ "features": { "shaderRecorder": false } })));
        assert!(!policy.shader_recorder("zzz") && policy.shader_sharing());
        assert!(policy.traversal_fix("zzz"), "the traversal fix has its own switches");
        assert!(policy.adopt(json!({ "shaders": { "traversalBlocked": ["wuwa"] }, "clipRecording": false })));
        assert!(!policy.traversal_fix("wuwa") && policy.traversal_fix("nte") && policy.shader_recorder("wuwa"));
        assert!(policy.adopt(json!({ "features": { "traversalFix": false } })));
        assert!(!policy.traversal_fix("nte"));
    }

    #[test]
    fn adopt_reports_only_a_change_to_the_shader_switches() {
        let policy = Policy::new();
        assert!(!policy.adopt(json!([1, 2])));
        assert!(policy.inner.read().is_none());
        assert!(policy.adopt(json!({ "shaders": { "sharing": true } })));
        assert!(!policy.adopt(json!({ "shaders": { "sharing": true }, "minimumVersion": "4.9.1" })));
        assert!(policy.adopt(json!({ "shaders": { "sharing": false } })));
    }

    // ------------ Usage Check-In Tests ------------

    fn lookup_in(values: Value) -> impl Fn(&str) -> Value {
        move |key: &str| values.get(key).cloned().unwrap_or(Value::Null)
    }

    #[test]
    fn a_check_in_names_lite_and_carries_nothing_about_an_account_or_pc() {
        let usage = Usage { starts: 3, crashes: 5000 };
        let body = check_in_body("0123456789abcdef0123456789abcdef", "5.1.1", &usage);
        let mut keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["appVersion", "buildType", "channel", "crashes", "edition", "installId", "platform", "starts"]
        );
        assert_eq!(body["edition"], json!("lite"));
        assert_eq!(body["channel"], json!("stable"));
        assert_eq!(body["starts"], json!(3));
        assert_eq!(body["crashes"], json!(MAX_USAGE_COUNT));
    }

    #[test]
    fn the_check_in_needs_both_its_own_switch_and_online_content() {
        assert!(usage_allowed(lookup_in(json!({}))));
        assert!(usage_allowed(lookup_in(json!({ "behavior.usageCheckIn": true, "behavior.peebifyContent": true }))));
        assert!(!usage_allowed(lookup_in(json!({ "behavior.usageCheckIn": false }))));
        assert!(!usage_allowed(lookup_in(json!({ "behavior.peebifyContent": false }))));
    }

    #[test]
    fn a_check_in_is_due_for_a_new_version_or_after_its_interval() {
        let now = 100 * CHECK_IN_INTERVAL_MS;
        assert!(check_in_due(&Value::Null, "5.1.1", now));
        let record = json!({ "lastAt": now - 1000, "lastVersion": "5.1.1", "intervalMs": 60_000 });
        assert!(!check_in_due(&record, "5.1.1", now));
        assert!(check_in_due(&record, "5.1.2", now), "a new version checks in at once");
        assert!(check_in_due(&record, "5.1.1", now + 60_000));
        assert!(check_in_due(&json!({ "lastAt": now + 1, "lastVersion": "5.1.1" }), "5.1.1", now));
        let unset = json!({ "lastAt": now - 1000, "lastVersion": "5.1.1" });
        assert!(!check_in_due(&unset, "5.1.1", now + CHECK_IN_INTERVAL_MS - 2000));
        assert_eq!(next_interval(&json!({ "nextCheckinMs": 3_600_000 })), 3_600_000);
        assert_eq!(next_interval(&json!({ "nextCheckinMs": -5 })), CHECK_IN_INTERVAL_MS);
    }

    #[test]
    fn a_check_in_takes_off_only_the_starts_it_carried() {
        let mut record = Map::new();
        add_start(&mut record);
        add_start(&mut record);
        let carried = record[STARTS].as_u64().unwrap();
        add_start(&mut record);
        forget_starts(&mut record, carried);
        assert_eq!(record[STARTS], json!(1), "a start counted while the check-in was out stays");
        stamp(&mut record, 42, "5.1.1", Some(60_000));
        let stamped = json!({ "starts": 1, "lastAt": 42, "lastVersion": "5.1.1", "intervalMs": 60_000 });
        assert_eq!(Value::Object(record.clone()), stamped);
        stamp(&mut record, 43, "5.1.1", None);
        assert_eq!(record["intervalMs"], json!(60_000), "a refusal keeps the interval");
        forget_starts(&mut record, u64::MAX);
        assert_eq!(record[STARTS], json!(0));
    }

    // ------------ Crash Reports Tests ------------

    #[test]
    fn user_folders_are_hidden_in_every_form() {
        assert_eq!(
            hide_user_folders(r"at C:\Users\Alice\.cargo\registry\src\lib.rs:10:5"),
            r"at %USERPROFILE%\.cargo\registry\src\lib.rs:10:5"
        );
        let escaped = "D:/users/bob/x and C:\\\\Users\\\\Carol\\\\y";
        assert_eq!(hide_user_folders(escaped), "%USERPROFILE%/x and %USERPROFILE%\\\\y");
        assert_eq!(hide_user_folders(r"src\backend\users\mod.rs"), r"src\backend\users\mod.rs");
        assert_eq!(hide_user_folders(r"no users here, C:\Users\"), r"no users here, C:\Users\");
        assert_eq!(hide_user_folders("Users"), "Users");
        assert_eq!(hide_user_folders("é C:\\Users\\Zoë\\a"), "é %USERPROFILE%\\a");
        assert_eq!(hide_user_folders("/Users/dana/lib.rs"), "/Users/<user>/lib.rs");
        assert_eq!(hide_user_folders(r"\\nas\c$\Users\erin\a"), r"\\nas\c$\Users\<user>\a");
        assert_eq!(hide_user_folders(r"\\?\C:\Users\Finn\a"), r"\\?\%USERPROFILE%\a");
        assert_eq!(hide_user_folders(r"open /users/gail/x"), r"open /users/<user>/x");
    }

    #[test]
    fn network_shares_are_hidden_but_local_and_device_paths_are_kept() {
        assert_eq!(hide_shares(r"open \\fileserver\team$\x.dll"), r"open \\<host>\<share>\x.dll");
        assert_eq!(hide_shares(r#"at "\\\\nas\\games\\a""#), r#"at "\\\\<host>\\<share>\\a""#);
        assert_eq!(hide_shares(r"\\?\UNC\nas\games\a"), r"\\?\UNC\<host>\<share>\a");
        assert_eq!(hide_shares(r"(\\nas)"), r"(\\<host>)");
        let local = r"\\?\C:\Games\a and \\.\pipe\x and C:\\Games\\a";
        assert_eq!(hide_shares(local), local);
    }

    #[test]
    fn the_user_and_pc_names_are_hidden_anywhere_unless_too_short() {
        let text = r"user Alice on ALICE-PC: D:\Games\alice-pc\x.log, \\alice-pc\share";
        assert_eq!(
            scrub_with(text, "Alice", "ALICE-PC"),
            r"user <user> on <pc>: D:\Games\<pc>\x.log, \\<host>\<share>"
        );
        assert_eq!(scrub_with(r"Bo at D:\Games", "Bo", "PC"), r"Bo at D:\Games");
        assert_eq!(scrub_with(r"C:\Users\User\a, the user", "User", ""), r"%USERPROFILE%\a, the <user>");
        assert_eq!(hide_names("Zoë ZOË", &[("Zoë", USER_TOKEN)]), "<user> ZOË");
    }

    #[test]
    fn a_crash_report_has_the_server_shape_and_names_no_user_folder() {
        let backtrace = format!(r"C:\Users\Alice\src\a.rs {}", "frame\n".repeat(20_000));
        let (location, message) = (r"C:\Users\Alice\src\lib.rs:1:1", r"failed at C:\Users\Alice\file");
        let report = crash_report("main", location, message, &backtrace, 1);
        let mut keys: Vec<&str> = report.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "appVersion", "backtrace", "buildType", "channel", "edition", "location", "message", "occurredAt", "os",
                "thread"
            ]
        );
        let text = report.to_string();
        assert!(text.len() < 64 * 1024, "{} bytes", text.len());
        assert!(!text.contains("Alice"));
        assert_eq!(report["edition"], json!("lite"));
        assert_eq!(report["channel"], json!("stable"));
        assert_eq!(report["appVersion"], json!(host::VERSION));
        assert_eq!(report["occurredAt"], json!(1));
    }

    #[test]
    fn only_the_newest_reports_are_kept_and_marks_outlive_them() {
        let dir = std::env::temp_dir().join(format!("pb-lite-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for at in 0..(MAX_KEPT + 3) {
            std::fs::write(dir.join(format!("crash-{at}.json")), "{}").unwrap();
            std::fs::write(dir.join(format!("crash-{at}.{MARK_EXTENSION}")), "").unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        let kept = prune_reports(&dir);
        assert_eq!(kept.len(), MAX_KEPT);
        assert_eq!(kept[0], dir.join(format!("crash-{}.json", MAX_KEPT + 2)));
        let marks = files_in(&dir, MARK_EXTENSION);
        assert_eq!(marks.len(), MAX_KEPT + 3);
        clear_crash_marks(&marks);
        assert!(files_in(&dir, MARK_EXTENSION).is_empty());
        assert_eq!(files_in(&dir, "json").len(), MAX_KEPT);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
