// ------------ Mod Tools Updates ------------
// Installs and updates the XXMI packages once mod support is on: release checks when the launcher opens and every 12
// hours, signature and checksum checks on each download, and holding an install back while a modded game runs.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::downloads::extract::{resolve_7z_binary, run_7z_extract};
use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::{fs_util, http}};
use super::install::{
    disable_shaderfixes_extras, download_to, finish_variant, merge_dir, package_looks_installed, run_update_commands, supported_variants,
    try_lock_variant, unwrap_single_dir, xcmd_path,
};
use super::loader::loader_active;
use super::{forget_version, installed_versions, package_dir, record_version, repo_for, root, CORE_FILES, CORE_KEY, D3DX_BACKUP};

pub const STATE_FILE: &str = "update-state.json";
pub const STAGING_DIR: &str = ".staging";
const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
const OFFLINE: &str = "offline";
const RATE_LIMIT_FALLBACK_SECS: i64 = 30 * 60;

const SPECTRUM_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEYac352uRGKZh6LOwK0fVDW/TpyECEfnRtUp+bP2PJPP63SWOkJ3a/d9pAnPfYezRVJ1hWjZtpRTT8HEAN/b4mWpJvqO43SAEV/1Q6vz9Rk/VvRV3jZ6B/tmqVnIeHKEb";
const GIMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAET5SWORxEdlJ3RXWIFiuwMX6oyZedz+DgaxtsbpWyxNQJDgIDj4uKLLJlvhRNpnkFEuQntgJKzJs0SpASBEguPOTE7VSnmp+x5uyDmsQsWzsRSAZip++a02jqR/K2j18H";
const ZZMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEb11GjbKQS6SmRe8TcIc5VMu5Ob3moo5v2YeD+s53xEe4bVPGcToUNLu3Jgqo0OwWZ4RsNy1nR0HId6pR09HedyEMifxebsyPT3T5PH82QozEXHQlTDySklWUfGItoOdf";
const HIMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEeigvK7REsX3f/vb+RRuFkZt/6VRbykI2oQcEU3IiI3N9s6jWqKkxAE2cTC9wKXDlkeSzlHjPxgzrTrKdqwkFzROMjw5T2LixFB5BYaT633aU/cCiHDbArIJ46+GrqemG";

const PUBLIC_KEYS: [(&str, &str); 7] = [
    ("xxmi", SPECTRUM_KEY),
    ("gimi", GIMI_KEY),
    ("srmi", SPECTRUM_KEY),
    ("zzmi", ZZMI_KEY),
    ("wwmi", SPECTRUM_KEY),
    ("himi", HIMI_KEY),
    ("efmi", SPECTRUM_KEY),
];

pub static UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PENDING: AtomicBool = AtomicBool::new(false);
static WAITING_LOGGED: AtomicBool = AtomicBool::new(false);
static INSTALLING_NEW: AtomicBool = AtomicBool::new(false);
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageState {
    pub etag: Option<String>,
    pub latest_tag: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub signature: Option<String>,
    pub retry_after: Option<i64>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateState {
    pub packages: BTreeMap<String, PackageState>,
    pub integrity: BTreeMap<String, String>,
}

static STATE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Reads the update state file, treating a damaged file as empty.
fn load_state(root: &Path) -> Result<UpdateState, String> {
    let Some(stored) = super::fs_util::read_json_store(&root.join(STATE_FILE))? else {
        return Ok(UpdateState::default());
    };
    Ok(serde_json::from_value(stored).unwrap_or_else(|e| {
        log::warn!("xxmi: {STATE_FILE} could not be parsed ({e}), so it is read as empty");
        UpdateState::default()
    }))
}

// Reads the update state under the state lock.
fn current_state(root: &Path) -> Result<UpdateState, String> {
    let _guard = STATE_LOCK.lock();
    load_state(root)
}

// Writes the update state file atomically.
fn write_state(root: &Path, state: &UpdateState) -> Result<(), String> {
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    fs_util::write_atomic(&root.join(STATE_FILE), text.as_bytes())
}

// Reads, changes and saves the update state under the lock so concurrent writers lose nothing.
fn update_state(root: &Path, change: impl FnOnce(&mut UpdateState)) -> Result<(), String> {
    let _guard = STATE_LOCK.lock();
    let mut state = load_state(root)?;
    change(&mut state);
    write_state(root, &state)
}

// Changes one package's saved release check, logging rather than failing when it cannot be saved.
fn update_package(root: &Path, package: &str, change: impl FnOnce(&mut PackageState)) {
    if let Err(e) = update_state(root, |state| {
        change(state.packages.entry(package.to_string()).or_default())
    }) {
        log::warn!("xxmi: could not record the {package} release check: {e}");
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub asset_name: String,
    pub download_url: String,
    pub signature: Option<String>,
}

// Returns the current time in Unix seconds.
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// Returns the last release seen for a package, or nothing when none was saved.
fn cached_release(state: &PackageState) -> Option<Release> {
    Some(Release {
        tag: state.latest_tag.clone()?,
        asset_name: state.asset_name.clone()?,
        download_url: state.asset_url.clone()?,
        signature: state.signature.clone(),
    })
}

// Reads the publisher's base64 signature out of a release's notes, or nothing when absent.
pub fn parse_signature(body: &str) -> Option<String> {
    static PATTERN: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?m)^## Signature[\r\n]+- ((?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{4}|[A-Za-z0-9+/]{3}=|[A-Za-z0-9+/]{2}==))\s*$",
        )
        .expect("signature pattern")
    });
    pattern
        .captures(body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

// Reads a GitHub release's tag, package zip, download link and signature.
pub fn parse_release(package: &str, text: &str) -> Result<Release, String> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| format!("Invalid release JSON for {package}: {e}"))?;

    let tag = json
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("No tag_name in the latest {package} release"))?
        .to_string();

    let assets = json
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("No assets in the latest {package} release"))?;

    let asset = assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .map(|n| {
                    let lower = n.to_ascii_lowercase();
                    lower.ends_with(".zip") && lower.contains("package")
                })
                .unwrap_or(false)
        })
        .ok_or_else(|| format!("The latest {package} release has no package zip"))?;

    let asset_name = asset
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let download_url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("The {package} package asset has no download URL"))?
        .to_string();
    let signature = json
        .get("body")
        .and_then(Value::as_str)
        .and_then(parse_signature);

    Ok(Release {
        tag,
        asset_name,
        download_url,
        signature,
    })
}

// Returns when GitHub allows release checks again, falling back to half an hour from now.
fn rate_limit_reset(headers: &reqwest::header::HeaderMap) -> i64 {
    if let Some(secs) = http::retry_after_secs(headers) {
        return now() + secs as i64;
    }
    headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|reset| *reset > now())
        .unwrap_or_else(|| now() + RATE_LIMIT_FALLBACK_SECS)
}

// Asks GitHub for a package's latest release, using the cached one when unchanged or rate limited.
pub async fn check_package(root: &Path, package: &str) -> Result<Release, String> {
    let repo = repo_for(package).ok_or_else(|| format!("Unknown mod package \"{package}\""))?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");

    let entry = current_state(root)?
        .packages
        .remove(package)
        .unwrap_or_default();

    if let Some(until) = entry.retry_after.filter(|until| *until > now()) {
        if let Some(cached) = cached_release(&entry) {
            log::info!(
                "xxmi: GitHub is rate limited for {} more s, using the cached {package} release",
                until - now()
            );
            return Ok(cached);
        }
        return Err(format!(
            "GitHub is rate limiting release checks for another {} minutes.",
            ((until - now()) / 60).max(1)
        ));
    }

    let mut request = http::client()
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = entry.etag.as_deref().filter(|e| !e.is_empty()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();

    match status {
        304 => {
            update_package(root, package, |stored| stored.retry_after = None);
            cached_release(&entry).ok_or_else(|| format!("GitHub said the {package} release was unchanged, but nothing was cached."))
        }
        200 => {
            let etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let text = http::read_text_capped(response, &url, http::MAX_FEED_RESPONSE).await?;
            let release = parse_release(package, &text)?;
            update_package(root, package, |stored| {
                stored.etag = etag;
                stored.latest_tag = Some(release.tag.clone());
                stored.asset_name = Some(release.asset_name.clone());
                stored.asset_url = Some(release.download_url.clone());
                stored.signature = release.signature.clone();
                stored.retry_after = None;
            });
            log::info!(
                "xxmi: {package} {} resolves to asset \"{}\"",
                release.tag,
                release.asset_name
            );
            Ok(release)
        }
        403 | 429 => {
            let until = rate_limit_reset(response.headers());
            update_package(root, package, |stored| stored.retry_after = Some(until));
            let cached = cached_release(&entry);
            log::warn!(
                "xxmi: GitHub rate limited the {package} check (HTTP {status}), retrying after {} s",
                until - now()
            );
            cached.ok_or_else(|| {
                "GitHub is rate limiting release checks right now. Try again in a while.".to_string()
            })
        }
        other => Err(format!("HTTP {other} for {url}")),
    }
}

// Returns the publisher's public key for a package, or nothing for an unknown one.
pub fn public_key_for(package: &str) -> Option<&'static str> {
    PUBLIC_KEYS
        .iter()
        .find(|(key, _)| *key == package)
        .map(|(_, key)| *key)
}

// Checks a downloaded package against its publisher's signature.
pub fn verify_signature(package: &str, bytes: &[u8], signature: &str) -> Result<(), String> {
    let key_text = public_key_for(package)
        .ok_or_else(|| format!("Peebify has no publisher key for the {package} package."))?;
    verify_with_key(package, key_text, bytes, signature)
}

// Checks the bytes against a signature with the given publisher key.
fn verify_with_key(package: &str, key_text: &str, bytes: &[u8], signature: &str) -> Result<(), String> {
    use base64::Engine;
    use p384::ecdsa::signature::hazmat::PrehashVerifier;
    use p384::ecdsa::{Signature, VerifyingKey};
    use p384::pkcs8::DecodePublicKey;
    use sha2::{Digest, Sha256};

    let key_der = base64::engine::general_purpose::STANDARD
        .decode(key_text)
        .map_err(|e| format!("The {package} publisher key is malformed: {e}"))?;
    let key = VerifyingKey::from_public_key_der(&key_der)
        .map_err(|e| format!("The {package} publisher key could not be parsed: {e}"))?;
    let signature_der = base64::engine::general_purpose::STANDARD
        .decode(signature.trim())
        .map_err(|e| format!("The {package} release signature is malformed: {e}"))?;
    let signature = Signature::from_der(&signature_der)
        .map_err(|e| format!("The {package} release signature could not be parsed: {e}"))?;
    let digest = Sha256::digest(bytes);
    key.verify_prehash(&digest, &signature).map_err(|_| {
        format!(
            "The {package} package does not match its publisher's signature. \
             Peebify will not install it."
        )
    })
}

// Returns the SHA-256 hash of a file in hex.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

// Returns the hash of every core file on disk.
fn integrity_digests(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut pins = BTreeMap::new();
    for name in CORE_FILES {
        let digest = file_sha256(&root.join(name))
            .map_err(|e| format!("Could not read {name} to record its checksum: {e}"))?;
        pins.insert(name.to_string(), digest);
    }
    Ok(pins)
}

// Records the hashes of the core files as the trusted copy and returns them.
pub fn record_integrity(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let pins = integrity_digests(root)?;
    update_state(root, |state| state.integrity = pins.clone())?;
    Ok(pins)
}

// Records the hashes of the core files in a state already held under the lock.
fn record_integrity_locked(
    root: &Path,
    state: &mut UpdateState,
) -> Result<BTreeMap<String, String>, String> {
    state.integrity = integrity_digests(root)?;
    write_state(root, state)?;
    Ok(state.integrity.clone())
}

#[derive(Debug)]
pub enum IntegrityError {
    Mismatch(String),
    Unreadable(String),
}

impl IntegrityError {
    // Returns the message a player sees when the core files cannot be trusted or read.
    pub fn message(self) -> String {
        match self {
            IntegrityError::Mismatch(name) => format!(
                "{name} on disk still does not match the copy Peebify installed after a fresh install, so \
                 mods will not be loaded. Security software may be changing it. Allow the mod tools folder \
                 (shown under Mods > Setup) in it and launch again."
            ),
            IntegrityError::Unreadable(message) => message,
        }
    }
}

// Checks the core files against their recorded hashes off the main thread.
pub(super) async fn verify_off_thread(root: &Path) -> Result<Result<BTreeMap<String, String>, IntegrityError>, String> {
    let root = root.to_path_buf();
    host::spawn_blocking(move || verify_integrity(&root))
        .await
        .map_err(|e| format!("Could not check the mod tools: {e}"))
}

// Checks the core files against their recorded hashes, trusting and recording any with no hash yet.
pub fn verify_integrity(root: &Path) -> Result<BTreeMap<String, String>, IntegrityError> {
    let _guard = STATE_LOCK.lock();
    let mut state = load_state(root).map_err(IntegrityError::Unreadable)?;
    if state.integrity.is_empty() {
        let recorded = record_integrity_locked(root, &mut state).map_err(IntegrityError::Unreadable)?;
        log::warn!("xxmi: no checksums were on record, so the mod tools on disk were recorded as trusted");
        return Ok(recorded);
    }
    let mut verified = BTreeMap::new();
    let mut added = false;
    for name in CORE_FILES {
        let digest = file_sha256(&root.join(name)).map_err(|e| {
            IntegrityError::Unreadable(format!("Could not read {name} before starting the mod loader: {e}"))
        })?;
        verified.insert(name.to_string(), digest.clone());
        match state.integrity.get(name) {
            Some(recorded) if *recorded == digest => {}
            Some(recorded) => {
                log::error!("xxmi: {name} checksum mismatch, recorded {recorded}, found {digest}");
                return Err(IntegrityError::Mismatch(name.to_string()));
            }
            None => {
                log::warn!("xxmi: {name} had no recorded checksum, so the copy on disk was recorded");
                state.integrity.insert(name.to_string(), digest);
                added = true;
            }
        }
    }
    if added {
        write_state(root, &state).map_err(IntegrityError::Unreadable)?;
    }
    Ok(verified)
}

// Downloads, verifies and unpacks a package into place, then records its version.
pub async fn install_package(
    root: &Path,
    package: &str,
    release: &Release,
    mut on_percent: impl FnMut(f64),
) -> Result<String, String> {
    let signature = release.signature.as_deref().ok_or_else(|| {
        format!(
            "The latest {package} release carries no publisher signature, so Peebify will not \
             install it."
        )
    })?;

    if !release.download_url.starts_with("https://") {
        return Err(format!(
            "The {package} release links to a download that is not HTTPS, so Peebify will not \
             install it."
        ));
    }

    std::fs::create_dir_all(root).map_err(|e| format!("Could not create {root:?}: {e}"))?;
    let staging = root.join(STAGING_DIR);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create staging dir: {e}"))?;

    let archive_name = super::fs_util::sanitize_folder_name(&release.asset_name);
    let archive_name = if archive_name.to_ascii_lowercase().ends_with(".zip") {
        archive_name
    } else {
        format!("{package}-package.zip")
    };
    let archive = staging.join(archive_name);
    download_to(&release.download_url, &archive, |p| on_percent(p * 0.6)).await?;

    let checked = {
        let (archive, owned_package, signature) =
            (archive.clone(), package.to_string(), signature.to_string());
        host::spawn_blocking(move || {
            let bytes = std::fs::read(&archive).map_err(|e| {
                format!("Could not read the downloaded {owned_package} package: {e}")
            })?;
            verify_signature(&owned_package, &bytes, &signature)
        })
        .await
        .map_err(|e| format!("Could not check the downloaded {package} package: {e}"))?
    };
    checked.inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&staging);
    })?;
    on_percent(62.0);

    let extract_dir = staging.join("out");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("Could not create extract dir: {e}"))?;
    let seven_zip = resolve_7z_binary().await?;
    run_7z_extract(&seven_zip, &archive, &extract_dir, |p| {
        on_percent(62.0 + p * 0.33)
    })
    .await?;
    if let Some(link) = super::fs_util::find_link(&extract_dir) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "The {package} package contains a link ({}), so Peebify will not install it.",
            link.display()
        ));
    }

    let source = unwrap_single_dir(&extract_dir);
    let destination = package_dir(root, package);
    std::fs::create_dir_all(&destination)
        .map_err(|e| format!("Could not create {}: {e}", destination.display()))?;
    let is_core = package == CORE_KEY;
    if !is_core {
        let ini = destination.join("d3dx.ini");
        if ini.is_file() {
            if let Err(e) = std::fs::copy(&ini, destination.join(D3DX_BACKUP)) {
                log::warn!("xxmi: could not back up {package}'s d3dx.ini before updating: {e}");
            }
        }
        run_update_commands(&xcmd_path(&source), "PreInstall", &destination);
    }
    {
        let (source, destination) = (source.clone(), destination.clone());
        let merged = host::spawn_blocking(move || merge_dir(&source, &destination))
            .await
            .map_err(|e| format!("Could not install the {package} package: {e}"))
            .and_then(|merged| merged);
        if let Err(e) = merged {
            if let Err(forget) = forget_version(root, package) {
                log::warn!("xxmi: could not mark {package} for a reinstall: {forget}");
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    }
    if !is_core {
        run_update_commands(&xcmd_path(&destination), "PostInstall", &destination);
    }
    on_percent(98.0);

    let _ = std::fs::remove_dir_all(&staging);

    if is_core {
        record_integrity(root)?;
    } else {
        disable_shaderfixes_extras(&destination);
    }

    record_version(root, package, &release.tag)?;
    on_percent(100.0);

    log::info!(
        "xxmi: installed {package} {} into {} (signature verified)",
        release.tag,
        destination.display()
    );
    Ok(release.tag.clone())
}

// Tells whether the background updater is installing a package that was missing.
pub fn installing() -> bool {
    INSTALLING_NEW.load(Ordering::SeqCst)
}

// Returns the mod tools folder from the current settings.
fn current_root(app: &App) -> PathBuf {
    let state = app.backend();
    root(&state.config, &state.user_data)
}

struct InstallingGuard(App);

impl InstallingGuard {
    // Marks a first install as running and tells the page.
    fn start(app: &App) -> Self {
        INSTALLING_NEW.store(true, Ordering::SeqCst);
        let _ = app.emit("mods-status-changed", json!({}));
        Self(app.clone())
    }
}

impl Drop for InstallingGuard {
    // Clears the first install mark and tells the page.
    fn drop(&mut self) {
        INSTALLING_NEW.store(false, Ordering::SeqCst);
        let _ = self.0.emit("mods-status-changed", json!({}));
    }
}

// Starts the background loop that checks for mod tools updates while mods are on.
pub fn start_background(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        let mut next: Option<(Instant, PathBuf)> = None;
        let mut was_on = false;
        loop {
            let on = super::super::master_enabled(&app);
            let root = current_root(&app);
            let due = !was_on
                || next
                    .as_ref()
                    .is_none_or(|(at, planned_for)| Instant::now() >= *at || *planned_for != root);
            if on && due {
                let wait = match run_once(&app).await {
                    Ok(true) => Some(CHECK_INTERVAL),
                    Ok(false) => Some(RETRY_INTERVAL),
                    Err(e) if e == OFFLINE => None,
                    Err(e) => {
                        log::warn!("xxmi: background update check skipped: {e}");
                        Some(CHECK_INTERVAL)
                    }
                };
                if let Some(wait) = wait {
                    next = Some((Instant::now() + wait, root));
                }
            }
            was_on = on;
            let wait = match &next {
                Some((at, _)) if on => at.saturating_duration_since(Instant::now()).min(RETRY_INTERVAL),
                _ => RETRY_INTERVAL,
            };
            let _ = tokio::time::timeout(wait, WAKE.notified()).await;
        }
    });
}

// Wakes the background updater to check again right away.
pub fn wake() {
    WAKE.notify_one();
}

// Tells whether any running game has mods turned on.
fn modded_game_active(app: &App) -> bool {
    let state = app.backend();
    game_profiles::GAME_IDS.iter().any(|&id| {
        state.game.is_game_active_id(id) && super::super::active_for(app, id, game_profiles::profile(id))
    })
}

// Tells whether a modded game or the loader is using the mod tools right now.
fn toolchain_in_use(app: &App) -> bool {
    modded_game_active(app) || loader_active()
}

// Runs an update that was held back once the modded game closes.
pub fn on_game_stopped(app: &App) {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        if let Err(e) = run_once(&app).await {
            log::warn!("xxmi: deferred update check skipped: {e}");
        }
    });
}

// Tells whether the installed package matches the given release.
fn is_current(root: &Path, package: &str, release: &Release) -> bool {
    package_looks_installed(root, package)
        && installed_versions(root).get(package) == Some(&release.tag)
}

// Checks and installs every package update, holding them back while a modded game runs.
async fn run_once(app: &App) -> Result<bool, String> {
    if !super::super::master_enabled(app) {
        return Ok(true);
    }
    if !http::is_online_cached() {
        return Err(OFFLINE.to_string());
    }
    let root = current_root(app);
    let mut packages = vec![CORE_KEY];
    packages.extend(supported_variants());

    let missing = packages.iter().any(|p| !package_looks_installed(&root, p));
    let _installing = missing.then(|| InstallingGuard::start(app));

    let mut complete = true;
    let mut core_changed = false;
    for package in packages {
        let release = match check_package(&root, package).await {
            Ok(release) => release,
            Err(e) => {
                log::warn!("xxmi: could not check {package} for updates: {e}");
                complete = false;
                continue;
            }
        };
        if is_current(&root, package, &release) {
            continue;
        }
        let _update = UPDATE_LOCK.lock().await;
        if is_current(&root, package, &release) {
            continue;
        }
        if toolchain_in_use(app) {
            PENDING.store(true, Ordering::SeqCst);
            if !WAITING_LOGGED.swap(true, Ordering::SeqCst) {
                log::info!("xxmi: {package} {} is ready, installing once no game is running", release.tag);
            }
            break;
        }
        let Some(_guard) = try_lock_variant(package) else {
            continue;
        };
        let tag = match install_package(&root, package, &release, |_| {}).await {
            Ok(tag) => tag,
            Err(e) => {
                log::warn!("xxmi: background install of {package} failed: {e}");
                complete = false;
                continue;
            }
        };
        log::info!("xxmi: background update installed {package} {tag}");
        WAITING_LOGGED.store(false, Ordering::SeqCst);
        if package == CORE_KEY {
            core_changed = true;
        } else if let Err(e) = finish_variant(&root, package, core_changed).await {
            log::warn!("xxmi: could not finish setting up {package}: {e}");
        }
        let _ = app.emit("mods-status-changed", json!({}));
    }
    Ok(complete)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::LOADER_DLL;

    #[test]
    fn a_signature_is_read_out_of_the_release_notes() {
        let body = "Some notes\r\n\r\n## Signature\r\n- MEUCIQDabc+/==\r\n\r\nmore";
        assert_eq!(parse_signature(body), None);
        let body = "## Signature\n- MEUCIQDa\n";
        assert_eq!(parse_signature(body).as_deref(), Some("MEUCIQDa"));
        let body = "## Signature\r\n- MEUCIQDabcd=\r\n";
        assert_eq!(parse_signature(body).as_deref(), Some("MEUCIQDabcd="));
    }

    #[test]
    fn a_release_needs_a_package_zip_and_keeps_its_signature() {
        let text = r###"{"tag_name":"v1.2.3","body":"## Signature\n- AAAA\n","assets":[{"name":"XXMI-PACKAGE-v1.2.3.zip","browser_download_url":"https://x/y.zip"}]}"###;
        let release = parse_release("xxmi", text).unwrap();
        assert_eq!(release.tag, "v1.2.3");
        assert_eq!(release.asset_name, "XXMI-PACKAGE-v1.2.3.zip");
        assert_eq!(release.signature.as_deref(), Some("AAAA"));
        let text = r#"{"tag_name":"v1","body":"","assets":[{"name":"notes.txt","browser_download_url":"u"}]}"#;
        assert!(parse_release("xxmi", text).is_err());
    }

    #[test]
    fn every_package_has_a_publisher_key_that_parses() {
        use base64::Engine;
        use p384::ecdsa::VerifyingKey;
        use p384::pkcs8::DecodePublicKey;
        for (package, key) in PUBLIC_KEYS {
            let der = base64::engine::general_purpose::STANDARD.decode(key).unwrap();
            assert!(VerifyingKey::from_public_key_der(&der).is_ok(), "{package}");
        }
    }

    #[test]
    fn a_bad_signature_is_refused() {
        let bogus = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0x30u8, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x01],
        );
        assert!(verify_signature("xxmi", b"hello", &bogus).is_err());
        assert!(verify_signature("xxmi", b"hello", "not base64!").is_err());
    }

    fn empty_scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-xxmi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_pin_is_recorded_and_a_changed_file_is_refused() {
        let dir = empty_scratch("pins");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let mut state = UpdateState::default();
        for name in [LOADER_DLL, "d3d11.dll"] {
            state
                .integrity
                .insert(name.to_string(), file_sha256(&dir.join(name)).unwrap());
        }
        write_state(&dir, &state).unwrap();
        let verified = verify_integrity(&dir).unwrap();
        assert!(current_state(&dir).unwrap().integrity.contains_key("d3dcompiler_47.dll"));
        for name in CORE_FILES {
            assert_eq!(verified[name], file_sha256(&dir.join(name)).unwrap());
        }
        std::fs::write(dir.join("d3dcompiler_47.dll"), b"swapped").unwrap();
        assert!(verify_integrity(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_state_file_reads_as_empty() {
        let dir = empty_scratch("torn");
        std::fs::write(dir.join(STATE_FILE), "{\"packages\":{\"xx").unwrap();
        assert!(current_state(&dir).unwrap().packages.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_file_that_cannot_be_read_is_left_alone() {
        let dir = empty_scratch("blocked");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        std::fs::create_dir_all(dir.join(STATE_FILE)).unwrap();
        let recorded = record_integrity(&dir);
        let still_there = dir.join(STATE_FILE).is_dir();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(recorded.is_err());
        assert!(still_there);
    }

    #[test]
    fn a_release_check_keeps_pins_recorded_while_it_ran() {
        let dir = empty_scratch("pin-race");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let mut stale = UpdateState::default();
        stale.integrity.insert("d3d11.dll".into(), "00".into());
        stale.packages.insert(
            "xxmi".into(),
            PackageState {
                etag: Some("\"abc\"".into()),
                ..Default::default()
            },
        );
        write_state(&dir, &stale).unwrap();

        let entry = current_state(&dir).unwrap().packages.remove("xxmi").unwrap();
        let pins = record_integrity(&dir).unwrap();
        update_package(&dir, "xxmi", |stored| stored.latest_tag = Some("v2".into()));
        let after = current_state(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(entry.etag.as_deref(), Some("\"abc\""));
        assert_eq!(after.integrity, pins);
        assert_eq!(after.packages["xxmi"].latest_tag.as_deref(), Some("v2"));
        assert_eq!(after.packages["xxmi"].etag.as_deref(), Some("\"abc\""));
    }

    #[test]
    fn concurrent_state_writers_lose_nothing() {
        let dir = empty_scratch("writers");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let packages: Vec<String> = (0..8).map(|i| format!("pkg{i}")).collect();
        std::thread::scope(|scope| {
            for package in &packages {
                let dir = &dir;
                scope.spawn(move || {
                    for round in 0..5 {
                        update_package(dir, package, |stored| stored.retry_after = Some(round));
                    }
                });
            }
            scope.spawn(|| {
                for _ in 0..5 {
                    verify_integrity(&dir).unwrap();
                    record_integrity(&dir).unwrap();
                }
            });
        });
        let state = current_state(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(state.integrity.len(), CORE_FILES.len());
        for package in &packages {
            assert_eq!(state.packages[package].retry_after, Some(4), "{package}");
        }
    }

    #[test]
    fn a_pinned_publisher_signature_still_verifies() {
        let key = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEcszeM3U3YiReAV2pLkj6AoSVUi3EI1bH499R3PVqXhnedCrNOhn3mvNy3JcF9WDYV7kFEaBAasE3vmG2lZnOTIbBxTEK7cxP8LBKvJOuXGPRXkoBV89q57pfrIXn3mZi";
        let sig = "MGYCMQDDJeBNaUthhNxgQeHTZNF4sG7Su4LXw0kifkTE8koTy6FVoxfhqaoM/6hBb3w8WKkCMQCnUcUcckgCdy2g8pz2+l4e/7TxTgleQHEVReI660bVqm80AnqFfR5WXQwikLYG03Y=";
        assert!(verify_with_key("xxmi", key, b"peebify-xxmi-kat", sig).is_ok());
        assert!(verify_with_key("xxmi", key, b"peebify-xxmi-kaT", sig).is_err());
    }
}
