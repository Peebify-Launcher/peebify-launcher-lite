// ------------ Launcher Updates ------------
// Checks the latest GitHub release for a newer launcher, or an older one when rollbacks are allowed.
// Its setup is downloaded, checked against the release key and unpacked ahead before it is offered or installed.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use parking_lot::RwLock;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};

use crate::backend::system::host::{self, App};
use crate::backend::{ok_response, ok_with};

const RELEASES_API: &str = "https://api.github.com/repos/Peebify-Launcher/peebify-launcher-lite/releases";
const RELEASES_PAGE: &str = "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases";
const USER_AGENT: &str = concat!("Peebify-Launcher-Lite/", env!("CARGO_PKG_VERSION"));
const API_VERSION: &str = "2022-11-28";
const SETUP_PREFIX: &str = "Peebify-Launcher-Lite-Setup-";
const SIGNING_PAYLOAD_VERSION: &str = "peebify-release-v1";

const RELEASE_PUBLIC_KEYS: &[&str] = &[
    "SpPx/B4bxbSFiDTpL3IHWx3EsTBX78oth2KKurFwZ/I=",
    "aCiVSk5aqsypqVMOydr/uIqpapuDOomlpuc0DONghms=",
];

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
const FIRST_CHECK_SPREAD: Duration = Duration::from_secs(40);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const CHECK_SPREAD: Duration = Duration::from_secs(30 * 60);
const BUSY_RECHECK: Duration = Duration::from_secs(60);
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
const SETUP_LOG_SEEN_NAME: &str = "setup-log-seen.txt";
const SETUP_RUN_START: &str = "---- peebify-installer start";
const SETUP_RUN_END: &str = "---- peebify-installer exit";
const SETUP_LINES: usize = 16;
const WHATS_NEW_NAME: &str = "whats-new.json";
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
static WAITING_FOR_IDLE: AtomicBool = AtomicBool::new(false);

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
    body: String,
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
    #[serde(default)]
    notes: String,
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
        notes: gh.body.clone(),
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

// Holds the update as the offer and tells the window, marking a rollback as one, and Windows while put away.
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
    let version = ready.release.version.clone();
    let failed_before = updates_dir(app).is_some_and(|dir| auto_attempts_exhausted(&dir, &ready));
    *OFFER.write() = Some(ready);
    *LAST_ERROR.write() = None;
    let _ = app.emit("launcher-update-available", info);
    if !is_downgrade && !failed_before {
        use super::platform::{notify, open_link, Toast};
        use crate::views::text::{t, tv, Arg};
        let title = tv("layout.autoRestart.updateReady", &[("version", Arg::Text(version))]);
        let toast = Toast::new("launcher-update", title, t("layout.autoRestart.restartToInstall"));
        notify(app, toast.opens(open_link("home", None)));
    }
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
        _ => {
            if let Some(why) = auto_install_blocker(app) {
                log::info!("Launcher update v{} is downloaded later, as {why}.", release.version);
                check_when_idle(app);
                return Ok(());
            }
            download(&dir, &release).await?
        }
    };
    match (install_dir(), auto_install_blocker(app)) {
        (Some(install), None) => {
            stage(&setup_path(&dir, &ready), &install).await;
        }
        (Some(_), Some(why)) => log::info!("Launcher update v{} is not unpacked ahead, as {why}.", release.version),
        (None, _) => {}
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

// Checks again once no game or download runs, so an update held back by one is not left for the next interval.
fn check_when_idle(app: &App) {
    if WAITING_FOR_IDLE.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        loop {
            tokio::time::sleep(BUSY_RECHECK).await;
            if auto_install_blocker(&app).is_none() {
                break;
            }
        }
        WAITING_FOR_IDLE.store(false, Ordering::SeqCst);
        if checks_on(&app) && !INSTALL_SPAWNED.load(Ordering::SeqCst) {
            run_check(&app, "a game or download finished", false).await;
        }
    });
}

// Runs the startup install when one is ready, then checks shortly after start and on every interval.
pub(crate) fn start(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        report_setup_run(&app);
        if startup_update_active() {
            let mut guard = StartupGateGuard::new(&app);
            if run_startup_auto_update(&app).await {
                guard.disarm();
                return;
            }
        }
        tokio::time::sleep(FIRST_CHECK_DELAY + super::http::jitter(FIRST_CHECK_SPREAD)).await;
        let mut at_start = true;
        loop {
            if checks_on(&app) && !INSTALL_SPAWNED.load(Ordering::SeqCst) {
                run_check(&app, if at_start { "startup" } else { "scheduled" }, at_start).await;
            }
            at_start = false;
            let wait = next_wait(crate::backend::now_ms(), BACKOFF_UNTIL.load(Ordering::SeqCst));
            let spread = if wait == CHECK_INTERVAL { super::http::jitter(CHECK_SPREAD) } else { Duration::ZERO };
            tokio::time::sleep(wait + spread).await;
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

// ------------ Update Downloads ------------
// One client for the GitHub API and the downloads, and the signature and setup brought into download/, checked
// against GitHub's size and digest and the release key, then recorded in ready.json.

// ------------ GitHub Requests ------------
// Only https to github.com, api.github.com and *.githubusercontent.com is allowed, redirects included.
// The ETag kept in feed.json makes an unchanged answer free, and a rate limit holds every check back until reset.

#[derive(Debug)]
enum CheckError {
    Limited(String),
    Refused(String),
    Failed(String),
}

impl std::fmt::Display for CheckError {
    // Writes the check failure's detail for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckError::Limited(detail) | CheckError::Refused(detail) | CheckError::Failed(detail) => {
                f.write_str(detail)
            }
        }
    }
}

impl From<String> for CheckError {
    // Turns an error message into a failed check.
    fn from(detail: String) -> Self {
        CheckError::Failed(detail)
    }
}

impl CheckError {
    // Returns the short message the window shows for this kind of failure.
    fn user_facing(&self) -> &'static str {
        match self {
            CheckError::Limited(_) => RATE_LIMITED,
            CheckError::Refused(_) => REFUSED,
            CheckError::Failed(_) => CHECK_FAILED,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct FeedCache {
    url: String,
    etag: String,
    body: String,
}

// Tells whether an address is plain https on GitHub or its release file hosts.
fn allowed_url(url: &url::Url) -> bool {
    let host = url.host_str().map(str::to_ascii_lowercase).unwrap_or_default();
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && (host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com"))
}

// Tells whether an address text parses and points at GitHub or its release file hosts.
fn allowed(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| allowed_url(&url))
}

// Tells whether an address is a page on github.com itself.
fn is_release_page(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| allowed_url(&url) && url.host_str() == Some("github.com"))
}

// Returns the shared GitHub client, https only and following redirects only within GitHub.
fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if allowed_url(attempt.url()) {
                attempt.follow()
            } else {
                let host = attempt.url().host_str().unwrap_or("?").to_string();
                attempt.error(format!("refused a redirect to {host}, which is not GitHub"))
            }
        });
        super::http::builder()
            .https_only(true)
            .redirect(policy)
            .no_gzip()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
            .expect("reqwest client construction cannot fail with these options")
    })
}

// Returns when a rate-limited answer lets the next check run, or nothing when it was not limited.
fn backoff_until(status: u16, headers: &reqwest::header::HeaderMap, now_ms: i64) -> Option<i64> {
    if status != 403 && status != 429 {
        return None;
    }
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<i64>().ok();
    let until = match (super::http::retry_after_secs(headers), number("x-ratelimit-remaining")) {
        (Some(secs), _) => now_ms + i64::try_from(secs).unwrap_or(i64::MAX / 2).saturating_mul(1000),
        (None, Some(0)) => number("x-ratelimit-reset").map_or(now_ms + DEFAULT_BACKOFF_MS, |reset| reset * 1000),
        (None, _) if status == 429 => now_ms + DEFAULT_BACKOFF_MS,
        _ => return None,
    };
    Some(until.clamp(now_ms + 1000, now_ms + MAX_BACKOFF_MS))
}

// Returns how long to wait before the next check, shorter when a rate limit resets sooner.
fn next_wait(now_ms: i64, backoff_until: i64) -> Duration {
    let wait = backoff_until - now_ms;
    let interval = CHECK_INTERVAL.as_millis() as i64;
    if wait > 0 && wait < interval {
        Duration::from_millis(wait as u64 + 1000)
    } else {
        CHECK_INTERVAL
    }
}

// Reads a JSON file, or nothing when it is missing or does not parse.
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

// Writes a JSON file through a temporary file so a crash never leaves half of it.
fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

// Asks GitHub for the latest release with the saved ETag, honouring and recording rate limits.
async fn fetch_feed(dir: &Path) -> Result<Option<Release>, CheckError> {
    let url = feed_url();
    let now = crate::backend::now_ms();
    if BACKOFF_UNTIL.load(Ordering::SeqCst) > now {
        return Err(CheckError::Limited("GitHub's rate limit has not reset yet".into()));
    }
    let cache_path = dir.join(FEED_NAME);
    let cached = read_json::<FeedCache>(&cache_path).filter(|cache| cache.url == url && !cache.etag.is_empty());
    let mut request = client()
        .get(&url)
        .timeout(API_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION);
    if let Some(cache) = &cached {
        request = request.header(reqwest::header::IF_NONE_MATCH, cache.etag.as_str());
    }
    let response = request.send().await.map_err(|e| format!("GitHub did not answer: {}", super::http::describe(&e)))?;
    let status = response.status().as_u16();
    if let Some(until) = backoff_until(status, response.headers(), now) {
        BACKOFF_UNTIL.store(until, Ordering::SeqCst);
        return Err(CheckError::Limited(format!(
            "GitHub's rate limit was reached (HTTP {status}), waiting {} s",
            (until - now) / 1000
        )));
    }
    let body = match status {
        304 => cached
            .map(|cache| cache.body)
            .ok_or_else(|| "GitHub said nothing changed, but nothing was saved".to_string())?,
        404 => return Ok(None),
        200 => {
            let etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let body = super::http::read_text_capped(response, &url, API_MAX_BYTES).await?;
            let saved = std::fs::create_dir_all(dir)
                .map_err(|e| e.to_string())
                .and_then(|()| write_json(&cache_path, &FeedCache { url: url.clone(), etag, body: body.clone() }));
            if let Err(e) = saved {
                log::warn!("Launcher updates: could not keep GitHub's answer: {e}");
            }
            body
        }
        other => return Err(CheckError::Failed(format!("GitHub answered HTTP {other}"))),
    };
    Ok(parse_feed(body.as_bytes())?)
}

// ------------ Downloading ------------
// The setup must be exactly the size GitHub lists, match its SHA-256 digest when given and carry a valid signature.
// Only then is it named and recorded in ready.json.

// Returns the updates folder in the data folder, or nothing before the backend is up.
fn updates_dir(app: &App) -> Option<PathBuf> {
    app.try_backend().map(|state| state.user_data.join(DIR_NAME))
}

// Returns the folder the update's setup and signature are downloaded into.
fn download_dir(dir: &Path) -> PathBuf {
    dir.join(DOWNLOAD_DIR_NAME)
}

// Returns where the downloaded setup of an update is kept.
fn setup_path(dir: &Path, ready: &Ready) -> PathBuf {
    download_dir(dir).join(&ready.release.setup_name)
}

// Gives the folder the running launcher is installed in.
fn install_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
}

// Tells whether fetching ahead applies, which needs a release build in a real install.
fn applies() -> bool {
    !cfg!(debug_assertions) && install_dir().is_some_and(|dir| dir.join(INSTALL_MANIFEST_NAME).is_file())
}

// Downloads a release's signature text, capped in size.
async fn fetch_signature(url: &str) -> Result<String, String> {
    let response = client()
        .get(url)
        .timeout(API_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("the signature download failed: {}", super::http::describe(&e)))?;
    if !response.status().is_success() {
        return Err(format!("the signature download answered HTTP {}", response.status().as_u16()));
    }
    Ok(super::http::read_text_capped(response, url, SIG_MAX_BYTES).await?.trim().to_string())
}

// Tells whether a ranged answer starts at the byte asked for, from its Content-Range header.
fn range_starts_at(headers: &reqwest::header::HeaderMap, from: u64) -> bool {
    headers
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|range| range.trim().strip_prefix("bytes "))
        .and_then(|range| range.split('-').next())
        .and_then(|start| start.trim().parse::<u64>().ok())
        == Some(from)
}

// Streams the setup on from where a cut-off download stopped and returns the file's length.
async fn stream_to(url: &str, dest: &Path, size: u64) -> Result<u64, String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let kept = std::fs::metadata(dest).map(|meta| meta.len()).unwrap_or(0);
    if kept == size {
        return Ok(kept);
    }
    let from = if kept > size { 0 } else { kept };
    let mut request = client().get(url);
    if from > 0 {
        request = request.header(reqwest::header::RANGE, format!("bytes={from}-"));
    }
    let response =
        request.send().await.map_err(|e| format!("the setup download failed: {}", super::http::describe(&e)))?;
    let status = response.status().as_u16();
    if status == 416 {
        let _ = std::fs::remove_file(dest);
        return Err("the cut-off setup download no longer fits, it starts over next time".into());
    }
    if !response.status().is_success() {
        return Err(format!("the setup download answered HTTP {status}"));
    }
    let start = if status == 206 && range_starts_at(response.headers(), from) { from } else { 0 };
    if status == 206 && start == 0 {
        let _ = std::fs::remove_file(dest);
        return Err("GitHub answered a different range, the setup download starts over next time".into());
    }
    if let Some(announced) = response.content_length().filter(|announced| start + *announced != size) {
        return Err(format!("GitHub sent {announced} bytes for a setup it lists at {size}"));
    }
    let opened = if start > 0 {
        tokio::fs::OpenOptions::new().append(true).open(dest).await
    } else {
        tokio::fs::File::create(dest).await
    };
    let mut file = opened.map_err(|e| format!("could not open {}: {e}", dest.display()))?;
    let mut len = start;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("the setup download broke off: {}", super::http::describe(&e)))?;
        len += chunk.len() as u64;
        if len > size {
            drop(file);
            let _ = std::fs::remove_file(dest);
            return Err(format!("GitHub sent more than the {size} bytes it lists"));
        }
        file.write_all(&chunk).await.map_err(|e| format!("could not write the setup: {e}"))?;
    }
    file.flush().await.map_err(|e| format!("could not write the setup: {e}"))?;
    Ok(len)
}

// Reads a file through and gives its length, sha512 and sha256.
fn hashes_of(path: &Path) -> std::io::Result<(u64, Vec<u8>, Vec<u8>)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let (mut sha512, mut sha256) = (Sha512::new(), Sha256::new());
    let mut buf = vec![0u8; 1 << 20];
    let mut len = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        sha512.update(&buf[..read]);
        sha256.update(&buf[..read]);
        len += read as u64;
    }
    Ok((len, sha512.finalize().to_vec(), sha256.finalize().to_vec()))
}

// Deletes everything in the download folder except the cut-off setup of this release.
fn keep_only_part(folder: &Path, part: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path != part {
            let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
}

// Downloads and checks a release's signature and setup, then records it as ready.
async fn download(dir: &Path, release: &Release) -> Result<Ready, CheckError> {
    let refuse = |detail: String| CheckError::Refused(detail);
    let Some(sig_url) = release.sig_url.as_deref() else {
        return Err(refuse(format!(
            "release {} has no {}.sig, so it is not signed",
            release.version, release.setup_name
        )));
    };
    if release.size == 0 || release.size > SETUP_MAX_BYTES {
        return Err(refuse(format!("release {} lists a setup of {} bytes", release.version, release.size)));
    }
    if let Some(url) = [sig_url, release.setup_url.as_str()].into_iter().find(|url| !allowed(url)) {
        return Err(refuse(format!("refusing {url}: it is not on GitHub")));
    }
    let signature = fetch_signature(sig_url).await?;
    let folder = download_dir(dir);
    let part = folder.join(format!("{}.part", release.setup_name));
    keep_only_part(&folder, &part);
    std::fs::create_dir_all(&folder).map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    let started = Instant::now();
    let kept = std::fs::metadata(&part).map_or(0, |meta| meta.len());
    log::info!(
        "Launcher update v{} downloading: {} bytes from {}, {kept} already here.",
        release.version,
        release.size,
        release.setup_url
    );
    let streamed = stream_to(&release.setup_url, &part, release.size).await;
    let reached = std::fs::metadata(&part).map_or(0, |meta| meta.len());
    let speed = fetch_speed(reached.saturating_sub(kept), started.elapsed().as_secs_f64());
    if let Err(e) = streamed {
        return Err(CheckError::Failed(format!("{e} (stopped at {reached} of {} bytes, {speed})", release.size)));
    }
    log::info!("Launcher update v{} setup downloaded at {speed}.", release.version);
    let hashing = part.clone();
    let hashed = host::spawn_blocking(move || hashes_of(&hashing)).await;
    let fetched = match hashed {
        Ok(Ok(hashes)) => Ok(hashes),
        Ok(Err(e)) => Err(format!("could not read the downloaded setup: {e}")),
        Err(e) => Err(format!("could not read the downloaded setup: {e}")),
    };
    let checked = fetched.map_err(CheckError::Failed).and_then(|(len, sha512, sha256)| {
        if len != release.size {
            return Err(refuse(format!("the setup is {len} bytes, but GitHub lists {}", release.size)));
        }
        if release.sha256_hex.as_ref().is_some_and(|expected| *expected != hex::encode(&sha256)) {
            return Err(refuse("the setup does not match the SHA-256 digest GitHub lists".into()));
        }
        let ready = Ready {
            release: release.clone(),
            sha512_base64: base64::engine::general_purpose::STANDARD.encode(&sha512),
            signature: signature.clone(),
        };
        verify_ready(&ready).map_err(refuse)?;
        Ok(ready)
    });
    let ready = match checked {
        Ok(ready) => ready,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&folder);
            return Err(e);
        }
    };
    std::fs::rename(&part, setup_path(dir, &ready)).map_err(|e| format!("could not keep the setup: {e}"))?;
    write_json(&folder.join(READY_NAME), &ready)?;
    log::info!(
        "Launcher update v{} downloaded and its signature checked in {} ms.",
        release.version,
        started.elapsed().as_millis()
    );
    Ok(ready)
}

// Formats a download speed in kilobytes a second, for the log.
fn fetch_speed(bytes: u64, secs: f64) -> String {
    let speed = if secs > 0.0 { bytes as f64 / 1024.0 / secs } else { 0.0 };
    format!("{speed:.1} KB/s")
}

// Returns the first line of setup's last run in its log and that run's other lines, progress steps left out.
fn last_setup_run(text: &str) -> Option<(&str, Vec<&str>)> {
    let at = text.rfind(SETUP_RUN_START)?;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut lines = text[line_start..].lines();
    let head = lines.next()?;
    let notes: Vec<&str> = lines.filter(|line| !setup_progress(line)).collect();
    let skip = notes.len().saturating_sub(SETUP_LINES);
    Some((head, notes.into_iter().skip(skip).collect()))
}

// Tells whether a setup log line is only a progress step such as "[time] [ 40.0%] Copying files…".
fn setup_progress(line: &str) -> bool {
    line.split_once("] [")
        .and_then(|(_, rest)| rest.split_once("%]"))
        .is_some_and(|(percent, _)| percent.trim().parse::<f32>().is_ok())
}

// Copies setup's last finished run into this log once, so logs sent from About show how the last update went.
fn report_setup_run(app: &App) {
    let (Some(data), Some(dir)) = (app.try_backend().map(|state| state.user_data.clone()), updates_dir(app)) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(data.join("logs").join("installer.log")) else {
        return;
    };
    let finished = |notes: &Vec<&str>| notes.last().is_some_and(|line| line.contains(SETUP_RUN_END));
    let Some((head, notes)) = last_setup_run(&text).filter(|(_, notes)| finished(notes)) else {
        return;
    };
    let seen = dir.join(SETUP_LOG_SEEN_NAME);
    if std::fs::read_to_string(&seen).is_ok_and(|was| was.trim() == head.trim()) {
        return;
    }
    let clean = notes.last().is_some_and(|line| line.trim_end().ends_with("exit: 0"));
    log::info!("Setup's last run: {}", head.split(" args=").next().unwrap_or(head));
    for line in notes {
        match clean {
            true => log::info!("  setup {line}"),
            false => log::warn!("  setup {line}"),
        }
    }
    let noted = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&seen, head.trim()));
    if let Err(e) = noted {
        log::debug!("Could not note setup's last run as reported: {e}");
    }
}

// Reads the recorded ready update when its setup is still on disk at the listed size.
fn ready_on_disk(dir: &Path) -> Option<Ready> {
    let ready: Ready = read_json(&download_dir(dir).join(READY_NAME))?;
    let fits = safe_file_name(&ready.release.setup_name)
        && std::fs::metadata(setup_path(dir, &ready)).ok()?.len() == ready.release.size;
    fits.then_some(ready)
}

// Reads a file through and gives its length and sha512.
fn sha512_file(path: &Path) -> std::io::Result<(u64, Vec<u8>)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut len = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        len += read as u64;
    }
    Ok((len, hasher.finalize().to_vec()))
}

// Tells whether the downloaded setup still hashes and verifies as recorded.
async fn still_whole(dir: &Path, ready: &Ready) -> bool {
    let setup = setup_path(dir, ready);
    let hashed = host::spawn_blocking(move || sha512_file(&setup)).await;
    let Ok(Ok((len, digest))) = hashed else {
        return false;
    };
    len == ready.release.size
        && base64::engine::general_purpose::STANDARD.encode(digest) == ready.sha512_base64
        && verify_ready(ready).is_ok()
}

// Deletes the downloaded update and any unpacked copy of it beside the install.
fn discard(dir: &Path) {
    let folder = download_dir(dir);
    if !folder.exists() {
        return;
    }
    if let Some(install) = install_dir() {
        let staged = install.join(STAGED_DIR_NAME);
        if staged.join(STAGE_STAMP_NAME).is_file() {
            let _ = std::fs::remove_dir_all(staged);
        }
    }
    let _ = std::fs::remove_dir_all(&folder);
    log::info!("Dropped the downloaded launcher update.");
}

// Runs setup with /STAGE at low priority and tells whether it unpacked within the time allowed.
async fn stage(setup: &Path, install: &Path) -> bool {
    use super::process::CREATE_NO_WINDOW;
    use std::os::windows::process::CommandExt;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

    let mut command = std::process::Command::new(setup);
    command
        .arg("/STAGE")
        .arg("--install-dir")
        .arg(install)
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    if let Some(dir) = setup.parent() {
        command.current_dir(dir);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            log::warn!("Could not start setup to unpack the update: {e}");
            return false;
        }
    };
    let deadline = Instant::now() + STAGE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    log::warn!("Setup could not unpack the update ({status}).");
                }
                return status.success();
            }
            Ok(None) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(100)).await,
            other => {
                log::warn!("Setup did not finish unpacking the update ({other:?}), stopping it.");
                let _ = child.kill();
                return false;
            }
        }
    }
}

// ------------ Installing Updates ------------
// Hands the checked setup over in /UPDATE mode, tried once per build for an automatic install, and the startup gate
// that installs an unpacked newer update before the main window shows.

// ------------ Installing ------------
// Setup runs in /UPDATE mode with this process and folder, waits for the exit, swaps the version in and reopens it.
// An automatic install takes only a newer version, once per build, without a window on a hidden boot launch.

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttemptMarker {
    version: String,
    sha512_base64: String,
    attempts: u32,
    #[serde(default)]
    from_version: String,
}

impl AttemptMarker {
    // Tells whether this marker is for the same update and the same running version.
    fn covers(&self, ready: &Ready, local_version: &str) -> bool {
        self.version == ready.release.version
            && self.sha512_base64 == ready.sha512_base64
            && self.from_version == local_version
    }

    // Tells whether the automatic install attempts for the release are used up.
    fn exhausted(&self) -> bool {
        self.attempts >= AUTO_INSTALL_ATTEMPTS
    }
}

// Reads the saved record of automatic install attempts, if any.
fn read_attempts(dir: &Path) -> Option<AttemptMarker> {
    read_json(&dir.join(ATTEMPT_MARKER_NAME))
}

// Counts one more install attempt for this update from this version and saves it.
fn record_attempt(dir: &Path, ready: &Ready, local_version: &str) -> Result<(), String> {
    let attempts =
        read_attempts(dir).filter(|marker| marker.covers(ready, local_version)).map_or(0, |marker| marker.attempts);
    let marker = AttemptMarker {
        version: ready.release.version.clone(),
        sha512_base64: ready.sha512_base64.clone(),
        attempts: attempts.saturating_add(1),
        from_version: local_version.to_string(),
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    write_json(&dir.join(ATTEMPT_MARKER_NAME), &marker)
}

// Tells whether this update already used up its automatic install attempts.
fn auto_attempts_exhausted(dir: &Path, ready: &Ready) -> bool {
    read_attempts(dir).is_some_and(|marker| marker.covers(ready, host::VERSION) && marker.exhausted())
}

// Keeps the notes of the release being installed, so the updated launcher can show what is new once.
fn keep_whats_new(dir: &Path, release: &Release) {
    let note = json!({ "version": release.version, "notes": release.notes });
    if let Err(e) = write_json(&dir.join(WHATS_NEW_NAME), &note) {
        log::warn!("install-and-restart: could not keep the release notes for after the update: {e}");
    }
}

// Returns the kept release notes once when they belong to this version, deleting the note either way.
fn take_whats_new_from(dir: &Path, version: &str) -> Option<Value> {
    let path = dir.join(WHATS_NEW_NAME);
    let note: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).unwrap_or(Value::Null);
    let _ = std::fs::remove_file(&path);
    (note["version"].as_str() == Some(version)).then_some(note)
}

// Hands the window what is new in this version once after an update, or nothing.
pub(crate) async fn take_whats_new(app: &App) -> Result<Value, String> {
    let note = updates_dir(app).and_then(|dir| take_whats_new_from(&dir, host::VERSION));
    Ok(ok_with(json!({ "whatsNew": note })))
}

// Tells whether start-on-boot is on with a minimized or tray start.
fn boot_action_hides_window(start_on_boot: &Value, action: &Value) -> bool {
    *start_on_boot == Value::Bool(true) && matches!(action.as_str(), Some("minimized") | Some("tray"))
}

// Tells whether this is a boot start that keeps the window hidden.
fn boot_launch_stays_hidden(app: &App) -> bool {
    super::platform::is_boot_launch()
        && app.try_backend().is_some_and(|state| {
            boot_action_hides_window(
                &state.config.get("behavior.startOnBoot"),
                &state.config.get("behavior.startOnBootAction"),
            )
        })
}

// Builds setup's /UPDATE arguments with this process and the install folder, silent when headless.
fn setup_args(pid: u32, install_dir: &Path, headless: bool) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> =
        vec!["/UPDATE".into(), "--pid".into(), pid.to_string().into(), "--install-dir".into(), install_dir.into()];
    if headless {
        args.push("/S".into());
    }
    args
}

// Starts setup detached from the launcher so it survives the exit.
fn spawn_setup(setup: &Path, args: Vec<std::ffi::OsString>) -> Result<(), String> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    use std::os::windows::process::CommandExt;

    let mut command = std::process::Command::new(setup);
    command.args(args).creation_flags(DETACHED_PROCESS);
    if let Some(dir) = setup.parent() {
        command.current_dir(dir);
    }
    command.spawn().map(|_| ()).map_err(|e| format!("failed to start setup: {e}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallOutcome {
    Spawned,
    AutoExhausted,
}

// Hands off to setup once, and lets a later try run again when it did not start.
async fn install_and_restart(app: &App, auto: bool) -> Result<InstallOutcome, String> {
    if INSTALL_SPAWNED.swap(true, Ordering::SeqCst) {
        log::info!("install-and-restart: setup already started, ignoring.");
        return Ok(InstallOutcome::Spawned);
    }
    let result = hand_off(app, auto).await;
    if result != Ok(InstallOutcome::Spawned) {
        INSTALL_SPAWNED.store(false, Ordering::SeqCst);
    }
    result
}

// Checks the offered update once more, starts setup and exits the launcher, refusing what may not install.
async fn hand_off(app: &App, auto: bool) -> Result<InstallOutcome, String> {
    let ready = OFFER.read().clone().ok_or(NOTHING_READY)?;
    let dir = updates_dir(app).ok_or(NOTHING_READY)?;
    let order = order_of(&ready);
    match order {
        VersionOrder::Same => return Err(ALREADY_CURRENT.into()),
        VersionOrder::RemoteOlder if !rollback_allowed(app) => {
            return Err(format!(
                "Peebify {} is older than your v{} and rolling back is turned off.",
                ready.release.version,
                host::VERSION
            ));
        }
        _ => {}
    }
    if !auto_order_allowed(auto, order) {
        log::warn!("install-and-restart: automatic install of v{} refused, it is not newer", ready.release.version);
        return Err(AUTO_NOT_NEWER.into());
    }
    if auto && auto_attempts_exhausted(&dir, &ready) {
        log::warn!(
            "install-and-restart: automatic update to v{} skipped, it already failed once",
            ready.release.version
        );
        return Ok(InstallOutcome::AutoExhausted);
    }
    if !still_whole(&dir, &ready).await {
        log::warn!("install-and-restart: the downloaded v{} no longer matches its signature", ready.release.version);
        forget_offer(app, "the download is damaged");
        discard(&dir);
        return Err(DAMAGED.into());
    }
    let install = install_dir().ok_or(SETUP_WONT_START)?;
    let visible = super::window::main_view().is_some_and(|view| view.visible.unwrap_or(false));
    let headless = auto && !visible && boot_launch_stays_hidden(app);
    if let Err(e) = record_attempt(&dir, &ready, host::VERSION) {
        log::warn!("install-and-restart: could not record the update attempt: {e}");
    }
    keep_whats_new(&dir, &ready.release);
    spawn_setup(&setup_path(&dir, &ready), setup_args(std::process::id(), &install, headless)).map_err(|e| {
        log::warn!("install-and-restart: {e}");
        SETUP_WONT_START.to_string()
    })?;

    if let Some(state) = app.try_backend() {
        state.window.begin_exit();
    }
    super::window::hide_main();
    log::info!("install-and-restart: setup is installing v{}, exiting", ready.release.version);
    super::logger::flush();

    let app = app.clone();
    host::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(state) = app.try_backend() {
            state.game.playtime.checkpoint();
        }
        super::logger::end_session("update handoff");
        super::window::exit(0);
    });
    Ok(InstallOutcome::Spawned)
}

// Installs the offered update for the window, deferring an automatic one while something runs.
pub(crate) async fn restart_and_install_update(app: &App, args: &[Value]) -> Result<Value, String> {
    log::info!("Restart and update triggered from the views.");
    let auto = args.first().and_then(|params| params.get("auto")).and_then(Value::as_bool) == Some(true);
    if auto {
        if let Some(reason) = auto_install_blocker(app) {
            log::info!("Automatic launcher update deferred because {reason}.");
            return Ok(ok_with(json!({ "deferred": true })));
        }
    }
    match install_and_restart(app, auto).await {
        Ok(InstallOutcome::Spawned) => Ok(ok_response()),
        Ok(InstallOutcome::AutoExhausted) => Ok(ok_with(json!({ "deferred": true, "exhausted": true }))),
        Err(e) => {
            log::error!("updater.installAndRestart failed: {e}");
            *LAST_ERROR.write() = Some(e.clone());
            Ok(json!({ "success": false, "error": e }))
        }
    }
}

// ------------ Startup Gate ------------
// With automatic updates, a newer update already unpacked installs at the next start before the main window shows.
// The gate holds the window back while setup takes over, and lets it show if setup does not start.

// Reads the version stamped on the unpacked update beside the install, if any.
fn stamped_version(install: &Path) -> Option<String> {
    let stamp: Value = read_json(&install.join(STAGED_DIR_NAME).join(STAGE_STAMP_NAME))?;
    stamp["version"].as_str().map(str::to_string)
}

// Returns the downloaded update when it is newer, signed, unpacked and still has automatic attempts left.
fn staged_startup_update(app: &App) -> Option<Ready> {
    if !applies() || !checks_on(app) {
        return None;
    }
    let dir = updates_dir(app)?;
    let ready = ready_on_disk(&dir)?;
    let staged = install_dir().and_then(|install| stamped_version(&install));
    let usable = verify_ready(&ready).is_ok()
        && order_of(&ready) == VersionOrder::RemoteNewer
        && staged.as_deref() == Some(ready.release.version.as_str())
        && !auto_attempts_exhausted(&dir, &ready);
    usable.then_some(ready)
}

// Tells whether the main window is held back for a start-up install.
pub(crate) fn startup_update_active() -> bool {
    STARTUP_UPDATE_ACTIVE.load(Ordering::SeqCst)
}

// Holds the main window back when an unpacked update will install at start, and tells whether it did.
pub(crate) fn begin_startup_update_gate(app: &App) -> bool {
    let Some(state) = app.try_backend() else {
        return false;
    };
    if !auto_install_chosen(&state.config.get("behavior.updateBehavior")) || boot_launch_stays_hidden(app) {
        return false;
    }
    if auto_install_blocker(app).is_some() || staged_startup_update(app).is_none() {
        return false;
    }
    STARTUP_UPDATE_ACTIVE.store(true, Ordering::SeqCst);
    log::info!("Holding the main window to install the update unpacked in the background.");
    true
}

// Lets the held main window show, after a short grace when the view has not signalled yet.
fn release_startup_update_gate(app: &App) {
    if !STARTUP_UPDATE_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let Some(state) = app.try_backend() else {
        return;
    };
    let window = state.window.clone();
    if window.renderer_signaled() {
        window.ready_to_show(super::window::ReadySource::GateRelease);
        return;
    }
    host::spawn(async move {
        tokio::time::sleep(GATE_REVEAL_GRACE).await;
        window.ready_to_show(super::window::ReadySource::GateRelease);
    });
}

struct StartupGateGuard {
    app: App,
    armed: bool,
}

impl StartupGateGuard {
    // Makes a guard that releases the start-up window hold when dropped.
    fn new(app: &App) -> Self {
        Self { app: app.clone(), armed: true }
    }

    // Keeps the start-up window hold in place because setup took over.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartupGateGuard {
    // Releases the start-up window hold unless the guard was disarmed.
    fn drop(&mut self) {
        if self.armed {
            release_startup_update_gate(&self.app);
        }
    }
}

// Installs the unpacked update before the window opens, and tells whether setup started.
async fn run_startup_auto_update(app: &App) -> bool {
    let Some(ready) = staged_startup_update(app) else {
        return false;
    };
    log::info!(
        "Pre-window update: v{} -> v{}, unpacked in the background, handing off to setup before launch.",
        host::VERSION,
        ready.release.version
    );
    *OFFER.write() = Some(ready.clone());
    match install_and_restart(app, true).await {
        Ok(InstallOutcome::Spawned) => true,
        Ok(InstallOutcome::AutoExhausted) => {
            drop_unannounced_offer(&ready);
            false
        }
        Err(e) => {
            log::warn!("Pre-window update could not start setup: {e}");
            drop_unannounced_offer(&ready);
            false
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{allowed, backoff_until, boot_action_hides_window, read_attempts, record_attempt, setup_args, *};

    // ------------ Launcher Updates Tests ------------
    // Releases and versions read from GitHub, which update installs and when, the update settings, signatures against
    // the release key, and the hosts a download may reach.

    fn asset(name: &str) -> GhAsset {
        GhAsset {
            name: name.into(),
            size: 1234,
            browser_download_url: format!(
                "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/download/v/{name}"
            ),
            digest: None,
        }
    }

    fn gh(tag: &str, prerelease: bool, names: &[&str]) -> GhRelease {
        GhRelease {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            html_url: format!("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/{tag}"),
            assets: names.iter().map(|name| asset(name)).collect(),
            body: String::new(),
        }
    }

    fn release(version: &str) -> Release {
        Release {
            version: version.into(),
            page: RELEASES_PAGE.into(),
            setup_name: format!("Peebify-Launcher-Lite-Setup-{version}.exe"),
            setup_url: String::new(),
            size: 1,
            sha256_hex: None,
            sig_url: None,
            notes: String::new(),
        }
    }

    #[test]
    fn only_setups_last_run_is_reported_without_its_progress_steps() {
        let log = "[1] ---- peebify-installer start: setup v5.4.0 args=[\"/UPDATE\"]\n\
                   [2] [ 40.0%] Copying files…\n\
                   [3] ---- peebify-installer exit: 0\n\
                   [4] ---- peebify-installer start: setup v5.4.4 args=[\"/UPDATE\", \"--pid\"]\n\
                   [5] update: v5.4.0 -> v5.4.4\n\
                   [6] [ 72.2%] Installing update…\n\
                   [7] update: could not replace the launcher\n\
                   [8] [100.0%] Done\n\
                   [9] ---- peebify-installer exit: 1\n";
        let (head, notes) = last_setup_run(log).unwrap();
        assert!(head.starts_with("[4] ") && head.contains("--pid"), "{head}");
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(notes[1].contains("could not replace") && notes[2].ends_with("exit: 1"));
        assert!(setup_progress("[2026-12-11 19:39:28.685] [ 10.0%] Downloading…"));
        assert!(!setup_progress("[2026-12-11 20:31:51.384] update: complete"));
        assert_eq!(last_setup_run("no runs here"), None);
    }

    #[test]
    fn the_version_comes_from_the_tag() {
        assert_eq!(version_of_tag("v5.3.3").as_deref(), Some("5.3.3"));
        assert_eq!(version_of_tag("5.3.3").as_deref(), Some("5.3.3"));
        assert_eq!(version_of_tag(" V5.4.0-beta.2 ").as_deref(), Some("5.4.0-beta.2"));
        for bad in ["latest", "v5.3", "vv5.3.3", "", "release-5.3.3"] {
            assert_eq!(version_of_tag(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_setup_and_its_signature_are_picked_by_name_whatever_number_the_setup_carries() {
        let misnamed = gh("v5.2.1", false, &["notes.txt", "Peebify-Launcher-Lite-Setup-5.1.2.exe"]);
        let picked = release_of(&misnamed).unwrap();
        assert_eq!(
            (picked.version.as_str(), picked.setup_name.as_str()),
            ("5.2.1", "Peebify-Launcher-Lite-Setup-5.1.2.exe")
        );
        assert_eq!(picked.sig_url, None, "no .sig asset, so the release counts as unsigned");

        let signed = gh(
            "v5.3.3",
            false,
            &["Peebify-Launcher-Lite-Setup-5.3.3.exe.sig", "Peebify-Launcher-Lite-Setup-5.3.3.exe", "other.sig"],
        );
        let picked = release_of(&signed).unwrap();
        assert!(picked
            .sig_url
            .as_deref()
            .is_some_and(|url| url.ends_with("Peebify-Launcher-Lite-Setup-5.3.3.exe.sig")));

        let two = gh(
            "v5.3.3",
            true,
            &[
                "Peebify-Launcher-Lite-Setup-old.exe",
                "Peebify-Launcher-Lite-Setup-5.3.3.exe",
                "Peebify-Launcher-Lite-Setup-5.3.3.exe.sig",
            ],
        );
        assert!(release_of(&two).is_none(), "a pre-release is never offered");
        let two = GhRelease { prerelease: false, ..two };
        assert_eq!(release_of(&two).unwrap().setup_name, "Peebify-Launcher-Lite-Setup-5.3.3.exe");

        for names in [
            &["Peebify-Launcher-Setup-5.3.3.exe"][..],
            &["Peebify-Launcher-Lite-Setup-.exe"],
            &["Peebify-Launcher-Lite-Setup-5 3.exe"],
            &["Peebify-Launcher-Lite-Setup-5.3.3.zip"],
        ] {
            assert!(release_of(&gh("v5.3.3", false, names)).is_none(), "{names:?}");
        }
        assert!(release_of(&gh("nightly", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"])).is_none());
        let draft = GhRelease { draft: true, ..gh("v5.3.3", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"]) };
        assert!(release_of(&draft).is_none());
    }

    #[test]
    fn github_digests_and_pages_are_read_only_when_well_formed() {
        let hex = "ab".repeat(32);
        assert_eq!(sha256_of_digest(&format!("sha256:{}", hex.to_uppercase())), Some(hex.clone()));
        assert_eq!(sha256_of_digest(&format!("sha512:{hex}")), None);
        assert_eq!(sha256_of_digest("sha256:abc"), None);
        let mut odd = gh("v5.3.3", false, &["Peebify-Launcher-Lite-Setup-5.3.3.exe"]);
        odd.html_url = "https://evil.example/releases".into();
        assert_eq!(release_of(&odd).unwrap().page, RELEASES_PAGE);
    }

    #[test]
    fn the_latest_release_is_read_and_older_ones_are_offered_only_as_allowed_rollbacks() {
        assert_eq!(feed_url(), format!("{RELEASES_API}/latest"));
        let body = serde_json::to_vec(&json!({ "tag_name": "v5.3.3", "prerelease": true, "assets": [] })).unwrap();
        assert_eq!(parse_feed(&body).unwrap(), None);
        assert!(parse_feed(b"[]").is_err());
        assert_eq!(compare_versions("5.3.3", "5.3.2"), VersionOrder::RemoteNewer);
        assert_eq!(compare_versions("5.2.1", "5.3.2"), VersionOrder::RemoteOlder);
        assert_eq!(compare_versions("5.3.2", "5.3.2"), VersionOrder::Same);
        assert_eq!(compare_versions("nightly", "5.3.2"), VersionOrder::Same);
        assert!(offerable(VersionOrder::RemoteNewer, false));
        assert!(offerable(VersionOrder::RemoteOlder, true));
        assert!(!offerable(VersionOrder::RemoteOlder, false));
        assert!(!offerable(VersionOrder::Same, true));
    }

    #[test]
    fn an_automatic_update_only_installs_a_newer_build() {
        assert!(auto_order_allowed(true, VersionOrder::RemoteNewer));
        assert!(!auto_order_allowed(true, VersionOrder::Same));
        assert!(!auto_order_allowed(true, VersionOrder::RemoteOlder));
        assert!(auto_order_allowed(false, VersionOrder::RemoteOlder));
    }

    #[test]
    fn an_update_found_at_start_installs_at_once_only_with_automatic_updates_and_nothing_running() {
        let newer = VersionOrder::RemoteNewer;
        assert_eq!(found_update(true, true, newer, None), FoundUpdate::InstallNow);
        assert_eq!(found_update(false, true, newer, None), FoundUpdate::Offer, "already open, the countdown asks");
        assert_eq!(found_update(true, false, newer, None), FoundUpdate::Offer);
        assert_eq!(found_update(true, true, VersionOrder::RemoteOlder, None), FoundUpdate::Offer);
        assert_eq!(found_update(true, true, VersionOrder::Same, None), FoundUpdate::Offer);
        let game = auto_install_deferral(true, false);
        assert_eq!(found_update(true, true, newer, game), FoundUpdate::WaitFor("a game is running or launching"));
        let queue = auto_install_deferral(false, true);
        assert_eq!(found_update(true, true, newer, queue), FoundUpdate::WaitFor("a download job is running"));
    }

    #[test]
    fn only_the_auto_install_setting_counts_and_a_malformed_rollback_setting_refuses() {
        assert!(auto_install_chosen(&json!("auto-install")));
        assert!(!auto_install_chosen(&json!("notify")));
        assert!(!auto_install_chosen(&json!("auto")));
        assert!(!auto_install_chosen(&Value::Null));
        assert!(rollback_setting_allows(&json!(true)) && rollback_setting_allows(&json!("true")));
        for refused in [Value::Null, json!(1), json!("yes"), json!(false), json!("false")] {
            assert!(!rollback_setting_allows(&refused), "{refused}");
        }
        assert!(boot_action_hides_window(&json!(true), &json!("tray")));
        assert!(!boot_action_hides_window(&json!(false), &json!("tray")));
        assert!(!boot_action_hides_window(&json!(true), &json!("open")));
    }

    #[test]
    fn one_failed_attempt_stops_further_automatic_updates_to_that_build() {
        let dir = std::env::temp_dir().join(format!("peebify-lite-attempts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let build = Ready { release: release("9.9.9"), sha512_base64: "c2hh".into(), signature: String::new() };
        assert!(read_attempts(&dir).is_none());
        record_attempt(&dir, &build, "9.9.8").unwrap();
        let stored = read_attempts(&dir).unwrap();
        assert!(stored.covers(&build, "9.9.8") && stored.exhausted());
        assert!(!stored.covers(&build, "9.9.7"), "a different launcher build gets a fresh automatic attempt");
        let rebuilt = Ready { sha512_base64: "bmV3".into(), ..build };
        assert!(!stored.covers(&rebuilt, "9.9.8"), "a re-signed build gets its own attempt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unannounced_offer_is_dropped_only_while_it_is_still_the_one_on_offer() {
        let startup = Ready { release: release("9.9.9"), sha512_base64: "c2hh".into(), signature: String::new() };
        *OFFER.write() = Some(startup.clone());
        drop_unannounced_offer(&startup);
        assert!(OFFER.read().is_none());
        let newer = Ready { release: release("9.9.10"), ..startup.clone() };
        *OFFER.write() = Some(newer.clone());
        drop_unannounced_offer(&startup);
        assert_eq!(OFFER.read().as_ref(), Some(&newer));
        *OFFER.write() = None;
    }

    #[test]
    fn the_update_settings_map_between_the_config_and_the_interface() {
        let mut behavior = serde_json::Map::new();
        behavior.insert("updateBranch".into(), json!("beta"));
        behavior.insert("updateBehavior".into(), json!("sometimes"));
        heal_update_settings(&mut behavior);
        assert!(!behavior.contains_key("updateBranch"));
        assert_eq!(behavior["updateBehavior"], json!("auto-install"));
        let mut flat = serde_json::Map::new();
        settings_view(&behavior, &mut flat);
        assert_eq!(flat["updateBehavior"], json!("auto"));
        assert_eq!(setting_delta("updateBehavior", "auto").unwrap()["updateBehavior"], json!("auto-install"));
        assert_eq!(setting_delta("updateBehavior", "notify").unwrap()["updateBehavior"], json!("notify"));
        assert!(setting_delta("allowRollback", "true").is_none());
    }

    fn test_key(seed: u8) -> ed25519_dalek::SigningKey {
        ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
    }

    fn sign(key: &ed25519_dalek::SigningKey, version: &str, filename: &str, size: u64, sha: &str) -> String {
        use ed25519_dalek::Signer;
        let signature = key.sign(&signing_payload(version, filename, size, sha));
        base64::engine::general_purpose::STANDARD.encode(signature.to_bytes())
    }

    #[test]
    fn the_signing_payload_matches_the_release_signer() {
        assert_eq!(
            signing_payload("5.3.3", "Peebify-Launcher-Lite-Setup-5.3.3.exe", 1234, "c2hh"),
            b"peebify-release-v1\n5.3.3\nPeebify-Launcher-Lite-Setup-5.3.3.exe\n1234\nc2hh".to_vec()
        );
    }

    #[test]
    fn a_good_signature_passes_and_a_tampered_field_fails() {
        let key = test_key(7);
        let keys = [key.verifying_key()];
        let name = "Peebify-Launcher-Lite-Setup-5.1.2.exe";
        let sig = sign(&key, "5.2.1", name, 1234, "c2hh");
        let verify = |version: &str, filename: &str, size: u64, sha: &str| {
            verify_with_keys(&keys, version, filename, size, sha, Some(&sig))
        };
        assert!(verify("5.2.1", name, 1234, "c2hh").is_ok());
        assert!(verify("5.1.2", name, 1234, "c2hh").is_err(), "the tag's version is what is signed");
        assert!(verify("5.2.1", "Peebify-Launcher-Lite-Setup-5.2.1.exe", 1234, "c2hh").is_err());
        assert!(verify("5.2.1", name, 1235, "c2hh").is_err());
        assert!(verify("5.2.1", name, 1234, "c2hi").is_err());
        let stranger = sign(&test_key(9), "5.2.1", name, 1234, "c2hh");
        assert!(verify_with_keys(&keys, "5.2.1", name, 1234, "c2hh", Some(&stranger)).is_err());
        assert!(verify_with_keys(&[], "5.2.1", name, 1234, "c2hh", Some(&sig)).is_err(), "no key fails closed");
    }

    #[test]
    fn a_missing_or_malformed_signature_is_refused() {
        let keys = [test_key(7).verifying_key()];
        let check = |sig: Option<&str>| verify_with_keys(&keys, "5.3.3", "setup.exe", 1, "c2hh", sig);
        assert!(check(None).unwrap_err().contains("not signed"));
        assert!(check(Some(" \n")).unwrap_err().contains("not signed"));
        assert!(check(Some("not base64!")).unwrap_err().contains("malformed"));
        let short = base64::engine::general_purpose::STANDARD.encode([0u8; 63]);
        assert!(check(Some(&short)).unwrap_err().contains("wrong length"));
    }

    #[test]
    fn the_compiled_release_key_decodes() {
        assert_eq!(trusted_release_keys().len(), RELEASE_PUBLIC_KEYS.len());
        assert!(!RELEASE_PUBLIC_KEYS.is_empty());
    }

    #[test]
    fn only_https_github_hosts_are_reached() {
        for good in [
            "https://api.github.com/repos/Peebify-Launcher/peebify-launcher-lite/releases/latest",
            "https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/download/v5.3.3/x.exe",
            "https://objects.githubusercontent.com/github-production-release-asset/x",
            "https://release-assets.githubusercontent.com/x",
            "https://GitHub.com:443/x",
        ] {
            assert!(allowed(good), "{good}");
        }
        for bad in [
            "http://github.com/x",
            "https://github.com.evil.com/x",
            "https://evilgithubusercontent.com/x",
            "https://githubusercontent.com.evil.com/x",
            "https://github.com:8443/x",
            "https://user@github.com/x",
            "https://gist.github.io/x",
            "file:///C:/x.exe",
            "not a url",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
        assert!(is_release_page("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/v5.3.3"));
        assert!(!is_release_page("https://objects.githubusercontent.com/x"));
    }

    fn headers(pairs: &[(&'static str, &str)]) -> reqwest::header::HeaderMap {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn a_rate_limit_backs_off_until_github_says() {
        let now = 1_700_000_000_000;
        let spent = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1700000600")]);
        assert_eq!(backoff_until(403, &spent, now), Some(1_700_000_600_000));
        assert_eq!(backoff_until(429, &headers(&[("retry-after", "30")]), now), Some(now + 30_000));
        assert_eq!(backoff_until(403, &headers(&[("retry-after", "90")]), now), Some(now + 90_000));
        assert_eq!(backoff_until(429, &headers(&[]), now), Some(now + DEFAULT_BACKOFF_MS));
        assert_eq!(
            backoff_until(403, &headers(&[("x-ratelimit-remaining", "12")]), now),
            None,
            "a plain 403 is no limit"
        );
        assert_eq!(backoff_until(200, &spent, now), None);
        let past = headers(&[("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "1")]);
        assert_eq!(backoff_until(403, &past, now), Some(now + 1000));
        assert_eq!(backoff_until(429, &headers(&[("retry-after", "99999999")]), now), Some(now + MAX_BACKOFF_MS));

        assert_eq!(next_wait(now, 0), CHECK_INTERVAL);
        assert_eq!(next_wait(now, now + 600_000), Duration::from_millis(601_000));
        assert_eq!(next_wait(now, now + MAX_BACKOFF_MS), CHECK_INTERVAL);
    }

    #[test]
    fn only_a_signed_check_failure_reads_as_refused() {
        assert_eq!(CheckError::Limited(String::new()).user_facing(), RATE_LIMITED);
        assert_eq!(CheckError::Refused(String::new()).user_facing(), REFUSED);
        assert_eq!(CheckError::from("x".to_string()).user_facing(), CHECK_FAILED);
    }

    #[test]
    fn setup_gets_the_update_switches() {
        let text = |headless| -> Vec<String> {
            let args = setup_args(42, Path::new(r"D:\Peebify"), headless);
            args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        assert_eq!(text(false), ["/UPDATE", "--pid", "42", "--install-dir", r"D:\Peebify"]);
        assert_eq!(text(true).last().map(String::as_str), Some("/S"), "a hidden boot launch updates without a window");
    }

    #[test]
    fn a_ready_record_round_trips_and_a_mismatched_hash_fails_its_check() {
        let key = test_key(7);
        let name = "Peebify-Launcher-Lite-Setup-5.3.3.exe";
        let signature = sign(&key, "5.3.3", name, 1, "c2hh");
        let ready = Ready { release: release("5.3.3"), sha512_base64: "c2hh".into(), signature };
        let parsed: Ready = serde_json::from_slice(&serde_json::to_vec(&ready).unwrap()).unwrap();
        assert_eq!(parsed, ready);
        assert!(verify_ready(&ready).is_err(), "signed by a test key, not the release key");
    }
}
