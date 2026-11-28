// ------------ Launcher Updates ------------
// Checks the latest GitHub release for a newer launcher, or an older one when rollbacks are allowed.
// Its setup is downloaded, checked against the release key and unpacked ahead before it is offered or installed.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use parking_lot::RwLock;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::ok_with;
use super::host::{self, App};
use download::{
    applies, discard, download, fetch_feed, install_dir, is_release_page, next_wait, ready_on_disk, setup_path, stage,
    still_whole, updates_dir, CheckError,
};
use install::{auto_attempts_exhausted, install_and_restart, run_startup_auto_update, InstallOutcome, StartupGateGuard};

mod download;
mod install;
pub(crate) use install::{begin_startup_update_gate, restart_and_install_update, startup_update_active};

const RELEASES_API: &str = "https://api.github.com/repos/Peebify-Launcher/peebify-launcher-lite/releases";
const RELEASES_PAGE: &str = "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases";
const USER_AGENT: &str = concat!("Peebify-Launcher-Lite/", env!("CARGO_PKG_VERSION"));
const API_VERSION: &str = "2022-11-28";
const SETUP_PREFIX: &str = "Peebify-Launcher-Lite-Setup-";
const SIGNING_PAYLOAD_VERSION: &str = "peebify-release-v1";

const RELEASE_PUBLIC_KEYS: &[&str] = &["SpPx/B4bxbSFiDTpL3IHWx3EsTBX78oth2KKurFwZ/I="];

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const API_TIMEOUT: Duration = Duration::from_secs(20);
const API_MAX_BYTES: u64 = 2 * 1024 * 1024;
const SIG_MAX_BYTES: u64 = 4 * 1024;
const SETUP_MAX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const DEFAULT_BACKOFF_MS: i64 = 60 * 1000;
const MAX_BACKOFF_MS: i64 = 24 * 60 * 60 * 1000;

const DIR_NAME: &str = "updates";
const DOWNLOAD_DIR_NAME: &str = "download";
const FEED_NAME: &str = "feed.json";
const READY_NAME: &str = "ready.json";
const STAGED_DIR_NAME: &str = ".staged";
const STAGE_STAMP_NAME: &str = "stage.json";
const INSTALL_MANIFEST_NAME: &str = "install-manifest.json";
const STAGE_TIMEOUT: Duration = Duration::from_secs(120);
const ATTEMPT_MARKER_NAME: &str = "update-attempt.json";
const AUTO_INSTALL_ATTEMPTS: u32 = 1;
const GATE_REVEAL_GRACE: Duration = Duration::from_secs(2);

const CHECK_FAILED: &str = "Peebify could not check for updates. Try again in a moment.";
const RATE_LIMITED: &str = "GitHub is limiting update checks for a while. Try again later.";
const REFUSED: &str = "The update did not pass its signature check, so Peebify did not keep it.";
const NOTHING_READY: &str = "There is no downloaded update to install. Check for updates first.";
const DAMAGED: &str = "The downloaded update is damaged. Check for updates to download it again.";
const SETUP_WONT_START: &str = "The updater could not start. Restart Peebify to retry.";
const ALREADY_CURRENT: &str = "You are already on the latest version.";
const AUTO_NOT_NEWER: &str = "Automatic updates only install a newer version.";

static OFFER: LazyLock<RwLock<Option<Ready>>> = LazyLock::new(|| RwLock::new(None));
static LAST_ERROR: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));
static GENERATION: AtomicU64 = AtomicU64::new(0);
static BACKOFF_UNTIL: AtomicI64 = AtomicI64::new(0);
static CHECKING: AtomicBool = AtomicBool::new(false);
static SESSION_CHECKED: AtomicBool = AtomicBool::new(false);
static INSTALL_SPAWNED: AtomicBool = AtomicBool::new(false);
static NOT_INSTALLED_LOGGED: AtomicBool = AtomicBool::new(false);
static STARTUP_UPDATE_ACTIVE: AtomicBool = AtomicBool::new(false);

// ------------ Releases ------------
// The version comes from the tag, the setup is the setup exe asset and its signature the same name plus .sig.
// Every release is a stable build: drafts, pre-releases and tags that are not a version are skipped.

#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    version: String,
    page: String,
    setup_name: String,
    setup_url: String,
    size: u64,
    sha256_hex: Option<String>,
    sig_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ready {
    release: Release,
    sha512_base64: String,
    signature: String,
}

// Returns the version a release tag names, without its leading v, or nothing when it is not a version.
fn version_of_tag(tag: &str) -> Option<String> {
    let tag = tag.trim();
    let bare = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    Version::parse(bare).ok().map(|version| version.to_string())
}

// Tells whether a file name holds only letters, digits, dashes, underscores and dots, not led by a dot.
fn safe_file_name(name: &str) -> bool {
    !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

// Tells whether a release asset is the launcher setup exe by its name.
fn is_setup_asset(name: &str) -> bool {
    name.len() > SETUP_PREFIX.len() + ".exe".len()
        && name.starts_with(SETUP_PREFIX)
        && name.to_ascii_lowercase().ends_with(".exe")
        && safe_file_name(name)
}

// Returns the hex SHA-256 from a GitHub asset digest, or nothing when it is not one.
fn sha256_of_digest(digest: &str) -> Option<String> {
    let hex = digest.trim().strip_prefix("sha256:")?.to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

// Turns a GitHub release into the release Peebify reads, preferring a setup that has its signature.
fn release_of(gh: &GhRelease) -> Option<Release> {
    if gh.draft || gh.prerelease {
        return None;
    }
    let version = version_of_tag(&gh.tag_name)?;
    let sig_of = |setup: &GhAsset| {
        let name = format!("{}.sig", setup.name);
        gh.assets.iter().find(|asset| asset.name == name)
    };
    let setups = || gh.assets.iter().filter(|asset| is_setup_asset(&asset.name));
    let setup = setups().find(|setup| sig_of(setup).is_some()).or_else(|| setups().next())?;
    Some(Release {
        version,
        page: if is_release_page(&gh.html_url) { gh.html_url.clone() } else { RELEASES_PAGE.to_string() },
        setup_name: setup.name.clone(),
        setup_url: setup.browser_download_url.clone(),
        size: setup.size,
        sha256_hex: setup.digest.as_deref().and_then(sha256_of_digest),
        sig_url: sig_of(setup).map(|sig| sig.browser_download_url.clone()),
    })
}

// Returns the GitHub API address of the latest release.
fn feed_url() -> String {
    format!("{RELEASES_API}/latest")
}

// Reads GitHub's latest release answer, giving nothing when it is a draft or not a version.
fn parse_feed(body: &[u8]) -> Result<Option<Release>, String> {
    let release: GhRelease =
        serde_json::from_slice(body).map_err(|e| format!("GitHub's latest release could not be read: {e}"))?;
    Ok(release_of(&release))
}

// ------------ Versions ------------
// Semver order. A newer release is an update; an older one is a rollback, offered only while rollbacks are allowed
// and never installed on its own.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VersionOrder {
    RemoteNewer,
    Same,
    RemoteOlder,
}

// Compares two semver versions, treating an invalid one as the same so it is ignored.
fn compare_versions(remote: &str, local: &str) -> VersionOrder {
    match (Version::parse(remote), Version::parse(local)) {
        (Ok(r), Ok(l)) if r > l => VersionOrder::RemoteNewer,
        (Ok(r), Ok(l)) if r < l => VersionOrder::RemoteOlder,
        _ => VersionOrder::Same,
    }
}

// Tells whether a release may be offered: a newer one always, an older one only with rollbacks allowed.
fn offerable(order: VersionOrder, rollback_allowed: bool) -> bool {
    match order {
        VersionOrder::RemoteNewer => true,
        VersionOrder::RemoteOlder => rollback_allowed,
        VersionOrder::Same => false,
    }
}

// Tells whether an install may go ahead, since automatic ones only install a newer version.
fn auto_order_allowed(auto: bool, order: VersionOrder) -> bool {
    !auto || order == VersionOrder::RemoteNewer
}

// Compares the downloaded update's version with the running launcher's.
fn order_of(ready: &Ready) -> VersionOrder {
    compare_versions(&ready.release.version, host::VERSION)
}

// ------------ Signatures ------------
// The release key's signature covers the version, the setup's file name, its size and its SHA-512. A build with no
// key, a release with no signature or one that does not verify is refused.

// Decodes the release public keys built in, skipping placeholders and broken keys.
fn trusted_release_keys() -> Vec<VerifyingKey> {
    RELEASE_PUBLIC_KEYS
        .iter()
        .filter(|key| !key.ends_with("_UNSET"))
        .filter_map(|key| {
            let decoded = base64::engine::general_purpose::STANDARD.decode(key.trim()).ok()?;
            let bytes: [u8; 32] = decoded.try_into().ok()?;
            VerifyingKey::from_bytes(&bytes).ok()
        })
        .collect()
}

// Builds the exact text a release signature covers.
fn signing_payload(version: &str, filename: &str, size: u64, sha512_base64: &str) -> Vec<u8> {
    format!("{SIGNING_PAYLOAD_VERSION}\n{version}\n{filename}\n{size}\n{sha512_base64}").into_bytes()
}

// Checks a release signature against the given keys, refusing unsigned releases and builds without keys.
fn verify_with_keys(
    keys: &[VerifyingKey],
    version: &str,
    filename: &str,
    size: u64,
    sha512_base64: &str,
    signature_base64: Option<&str>,
) -> Result<(), String> {
    if keys.is_empty() {
        return Err("this build has no release key compiled in, so no update can be verified".into());
    }
    let Some(signature_base64) = signature_base64.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(format!("release {version} is not signed; refusing it"));
    };
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(signature_base64)
        .map_err(|e| format!("release {version} has a malformed signature: {e}"))?;
    let bytes: [u8; 64] =
        decoded.try_into().map_err(|_| format!("release {version} has a signature of the wrong length"))?;
    let signature = Signature::from_bytes(&bytes);
    let payload = signing_payload(version, filename, size, sha512_base64);
    if keys.iter().any(|key| key.verify_strict(&payload, &signature).is_ok()) {
        return Ok(());
    }
    Err(format!("release {version} failed signature verification; refusing it"))
}

// Checks the downloaded setup's signature against the built-in release keys.
fn verify_ready(ready: &Ready) -> Result<(), String> {
    let release = &ready.release;
    verify_with_keys(
        &trusted_release_keys(),
        &release.version,
        &release.setup_name,
        release.size,
        &ready.sha512_base64,
        Some(&ready.signature),
    )
}

// ------------ Checking ------------
// A newer release, or an older one while rollbacks are allowed, is downloaded or reused, unpacked and announced.
// Anything else withdraws what was on offer, and with automatic updates the first check may install at once.

// Tells whether update checks are on, which they are unless turned off.
fn checks_on(app: &App) -> bool {
    app.try_backend().is_some_and(|state| state.config.get("behavior.checkForUpdates") != Value::Bool(false))
}

// Reads the rollback setting as true or false, accepting a boolean or the text true.
fn rollback_setting_allows(value: &Value) -> bool {
    match value {
        Value::Bool(b) => *b,
        Value::String(s) => s == "true",
        _ => false,
    }
}

// Tells whether the user allows rolling back to an older launcher.
fn rollback_allowed(app: &App) -> bool {
    app.try_backend().is_some_and(|state| rollback_setting_allows(&state.config.get("behavior.allowRollback")))
}

// Tells whether the update behavior setting is automatic install.
fn auto_install_chosen(value: &Value) -> bool {
    value.as_str() == Some("auto-install")
}

// Tells whether the user chose to install updates automatically.
fn auto_chosen(app: &App) -> bool {
    app.try_backend().is_some_and(|state| auto_install_chosen(&state.config.get("behavior.updateBehavior")))
}

// Withdraws the offered update and its error, telling the window when one was on offer.
fn forget_offer(app: &App, reason: &str) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    *LAST_ERROR.write() = None;
    if OFFER.write().take().is_some() {
        log::info!("Withdrew the offered launcher update: {reason}.");
        let _ = app.emit("launcher-update-discarded", ());
    }
}

// Clears the held offer when it is this update, without telling the window.
fn drop_unannounced_offer(ready: &Ready) {
    let mut offered = OFFER.write();
    if offered.as_ref() == Some(ready) {
        *offered = None;
    }
}

// Holds the update as the offer and tells the window, marking a rollback as one.
fn offer(app: &App, ready: Ready) {
    let is_downgrade = order_of(&ready) == VersionOrder::RemoteOlder;
    let mut info = json!({
        "version": ready.release.version,
        "currentVersion": host::VERSION,
        "url": ready.release.page,
        "isDowngrade": is_downgrade,
    });
    if is_downgrade {
        info["rollbackAllowed"] = json!(true);
    }
    log::info!("Offering launcher {} v{}.", if is_downgrade { "rollback to" } else { "update" }, ready.release.version);
    *OFFER.write() = Some(ready);
    *LAST_ERROR.write() = None;
    let _ = app.emit("launcher-update-available", info);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoundUpdate {
    InstallNow,
    WaitFor(&'static str),
    Offer,
}

// Decides whether an update found now installs at once, waits for a blocker, or is only offered.
fn found_update(at_start: bool, auto: bool, order: VersionOrder, blocker: Option<&'static str>) -> FoundUpdate {
    if !(at_start && auto && order == VersionOrder::RemoteNewer) {
        return FoundUpdate::Offer;
    }
    blocker.map_or(FoundUpdate::InstallNow, FoundUpdate::WaitFor)
}

// Gives why an automatic install must wait: a running game or a busy download queue.
fn auto_install_deferral(game_active: bool, queue_busy: bool) -> Option<&'static str> {
    if game_active {
        Some("a game is running or launching")
    } else if queue_busy {
        Some("a download job is running")
    } else {
        None
    }
}

// Gives why an automatic install must wait right now, such as a running game, mod loader or download.
fn auto_install_blocker(app: &App) -> Option<&'static str> {
    let state = app.try_backend()?;
    auto_install_deferral(
        state.game.is_any_game_active() || crate::backend::mods::xxmi::loader_active(),
        state.engine.queue.is_busy(),
    )
}

// Installs an update found at start when automatic updates allow it, and tells whether setup started.
async fn install_found(app: &App, ready: &Ready, at_start: bool) -> bool {
    match found_update(at_start, auto_chosen(app), order_of(ready), auto_install_blocker(app)) {
        FoundUpdate::Offer => return false,
        FoundUpdate::WaitFor(reason) => {
            log::info!("Launcher update v{} found at start waits because {reason}.", ready.release.version);
            return false;
        }
        FoundUpdate::InstallNow => {}
    }
    log::info!("Launcher update v{} found at start, installing it now.", ready.release.version);
    *OFFER.write() = Some(ready.clone());
    match install_and_restart(app, true).await {
        Ok(InstallOutcome::Spawned) => true,
        Ok(InstallOutcome::AutoExhausted) => {
            drop_unannounced_offer(ready);
            false
        }
        Err(e) => {
            log::warn!("Launcher update found at start could not start setup: {e}");
            drop_unannounced_offer(ready);
            false
        }
    }
}

// Reads the latest release and downloads, unpacks and offers or installs it, or withdraws the offer.
async fn check(app: &App, at_start: bool) -> Result<(), CheckError> {
    if !applies() {
        if !NOT_INSTALLED_LOGGED.swap(true, Ordering::SeqCst) {
            log::info!("Launcher updates are off: this copy was not installed by setup.");
        }
        return Ok(());
    }
    let dir = updates_dir(app).ok_or_else(|| "there is no data folder".to_string())?;
    let generation = GENERATION.load(Ordering::SeqCst);
    let found = fetch_feed(&dir).await?;
    SESSION_CHECKED.store(true, Ordering::SeqCst);
    if GENERATION.load(Ordering::SeqCst) != generation {
        return Ok(());
    }
    let allowed = rollback_allowed(app);
    let wanted = found.filter(|release| offerable(compare_versions(&release.version, host::VERSION), allowed));
    let Some(release) = wanted else {
        forget_offer(app, "GitHub offers nothing to change to");
        discard(&dir);
        return Ok(());
    };
    if OFFER.read().as_ref().is_some_and(|ready| ready.release == release) {
        return Ok(());
    }
    let ready = match ready_on_disk(&dir).filter(|ready| ready.release == release) {
        Some(ready) if still_whole(&dir, &ready).await => ready,
        _ => download(&dir, &release).await?,
    };
    if let Some(install) = install_dir() {
        stage(&setup_path(&dir, &ready), &install).await;
    }
    if GENERATION.load(Ordering::SeqCst) != generation {
        discard(&dir);
        return Ok(());
    }
    if install_found(app, &ready, at_start).await {
        return Ok(());
    }
    offer(app, ready);
    Ok(())
}

// Runs one check unless another is already running, giving nothing in that case.
async fn guarded_check(app: &App, at_start: bool) -> Option<Result<(), CheckError>> {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let result = check(app, at_start).await;
    CHECKING.store(false, Ordering::SeqCst);
    Some(result)
}

// Runs a check for the given reason, logging a failure.
async fn run_check(app: &App, reason: &str, at_start: bool) {
    log::info!("Running a launcher update check ({reason}).");
    if let Some(Err(e)) = guarded_check(app, at_start).await {
        log::warn!("Launcher update check ({reason}) failed: {e}");
    }
}

// Starts a check for the given reason in the background.
fn spawn_check(app: &App, reason: &'static str) {
    let app = app.clone();
    host::spawn(async move { run_check(&app, reason, false).await });
}

// Runs the startup install when one is ready, then checks shortly after start and on every interval.
pub(crate) fn start(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        if startup_update_active() {
            let mut guard = StartupGateGuard::new(&app);
            if run_startup_auto_update(&app).await {
                guard.disarm();
                return;
            }
        }
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        let mut at_start = true;
        loop {
            if checks_on(&app) && !INSTALL_SPAWNED.load(Ordering::SeqCst) {
                run_check(&app, if at_start { "startup" } else { "scheduled" }, at_start).await;
            }
            at_start = false;
            tokio::time::sleep(next_wait(crate::backend::now_ms(), BACKOFF_UNTIL.load(Ordering::SeqCst))).await;
        }
    });
}

// Checks for updates after the connection returns, unless this session already checked.
pub(crate) fn recheck_after_reconnect(app: &App) {
    if !SESSION_CHECKED.load(Ordering::SeqCst) && checks_on(app) {
        spawn_check(app, "connection restored");
    }
}

// Withdraws the offer and deletes the downloaded update in the background.
fn withdraw_and_discard(app: &App, reason: &str) {
    forget_offer(app, reason);
    if let Some(dir) = updates_dir(app) {
        host::spawn_blocking(move || discard(&dir));
    }
}

// Checks or withdraws the offer when update checks or rollbacks are turned on or off.
pub(crate) fn setting_changed(app: &App, key: &str, value: &str) {
    let on = value == "true";
    match key {
        "checkForUpdates" if on => spawn_check(app, "checks turned on"),
        "checkForUpdates" => withdraw_and_discard(app, "update checks were turned off"),
        "allowRollback" if on && checks_on(app) => spawn_check(app, "rollbacks allowed"),
        "allowRollback" if !on => {
            let downgrade = OFFER.read().as_ref().is_some_and(|ready| order_of(ready) == VersionOrder::RemoteOlder);
            if downgrade {
                withdraw_and_discard(app, "rollbacks were turned off");
            }
        }
        _ => {}
    }
}

// ------------ State For The Views ------------
// Ready while a checked update or rollback waits, error after a failed check or install, idle otherwise.

// Builds the update state the window shows, with the version on offer and any error.
fn launcher_update_state(app: &App) -> Value {
    let offered = OFFER.read().clone();
    let error = LAST_ERROR.read().clone();
    let state = match (&error, &offered) {
        (Some(_), _) => "error",
        (None, Some(_)) => "ready",
        (None, None) => "idle",
    };
    let mut out = json!({ "state": state });
    if let Some(ready) = offered {
        out["version"] = json!(ready.release.version);
        out["url"] = json!(ready.release.page);
        out["isDowngrade"] = json!(order_of(&ready) == VersionOrder::RemoteOlder);
        out["autoExhausted"] = json!(updates_dir(app).is_some_and(|dir| auto_attempts_exhausted(&dir, &ready)));
    }
    if let Some(error) = error {
        out["error"] = json!(error);
    }
    out
}

// Gives the launcher update state to the window.
pub(crate) async fn get_launcher_update_state(app: &App) -> Result<Value, String> {
    Ok(ok_with(launcher_update_state(app)))
}

// Checks for an update now for the window and returns the state, with a short error when it failed.
pub(crate) async fn check_launcher_update(app: &App) -> Result<Value, String> {
    if INSTALL_SPAWNED.load(Ordering::SeqCst) {
        return Ok(ok_with(launcher_update_state(app)));
    }
    log::info!("Checking for a launcher update from the views.");
    *LAST_ERROR.write() = None;
    if let Some(Err(e)) = guarded_check(app, false).await {
        log::warn!("Launcher update check (check now) failed: {e}");
        let error = e.user_facing().to_string();
        *LAST_ERROR.write() = Some(error.clone());
        let mut out = ok_with(launcher_update_state(app));
        out["success"] = json!(false);
        out["error"] = json!(error);
        return Ok(out);
    }
    Ok(ok_with(launcher_update_state(app)))
}

// ------------ Update Settings ------------
// The update behavior as the config keeps it ("auto-install" or "notify") and as the interface shows it ("auto" or
// "notify"), and the old update channel setting, which is dropped.

// Drops the old branch setting and puts back the update behavior when it is not a known one.
pub(super) fn heal_update_settings(behavior: &mut serde_json::Map<String, Value>) {
    behavior.remove("updateBranch");
    if !matches!(behavior.get("updateBehavior").and_then(Value::as_str), Some("auto-install" | "notify")) {
        behavior.insert("updateBehavior".into(), json!("auto-install"));
    }
}

// Shows the stored update behavior under the names the settings page uses.
pub(super) fn settings_view(behavior: &serde_json::Map<String, Value>, flat: &mut serde_json::Map<String, Value>) {
    if behavior.get("updateBehavior").and_then(Value::as_str) == Some("auto-install") {
        flat.insert("updateBehavior".to_string(), json!("auto"));
    }
}

// Turns an update behavior chosen in settings back into the stored value.
pub(super) fn setting_delta(key: &str, value: &str) -> Option<serde_json::Map<String, Value>> {
    (key == "updateBehavior").then(|| {
        let mut delta = serde_json::Map::new();
        delta.insert("updateBehavior".to_string(), json!(if value == "auto" { "auto-install" } else { value }));
        delta
    })
}

#[cfg(test)]
mod tests;
