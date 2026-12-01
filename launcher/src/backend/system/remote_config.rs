// ------------ Remote Config ------------
// Where the launcher's server lives and whether Peebify online content is on, the per-game feed addresses the
// server's policy can set, and the policy's shader switches.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http};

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

// ------------ Game Overrides ------------
// Per-game feed addresses, branch keys and launcher ids peebify.net's policy can set, so a moved feed is fixed without
// a release. Used only while Peebify online content is on; the last values are kept on disk for offline starts.

const FILE_NAME: &str = "game-overrides.json";
const MAX_ID: usize = 32;
const MAX_KEY: usize = 48;
const MAX_TOKEN: usize = 64;
const MAX_URL: usize = 512;
const MAX_LIST: usize = 16;

static HELD: RwLock<Option<Value>> = RwLock::new(None);
static ALLOWED: AtomicBool = AtomicBool::new(true);

// Turns the overrides on or off to follow the Peebify online content setting.
pub(crate) fn allow(on: bool) {
    if ALLOWED.swap(on, Ordering::SeqCst) != on {
        log::info!("Game overrides {}.", if on { "apply again" } else { "are off with Peebify online content" });
    }
}

// Tells whether a game id or key name is short and plain enough to keep.
fn plain_name(name: &str, max: usize, extra: &[char]) -> bool {
    !name.is_empty() && name.len() <= max && name.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

// Tells whether a text value suits its key: an https address for keys ending in Url or Urls, a short token otherwise.
fn valid_text(key: &str, text: &str) -> bool {
    if key.ends_with("Url") || key.ends_with("Urls") {
        text.len() <= MAX_URL
            && text.starts_with("https://")
            && url::Url::parse(text).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some())
    } else {
        plain_name(text, MAX_TOKEN, &['_', '-', '.'])
    }
}

// Keeps a value that is a valid text or a list of valid texts, or nothing.
fn clean_value(key: &str, value: &Value) -> Option<Value> {
    match value {
        Value::String(text) => valid_text(key, text).then(|| value.clone()),
        Value::Array(items) => {
            let kept: Vec<Value> = items
                .iter()
                .filter(|item| item.as_str().is_some_and(|text| valid_text(key, text)))
                .take(MAX_LIST)
                .cloned()
                .collect();
            (!kept.is_empty()).then_some(Value::Array(kept))
        }
        _ => None,
    }
}

// Returns the overrides with every malformed game, key and value left out.
fn clean(raw: &Value) -> Value {
    let mut games = Map::new();
    for (game, keys) in raw.as_object().into_iter().flatten() {
        if !plain_name(game, MAX_ID, &['-', '_']) {
            continue;
        }
        let kept: Map<String, Value> = keys
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| plain_name(key, MAX_KEY, &[]))
            .filter_map(|(key, value)| Some((key.clone(), clean_value(key, value)?)))
            .collect();
        if !kept.is_empty() {
            games.insert(game.clone(), Value::Object(kept));
        }
    }
    Value::Object(games)
}

// Loads the overrides saved by an earlier run, so an offline start keeps them.
pub(crate) fn seed(user_data: &Path) {
    let Ok(bytes) = std::fs::read(user_data.join(FILE_NAME)) else {
        return;
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(saved) => {
            let saved = clean(&saved);
            if saved.as_object().is_some_and(|games| !games.is_empty()) {
                log::info!("Using the saved game overrides until the policy loads: {saved}");
            }
            *HELD.write() = Some(saved);
        }
        Err(e) => log::warn!("The saved game overrides can't be read: {e}"),
    }
}

// Takes the overrides from a freshly loaded launcher policy and saves them when they changed.
pub(crate) fn adopt(user_data: &Path, policy: &Value) {
    let next = clean(policy.get("gameOverrides").unwrap_or(&Value::Null));
    let mut held = HELD.write();
    if held.as_ref() == Some(&next) {
        return;
    }
    log::info!("Game overrides from the policy: {next}");
    if let Err(e) = fs_util::write_atomic(&user_data.join(FILE_NAME), next.to_string().as_bytes()) {
        log::warn!("Could not save the game overrides: {e}");
    }
    *held = Some(next);
}

// Returns the value the policy sets for a game's key, or nothing while online content is off.
fn lookup(game_id: &str, key: &str) -> Option<Value> {
    if !ALLOWED.load(Ordering::SeqCst) {
        return None;
    }
    HELD.read().as_ref()?.get(game_id)?.get(key).cloned()
}

// Returns the text the policy sets for a game's key, or nothing when it sets none.
pub(crate) fn text(game_id: &str, key: &str) -> Option<String> {
    lookup(game_id, key)?.as_str().map(str::to_string)
}

// Returns the list the policy sets for a game's key, taking a single text as a list of one, or nothing.
pub(crate) fn list(game_id: &str, key: &str) -> Option<Vec<String>> {
    match lookup(game_id, key)? {
        Value::String(text) => Some(vec![text]),
        Value::Array(items) => Some(items.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        _ => None,
    }
}

// ------------ Launcher Policy ------------
// The shader switches of peebify.net's launcher policy (whether the recorder may run and whether shaders are shared),
// plus its game overrides. Read at start, on reconnect and every hour, only while Peebify online content is on.

const SHADER_KEYS: [(&str, &str); 3] =
    [("features", "shaderRecorder"), ("shaders", "recorderBlocked"), ("shaders", "sharing")];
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
            crate::backend::system::remote_config::adopt(&state.user_data, &value);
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

    // ------------ Game Overrides Tests ------------

    #[test]
    fn only_plain_names_and_safe_values_are_kept() {
        let raw = json!({
            "nte": {
                "nteBranch": "PC_150",
                "nteResUrls": ["https://a.example/clientRes", "http://b.example/clientRes", 7],
                "nteLauncherUrls": ["http://only.example"],
                "nteAppId": "30 01",
                "bad-key": "x",
            },
            "wuwa": { "gameConfigUrl": "https://cdn.example/index.json" },
            "../up": { "nteBranch": "PC_150" },
            "hsr": "not a map",
        });
        assert_eq!(
            clean(&raw),
            json!({
                "nte": { "nteBranch": "PC_150", "nteResUrls": ["https://a.example/clientRes"] },
                "wuwa": { "gameConfigUrl": "https://cdn.example/index.json" },
            })
        );
        assert_eq!(clean(&Value::Null), json!({}));
        assert_eq!(clean(&json!({ "nte": { "gf2ConfigUrl": "javascript:alert(1)" } })), json!({}));
    }

    #[test]
    fn a_policy_without_overrides_clears_the_saved_ones() {
        let dir = std::env::temp_dir().join(format!("pb-overrides-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let game = json!({ "nteBranch": "PC_150", "nteResUrls": "https://a.example" });
        adopt(&dir, &json!({ "gameOverrides": { "overrides-test": game } }));
        assert_eq!(text("overrides-test", "nteBranch").as_deref(), Some("PC_150"));
        assert_eq!(list("overrides-test", "nteResUrls"), Some(vec!["https://a.example".to_string()]));
        assert_eq!(text("overrides-test", "nteResUrls").as_deref(), Some("https://a.example"));
        assert_eq!(text("overrides-test", "missing"), None);
        *HELD.write() = None;
        seed(&dir);
        assert_eq!(text("overrides-test", "nteBranch").as_deref(), Some("PC_150"), "the saved copy is read back");
        allow(false);
        assert_eq!(text("overrides-test", "nteBranch"), None, "nothing applies while online content is off");
        allow(true);
        adopt(&dir, &json!({ "minimumVersion": "5.0.0" }));
        assert_eq!(text("overrides-test", "nteBranch"), None);
        assert_eq!(std::fs::read_to_string(dir.join(FILE_NAME)).unwrap(), "{}");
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
}
