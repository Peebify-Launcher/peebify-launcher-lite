// ------------ Update Downloads ------------
// One client for the GitHub API and the downloads, and the signature and setup brought into download/, checked
// against GitHub's size and digest and the release key, then recorded in ready.json.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};

use super::super::host::{self, App};
use super::{
    feed_url, parse_feed, safe_file_name, verify_ready, Ready, Release, API_MAX_BYTES, API_TIMEOUT, API_VERSION,
    BACKOFF_UNTIL, CHECK_FAILED, CHECK_INTERVAL, DEFAULT_BACKOFF_MS, DIR_NAME, DOWNLOAD_DIR_NAME, FEED_NAME,
    INSTALL_MANIFEST_NAME, MAX_BACKOFF_MS, MAX_REDIRECTS, RATE_LIMITED, READY_NAME, REFUSED, SETUP_MAX_BYTES,
    SIG_MAX_BYTES, STAGED_DIR_NAME, STAGE_STAMP_NAME, STAGE_TIMEOUT, USER_AGENT,
};

// ------------ GitHub Requests ------------
// Only https to github.com, api.github.com and *.githubusercontent.com is allowed, redirects included.
// The ETag kept in feed.json makes an unchanged answer free, and a rate limit holds every check back until reset.

#[derive(Debug)]
pub(super) enum CheckError {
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
    pub(super) fn user_facing(&self) -> &'static str {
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
pub(super) fn allowed(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| allowed_url(&url))
}

// Tells whether an address is a page on github.com itself.
pub(super) fn is_release_page(url: &str) -> bool {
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
        super::super::http::builder()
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
pub(super) fn backoff_until(status: u16, headers: &reqwest::header::HeaderMap, now_ms: i64) -> Option<i64> {
    if status != 403 && status != 429 {
        return None;
    }
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<i64>().ok();
    let until = match (super::super::http::retry_after_secs(headers), number("x-ratelimit-remaining")) {
        (Some(secs), _) => now_ms + i64::try_from(secs).unwrap_or(i64::MAX / 2).saturating_mul(1000),
        (None, Some(0)) => number("x-ratelimit-reset").map_or(now_ms + DEFAULT_BACKOFF_MS, |reset| reset * 1000),
        (None, _) if status == 429 => now_ms + DEFAULT_BACKOFF_MS,
        _ => return None,
    };
    Some(until.clamp(now_ms + 1000, now_ms + MAX_BACKOFF_MS))
}

// Returns how long to wait before the next check, shorter when a rate limit resets sooner.
pub(super) fn next_wait(now_ms: i64, backoff_until: i64) -> Duration {
    let wait = backoff_until - now_ms;
    let interval = CHECK_INTERVAL.as_millis() as i64;
    if wait > 0 && wait < interval {
        Duration::from_millis(wait as u64 + 1000)
    } else {
        CHECK_INTERVAL
    }
}

// Reads a JSON file, or nothing when it is missing or does not parse.
pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

// Writes a JSON file through a temporary file so a crash never leaves half of it.
pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, bytes)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

// Asks GitHub for the latest release with the saved ETag, honouring and recording rate limits.
pub(super) async fn fetch_feed(dir: &Path) -> Result<Option<Release>, CheckError> {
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
    let response = request.send().await.map_err(|e| format!("GitHub did not answer: {}", super::super::http::describe(&e)))?;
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
            let body = super::super::http::read_text_capped(response, &url, API_MAX_BYTES).await?;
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
pub(super) fn updates_dir(app: &App) -> Option<PathBuf> {
    app.try_backend().map(|state| state.user_data.join(DIR_NAME))
}

// Returns the folder the update's setup and signature are downloaded into.
fn download_dir(dir: &Path) -> PathBuf {
    dir.join(DOWNLOAD_DIR_NAME)
}

// Returns where the downloaded setup of an update is kept.
pub(super) fn setup_path(dir: &Path, ready: &Ready) -> PathBuf {
    download_dir(dir).join(&ready.release.setup_name)
}

// Gives the folder the running launcher is installed in.
pub(super) fn install_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
}

// Tells whether fetching ahead applies, which needs a release build in a real install.
pub(super) fn applies() -> bool {
    !cfg!(debug_assertions) && install_dir().is_some_and(|dir| dir.join(INSTALL_MANIFEST_NAME).is_file())
}

// Downloads a release's signature text, capped in size.
async fn fetch_signature(url: &str) -> Result<String, String> {
    let response = client()
        .get(url)
        .timeout(API_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("the signature download failed: {}", super::super::http::describe(&e)))?;
    if !response.status().is_success() {
        return Err(format!("the signature download answered HTTP {}", response.status().as_u16()));
    }
    Ok(super::super::http::read_text_capped(response, url, SIG_MAX_BYTES).await?.trim().to_string())
}

// Streams the setup to a file, refusing more bytes than listed, and returns its length and hashes.
async fn stream_to(url: &str, dest: &Path, size: u64) -> Result<(u64, Vec<u8>, Vec<u8>), String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let response = client()
        .get(url)
        .send()
        .await
        .map_err(|e| format!("the setup download failed: {}", super::super::http::describe(&e)))?;
    if !response.status().is_success() {
        return Err(format!("the setup download answered HTTP {}", response.status().as_u16()));
    }
    if let Some(announced) = response.content_length().filter(|announced| *announced != size) {
        return Err(format!("GitHub sent {announced} bytes for a setup it lists at {size}"));
    }
    let mut file =
        tokio::fs::File::create(dest).await.map_err(|e| format!("could not create {}: {e}", dest.display()))?;
    let (mut sha512, mut sha256, mut len) = (Sha512::new(), Sha256::new(), 0u64);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("the setup download broke off: {}", super::super::http::describe(&e)))?;
        len += chunk.len() as u64;
        if len > size {
            return Err(format!("GitHub sent more than the {size} bytes it lists"));
        }
        sha512.update(&chunk);
        sha256.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| format!("could not write the setup: {e}"))?;
    }
    file.flush().await.map_err(|e| format!("could not write the setup: {e}"))?;
    Ok((len, sha512.finalize().to_vec(), sha256.finalize().to_vec()))
}

// Downloads and checks a release's signature and setup, then records it as ready.
pub(super) async fn download(dir: &Path, release: &Release) -> Result<Ready, CheckError> {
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
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).map_err(|e| format!("could not create {}: {e}", folder.display()))?;
    let part = folder.join(format!("{}.part", release.setup_name));
    let started = Instant::now();
    let fetched = stream_to(&release.setup_url, &part, release.size).await;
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

// Reads the recorded ready update when its setup is still on disk at the listed size.
pub(super) fn ready_on_disk(dir: &Path) -> Option<Ready> {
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
pub(super) async fn still_whole(dir: &Path, ready: &Ready) -> bool {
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
pub(super) fn discard(dir: &Path) {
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
pub(super) async fn stage(setup: &Path, install: &Path) -> bool {
    use super::super::process_utils::CREATE_NO_WINDOW;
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
