// ------------ Reverse: 1999 (Bluepoch) ------------
// Talks to the Bluepoch servers for Reverse: 1999: latest version, packages, news and activity requests.
// Holds its install, diff clean-up and repair. Replies may come scrambled or gzipped, and backup hosts take over.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{self, archive_space, JobCore};
use crate::backend::downloads::install::{package_preview, Preview};
use crate::backend::downloads::manifest::{
    origin_of, Before, Container, Cx, Entry, Hash, Leftover, Leftovers, Manifest, Policy, Publisher,
};
use crate::backend::downloads::queue::Phase;
use crate::backend::library::game_profiles;
use crate::backend::library::launch::local_game_version_at;
use crate::backend::system::fs_util::{manifest_key, md5_hex, safe_join, same_version};
use crate::backend::system::{host, http};

pub const VERSION_FILE: &str = "reverse1999_version.ini";

const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const API_TIMEOUT: Duration = Duration::from_secs(30);

const PAIR_KEY: u8 = 0xED;

// Unscrambles a response body in place, two bytes at a time.
fn deobfuscate(buf: &mut [u8]) {
    for pair in buf.chunks_exact_mut(2) {
        let key = (pair[0] ^ pair[1]) ^ PAIR_KEY;
        pair[0] ^= key;
        pair[1] ^= key;
    }
}

// Unzips a gzip body within the response size cap, or returns None when it is not gzip or too big.
fn gunzip(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 2 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return None;
    }
    let mut out = Vec::new();
    let read = flate2::read::GzDecoder::new(bytes)
        .take(http::MAX_IN_MEMORY_RESPONSE + 1)
        .read_to_end(&mut out);
    if out.len() as u64 > http::MAX_IN_MEMORY_RESPONSE {
        return None;
    }
    match read {
        Ok(_) => Some(out),
        Err(_) if !out.is_empty() => Some(out),
        Err(_) => None,
    }
}

// Parses bytes as JSON, skipping a byte order mark, or returns None.
fn parse_json(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

// Decodes a response body that may be plain, gzipped or scrambled, erroring when none gives JSON.
fn decode_payload(bytes: &[u8]) -> Result<Value, String> {
    let inflated = gunzip(bytes);
    let plain = [Some(bytes), inflated.as_deref()];
    plain
        .iter()
        .flatten()
        .find_map(|candidate| parse_json(candidate))
        .or_else(|| {
            plain.iter().flatten().find_map(|candidate| {
                let mut decoded = candidate.to_vec();
                deobfuscate(&mut decoded);
                parse_json(&decoded)
            })
        })
        .ok_or_else(|| {
            "Bluepoch API returned a body that is not JSON in any known encoding.".to_string()
        })
}

pub struct ApiConfig {
    hot_update: Vec<String>,
    activity: Vec<String>,
    pub game_id: String,
    channel_id: i64,
    sub_channel_id: String,
    os_type: i64,
    env_type: i64,
    lang: String,
}

// Reads the API hosts and request settings from the profile, erroring when hosts or id are missing.
pub fn api_config(profile: &Value) -> Result<ApiConfig, String> {
    let hot_update = game_profiles::endpoint_list(profile, "bpHotUpdateUrls");
    if hot_update.is_empty() {
        return Err("profile is missing 'bpHotUpdateUrls' for the Bluepoch API".to_string());
    }
    let game_id = profile
        .get("bpGameId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("profile is missing 'bpGameId' for the Bluepoch API")?
        .to_string();

    Ok(ApiConfig {
        hot_update,
        activity: game_profiles::endpoint_list(profile, "bpActivityUrls"),
        game_id,
        channel_id: setting(profile, "bpChannelId", Value::as_i64)?,
        sub_channel_id: setting(profile, "bpSubChannelId", Value::as_str)?.to_string(),
        os_type: setting(profile, "bpOsType", Value::as_i64)?,
        env_type: setting(profile, "bpEnvType", Value::as_i64)?,
        lang: setting(profile, "bpLang", Value::as_str)?.to_string(),
    })
}

// Reads a request setting from the profile, falling back to the built-in profile for the game.
fn setting<'a, T>(
    profile: &'a Value,
    key: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Result<T, String> {
    profile
        .get(key)
        .and_then(&read)
        .or_else(|| crate::backend::library::game_profiles::known_profile("re1999")?.get(key).and_then(&read))
        .ok_or_else(|| format!("profile is missing '{key}' for the Bluepoch API"))
}

impl ApiConfig {
    // Returns the request signature for the installed version.
    fn sign(&self, current_version: &str) -> String {
        md5_hex(
            format!(
                "{}_{}_{}_{}_{}_{}",
                self.game_id,
                self.os_type,
                self.env_type,
                self.channel_id,
                self.sub_channel_id,
                current_version
            )
            .as_bytes(),
        )
    }

    // Builds the signed body of an update request from the installed and target versions.
    fn update_body(&self, current_version: &str, target_version: Option<&str>) -> Value {
        json!({
            "gameId": self.game_id,
            "osType": self.os_type,
            "envType": self.env_type,
            "channelId": self.channel_id,
            "subChannelId": self.sub_channel_id,
            "currentVersion": current_version,
            "sign": self.sign(current_version),
            "targetVersion": target_version,
        })
    }
}

// Returns the shared HTTP client with the API's short timeouts.
fn api_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        http::builder()
            .connect_timeout(API_CONNECT_TIMEOUT)
            .timeout(API_TIMEOUT)
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(15))
            .user_agent(http::USER_AGENT)
            .build()
            .unwrap_or_else(|_| http::client().clone())
    })
}

// Posts a request to one host and returns the decoded reply, erroring on anything but HTTP 200.
async fn post_once(url: &str, body: &Value, lang: &str) -> Result<Value, String> {
    let response = api_client()
        .post(url)
        .header("lang", lang)
        .header("Content-Type", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }
    let bytes = http::read_capped(response, url).await?;
    decode_payload(&bytes)
}

// Returns the remembered working host for each host list.
fn preferred_hosts() -> &'static Mutex<HashMap<String, usize>> {
    static PREFERRED: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    PREFERRED.get_or_init(|| Mutex::new(HashMap::new()))
}

// Returns the key a host list is remembered under.
fn host_list_key(hosts: &[String]) -> String {
    hosts.join("\n")
}

// Returns host indexes starting at the remembered one and wrapping round, from zero if it is out of range.
fn host_rotation(start: usize, len: usize) -> impl Iterator<Item = usize> {
    let start = if start < len { start } else { 0 };
    (0..len).map(move |offset| (start + offset) % len)
}

// Posts a request to each host in turn until one answers, then remembers that host for next time.
async fn post(hosts: &[String], path: &str, body: &Value, lang: &str) -> Result<Value, String> {
    let key = host_list_key(hosts);
    let start = preferred_hosts().lock().get(&key).copied().unwrap_or(0);
    let mut last = String::from("no Bluepoch host configured");
    for index in host_rotation(start, hosts.len()) {
        let url = format!("{}{path}", hosts[index].trim_end_matches('/'));
        match post_once(&url, body, lang).await {
            Ok(value) => {
                if index != start {
                    preferred_hosts().lock().insert(key, index);
                }
                return Ok(value);
            }
            Err(e) => {
                log::warn!("Bluepoch: {url} failed: {e}");
                last = e;
            }
        }
    }
    Err(last)
}

// Returns the data of a reply, erroring when the code is not 200 or the data is missing.
fn payload(response: &Value, what: &str) -> Result<Value, String> {
    let code = response.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 200 {
        let msg = response
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(format!("Bluepoch {what} returned code {code}: {msg}"));
    }
    response
        .get("data")
        .filter(|d| !d.is_null())
        .cloned()
        .ok_or_else(|| format!("Bluepoch {what} response had no data"))
}

// Asks the update API for the latest game version.
pub async fn latest_version(profile: &Value) -> Result<String, String> {
    let cfg = api_config(profile)?;
    let body = cfg.update_body("", None);
    let response = post(&cfg.hot_update, "/diff-update/version", &body, &cfg.lang).await?;
    let data = payload(&response, "diff-update/version")?;

    data.get("latestVersion")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Bluepoch diff-update/version had no latestVersion".to_string())
}

pub struct Package {
    pub version: String,
    pub parts: Vec<Entry>,
    pub download_bytes: u64,
    pub install_bytes: u64,
}

// Reads the size, checksum and unpacked size from a package URL's file name, or None if missing.
fn parse_package(url: &str) -> Option<(Entry, u64)> {
    let name = url.rsplit('/').next()?;
    if name.trim().is_empty() || name.contains('\\') {
        return None;
    }
    let stem = name.strip_suffix(".7z").unwrap_or(name);
    let parts: Vec<&str> = stem.split('_').map(str::trim).collect();
    let field = |key: &str| -> Option<&str> {
        parts
            .iter()
            .position(|p| *p == key)
            .and_then(|i| parts.get(i + 1))
            .copied()
    };

    let size: u64 = field("size")?.parse().ok()?;
    let md5 = field("md5")?;
    if md5.len() != 32 || !md5.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let origin = field("origin").and_then(|v| v.parse().ok()).unwrap_or(0);
    Some((Entry::new(name, size, Hash::parse(md5), url.replace(' ', "%20")), origin))
}

// Builds the package from a reply's package URLs, or None when none can be read.
fn package_from(node: &Value, version: &str) -> Option<Package> {
    let empty: Vec<Value> = Vec::new();
    let mut parts = Vec::new();
    let mut download_bytes = 0u64;
    let mut install_bytes = 0u64;

    for entry in node.get("packageUrls")?.as_array().unwrap_or(&empty) {
        let Some(url) = entry.as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some((part, origin)) = parse_package(url) else {
            log::warn!("Bluepoch: could not parse package metadata from {url}");
            continue;
        };
        download_bytes = download_bytes.saturating_add(part.size);
        install_bytes = install_bytes.saturating_add(origin);
        parts.push(part);
    }
    if parts.is_empty() {
        return None;
    }

    if let Some(real) = node
        .get("packageRealSize")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
    {
        install_bytes = real;
    }

    Some(Package {
        version: version.to_string(),
        parts,
        download_bytes,
        install_bytes,
    })
}

// Asks for the update to the latest version, preferring the diff package and else the full one.
pub async fn fetch_package(profile: &Value, current_version: &str) -> Result<Package, String> {
    let cfg = api_config(profile)?;
    let latest = latest_version(profile).await?;

    let body = cfg.update_body(current_version, Some(&latest));
    let response = post(&cfg.hot_update, "/diff-update/resource", &body, &cfg.lang).await?;
    let data = payload(&response, "diff-update/resource")?;

    let target = data
        .get("targetVersion")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&latest)
        .to_string();

    if let Some(delta) = data
        .get("diffPackage")
        .filter(|v| !v.is_null())
        .and_then(|node| package_from(node, &target))
    {
        log::info!(
            "Bluepoch: delta package for {current_version} -> {target} ({} parts).",
            delta.parts.len()
        );
        return Ok(delta);
    }

    let full = data
        .get("fullPackage")
        .filter(|v| !v.is_null())
        .and_then(|node| package_from(node, &target))
        .ok_or("Bluepoch diff-update/resource listed no usable package")?;
    log::info!(
        "Bluepoch: full package for {target} ({} parts, {} bytes compressed).",
        full.parts.len(),
        full.download_bytes
    );
    Ok(full)
}

// Returns the hot update's temporary staging folders inside the game's data folder.
pub fn staging_dirs(install_path: &Path, executable_name: &str) -> Vec<PathBuf> {
    let root = game_profiles::data_dir(install_path, executable_name)
        .join("StreamingAssets")
        .join("PersistentRoot");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("_tmp"))
        .map(|entry| entry.path())
        .collect()
}

// Returns the version the game's version file names, or None when it is missing or empty.
pub fn installed_version(install_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(install_path.join(VERSION_FILE)).ok()?;
    let version = text.trim_start_matches('\u{feff}').trim().to_string();
    (!version.is_empty()).then_some(version)
}

// Writes the installed version into the game's version file.
pub fn record_version(_sealed: &peebify_transfer::Sealed, install_path: &Path, version: &str) -> Result<(), String> {
    crate::backend::system::fs_util::write_atomic(&install_path.join(VERSION_FILE), version.as_bytes())
}

// Posts a news or activity request to the activity hosts and returns its data.
pub(crate) async fn activity_post(
    profile: &Value,
    path: &str,
    body: Value,
) -> Result<Value, String> {
    let cfg = api_config(profile)?;
    if cfg.activity.is_empty() {
        return Err("profile is missing 'bpActivityUrls'".to_string());
    }
    let response = post(&cfg.activity, path, &body, &cfg.lang).await?;
    payload(&response, path)
}

// ------------ Install Preview ------------
// The size of the game package.

// Returns the install preview with the full package's version, sizes and archive count.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let package = fetch_package(profile, "").await?;
    let parts = package.parts.len() as u64;
    Ok(package_preview(package.version.clone(), package.download_bytes, package.install_bytes, parts))
}

// ------------ Install ------------
// The game ships as 7z archives, asked for from the installed version, that unpack into the folder.
// They are fetched only while another version is recorded, and kept when the version file cannot be written.
pub(in crate::backend) struct Bluepoch;

impl Publisher for Bluepoch {
    // Builds the manifest of archives for the update, with none to fetch when that version is unpacked.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let current = installed_version(cx.dir).unwrap_or_default();
            let package = fetch_package(cx.profile, &current).await?;
            log::info!(
                "{} package {} resolved with {} archive(s).",
                game_profiles::display_name(cx.profile),
                package.version,
                package.parts.len()
            );
            let mirrors = origin_of(&package.parts);
            let containers = if crate::backend::downloads::extract::needs_unpack(cx.dir, &package.version) {
                vec![Container { parts: package.parts, ..Default::default() }]
            } else {
                Vec::new()
            };
            Ok(Manifest { version: package.version, containers, mirrors, ..Default::default() })
        })
    }

    // Returns the latest version the update API names.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": latest_version(profile).await? })) })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Returns the disk room the archives need while they unpack.
    fn write_space(&self, download: u64, _install: u64) -> (u64, f64) {
        archive_space(download, 0)
    }

    // Returns the installed version from the version file, else from the game's own files.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        installed_version(dir).or_else(|| local_game_version_at(dir))
    }

    // Tells the engine the archives may unpack into nested folders.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { nested: true, ..Policy::default() }
    }

    // Hands repair to this game's own repair, which clears the update staging.
    fn repair<'a>(&'a self, job: &'a Arc<JobCore>, dir: &'a Path, start_ms: i64) -> Option<BoxFuture<'a, Result<(), String>>> {
        Some(Box::pin(repair(job, dir, start_ms)))
    }

    // Writes the version files once the install is sealed, returning false when the game's own one fails.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            crate::backend::downloads::validator::update_game_config_file(sealed, dir, &manifest.version)?;
            match record_version(sealed, dir, &manifest.version) {
                Ok(()) => Ok(true),
                Err(e) => {
                    log::warn!("Could not write {VERSION_FILE}: {e}");
                    Ok(false)
                }
            }
        })
    }

    // Names the files a diff dropped and, while the game is closed, the update staging folders as left over.
    fn leftovers<'a>(&'a self, cx: &'a Cx<'a>, manifest: &'a Manifest, before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(async move {
            let dir = cx.dir.to_path_buf();
            let exe = game_profiles::executable_name(cx.profile).to_string();
            let process = game_profiles::client_process_name(cx.profile).to_string();
            let (from, to) = (before.version.clone(), manifest.version.clone());
            let archives: Vec<PathBuf> =
                manifest.containers.iter().flat_map(|c| &c.parts).filter_map(|part| safe_join(&dir, &part.path).ok()).collect();
            let unpacked = !archives.is_empty();
            let written =
                if unpacked { crate::backend::downloads::extract::archive_members(&archives).await } else { None };
            host::spawn_blocking(move || {
                let files = if unpacked { diff_leftovers(&dir, from.as_deref(), &to, written.as_ref()) } else { Vec::new() };
                let dirs = if game_running(&process) { Vec::new() } else { staging_leftovers(&dir, &exe) };
                Leftovers { files, dirs, ..Leftovers::default() }
            })
            .await
            .unwrap_or_default()
        })
    }

    // Tells the engine to keep the local index of installed files for Arknights.
    fn keeps_local_index(&self) -> bool {
        true
    }
}

// ------------ Clean-up ------------
// A diff's first archive unpacks metadata.json and deletions.json, naming its versions and the files it drops.
// Those files and notes are named as left over, except ones the diff wrote, plus staging folders while closed.
const DIFF_METADATA: &str = "metadata.json";
const DIFF_DELETIONS: &str = "deletions.json";
const MAX_DIFF_NOTE: u64 = 16 << 20;

#[derive(Debug, Default, PartialEq)]
pub struct Deletions {
    pub files: Vec<String>,
    pub refused: usize,
}

// Returns a path with forward slashes when every part is a plain name, or None otherwise.
pub fn relative_file(raw: &str) -> Option<String> {
    let path = raw.replace('\\', "/");
    let plain = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.starts_with(' ')
            && !part.ends_with(['.', ' '])
            && !part.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    };
    path.split('/').all(plain).then_some(path)
}

// Reads the deletions note into unique plain paths, counting the paths it refused.
pub fn deletions_from(text: &str) -> Option<Deletions> {
    let listed: Vec<Value> = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let mut seen = HashSet::new();
    let mut deletions = Deletions::default();
    for item in &listed {
        match item.as_str().and_then(relative_file) {
            Some(path) if seen.insert(manifest_key(&path)) => deletions.files.push(path),
            Some(_) => {}
            None => deletions.refused += 1,
        }
    }
    Some(deletions)
}

// Returns the app version a diff's package name carries, or None when it has none.
fn app_version(package: &str) -> Option<&str> {
    let fields: Vec<&str> = package.split('_').collect();
    fields.iter().position(|field| *field == "app").and_then(|i| fields.get(i + 1)).copied().filter(|v| !v.is_empty())
}

// Tells whether the diff metadata describes the move from this version to that one.
pub fn diff_moves(metadata: &Value, from: &str, to: &str) -> bool {
    let version = |key: &str| metadata.get(key).and_then(Value::as_str).and_then(app_version);
    !from.trim().is_empty()
        && !same_version(from, to)
        && version("old_version").is_some_and(|v| same_version(v, from))
        && version("new_version").is_some_and(|v| same_version(v, to))
}

// Reads a small note file in the game folder with its size, or None when missing or too big.
fn read_note(dir: &Path, name: &str) -> Option<(String, u64)> {
    let path = dir.join(name);
    let meta = std::fs::symlink_metadata(&path).ok().filter(|m| m.is_file() && m.len() <= MAX_DIFF_NOTE)?;
    Some((std::fs::read_to_string(&path).ok()?, meta.len()))
}

// Returns the files a diff from this version drops, with its two notes, keeping ones the diff wrote.
pub(super) fn diff_leftovers(dir: &Path, from: Option<&str>, to: &str, written: Option<&HashSet<String>>) -> Vec<Leftover> {
    let (Some(from), Some((metadata, metadata_len))) = (from, read_note(dir, DIFF_METADATA)) else {
        return Vec::new();
    };
    if !parse_json(metadata.as_bytes()).is_some_and(|m| diff_moves(&m, from, to)) {
        log::info!("Bluepoch: {DIFF_METADATA} in the game folder does not describe the update {from} -> {to}, so it is kept.");
        return Vec::new();
    }
    let mut files = vec![Leftover::sized(DIFF_METADATA, metadata_len)];
    let Some(written) = written else {
        log::warn!("Bluepoch: the files the {from} -> {to} diff wrote could not be listed, so the files {DIFF_DELETIONS} names are kept.");
        return files;
    };
    match read_note(dir, DIFF_DELETIONS).and_then(|(text, len)| Some((deletions_from(&text)?, len))) {
        Some((deletions, len)) => {
            if deletions.refused > 0 {
                log::warn!("Bluepoch: {} path(s) in {DIFF_DELETIONS} are not plain files inside the game folder and are kept.", deletions.refused);
            }
            let (shipped, dropped): (Vec<String>, Vec<String>) =
                deletions.files.into_iter().partition(|path| written.contains(&manifest_key(path)));
            for path in &shipped {
                log::warn!("Bluepoch: {DIFF_DELETIONS} names {path}, which the same diff ships, so it is kept.");
            }
            log::info!("Bluepoch: the {from} -> {to} diff drops {} file(s).", dropped.len());
            files.extend(dropped.into_iter().map(Leftover::new));
            files.push(Leftover::sized(DIFF_DELETIONS, len));
        }
        None => log::warn!("Bluepoch: {DIFF_DELETIONS} could not be read, so the files the diff drops are kept."),
    }
    files
}

// Returns the staging folders as paths relative to the game folder.
fn staging_leftovers(dir: &Path, exe: &str) -> Vec<Box<str>> {
    staging_dirs(dir, exe)
        .iter()
        .filter_map(|path| path.strip_prefix(dir).ok())
        .map(|rel| rel.to_string_lossy().replace('\\', "/").into())
        .collect()
}

// Tells whether the game is running, assuming it is when that cannot be checked.
fn game_running(process: &str) -> bool {
    let name = process.to_lowercase();
    name.is_empty()
        || crate::backend::system::process::snapshot_processes()
            .is_none_or(|list| list.iter().any(|(running, _)| *running == name))
}

// ------------ Repair ------------
// The game downloads its updates itself and publishes no file list, so repair can only clear its leftover update
// staging folders and let the game fetch them again.

// Clears the game's update staging folders so it downloads its update again, and reports what it did.
async fn repair(job: &Arc<JobCore>, game_path: &Path, start_ms: i64) -> Result<(), String> {
    let profile = job.profile();
    let name = game_profiles::display_name(profile);

    if let Some(too_deep) = game_profiles::path_budget_error(game_path, profile) {
        return Err(format!(
            "{too_deep} {name} downloads its updates itself, and it cannot write them from here. That is what the \"Could not find a part of the path\" notice in the game means. Move the install from Settings, Games, Install location, then start the game again."
        ));
    }

    let exe = game_profiles::client_process_name(profile);

    job.publish(
        Phase::Repairing,
        json!({
            "status": engine::status::REPAIRING,
            "message": format!("Clearing {name}'s update staging files..."),
        }),
    );

    let root = game_path.to_path_buf();
    let exe_name = exe.to_string();
    let cleared = host::spawn_blocking(move || clear_staging(&root, &exe_name))
        .await
        .unwrap_or(0);

    let duration = (chrono::Utc::now().timestamp_millis() - start_ms) as f64 / 1000.0;
    let message = if cleared > 0 {
        format!(
            "Cleared {cleared} leftover update folder{} in {duration:.1}s. Start {name} to download its update again.",
            if cleared == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "Nothing to clean up. {name} publishes no per-file list, so Peebify cannot checksum it. If the game still reports damaged files, reinstall it."
        )
    };
    log::info!("{name} repair: {message}");

    job.clear_update_cache();
    job.publish(
        Phase::Done,
        json!({ "status": engine::status::COMPLETED, "message": message }),
    );
    Ok(())
}

// Removes the update staging folders and returns how many it cleared.
fn clear_staging(install_path: &Path, executable_name: &str) -> u64 {
    let mut cleared = 0u64;
    for dir in staging_dirs(install_path, executable_name) {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => cleared += 1,
            Err(e) => log::warn!("Could not clear {}: {e}", dir.display()),
        }
    }
    cleared
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Reverse: 1999 (Bluepoch) Tests ------------

    #[test]
    fn host_rotation_starts_at_the_remembered_host_and_wraps() {
        assert_eq!(host_rotation(0, 2).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(host_rotation(1, 2).collect::<Vec<_>>(), [1, 0]);
        assert_eq!(host_rotation(2, 3).collect::<Vec<_>>(), [2, 0, 1]);
        assert_eq!(host_rotation(5, 2).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(host_rotation(0, 0).count(), 0);
    }

    #[test]
    fn missing_request_parameters_come_from_the_built_in_profile() {
        let bare = json!({ "bpHotUpdateUrls": ["https://a"], "bpGameId": "60001" });
        let cfg = api_config(&bare).unwrap();
        let builtin = crate::backend::library::game_profiles::profile("re1999");
        assert_eq!(Some(cfg.channel_id), builtin["bpChannelId"].as_i64());
        assert_eq!(Some(cfg.sub_channel_id.as_str()), builtin["bpSubChannelId"].as_str());
        assert_eq!(Some(cfg.os_type), builtin["bpOsType"].as_i64());
        assert_eq!(Some(cfg.env_type), builtin["bpEnvType"].as_i64());
        assert_eq!(Some(cfg.lang.as_str()), builtin["bpLang"].as_str());

        let custom = json!({
            "bpHotUpdateUrls": ["https://a"],
            "bpGameId": "60001",
            "bpChannelId": 7,
            "bpLang": "ja",
        });
        let cfg = api_config(&custom).unwrap();
        assert_eq!(cfg.channel_id, 7);
        assert_eq!(cfg.lang, "ja");
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn a_gzip_body_over_the_cap_is_refused() {
        let bomb = gzip(&vec![0u8; 40 * 1024 * 1024]);
        assert!(bomb.len() < 1024 * 1024);
        assert!(gunzip(&bomb).is_none());
        assert!(decode_payload(&bomb).is_err());
    }

    #[test]
    fn a_small_payload_parses_in_every_known_encoding() {
        let text = br#"{"code":200,"data":{"v":"2.1"}}"#;
        let mut hidden = text.to_vec();
        deobfuscate(&mut hidden);
        assert_ne!(hidden, text.to_vec());
        for body in [text.to_vec(), gzip(text), hidden.clone(), gzip(&hidden)] {
            assert_eq!(decode_payload(&body).unwrap()["data"]["v"], "2.1");
        }
        assert!(decode_payload(b"not json").is_err());
    }

    #[test]
    fn a_package_name_with_a_space_in_it_still_reads() {
        let url = "https://re-1999-kr.17996cdn.net/pc/pc4/ob-3.6.6/update-3.6.5/\
                   11514_3.6.5_patch_11514_3.6.5_90001_38615_total_276964338_origin_276964338 \
                   _size_95009604_md5_7103581dadf50c0c485e032d4fe3fc64_0.zip";
        let (part, origin) = parse_package(url).unwrap();
        assert_eq!((part.size, origin), (95_009_604, 276_964_338));
        assert_eq!(part.hash.expected(), "7103581dadf50c0c485e032d4fe3fc64");
        assert!(part.path.ends_with("origin_276964338 _size_95009604_md5_7103581dadf50c0c485e032d4fe3fc64_0.zip"));
        assert!(part.url().contains("origin_276964338%20_size_"), "the space is sent escaped");
        assert!(parse_package("https://cdn.example/game/ ").is_none());
    }

    #[test]
    fn host_lists_get_distinct_keys() {
        let hot = vec!["https://a".to_string(), "https://b".to_string()];
        let activity = vec!["https://c".to_string(), "https://d".to_string()];
        assert_ne!(host_list_key(&hot), host_list_key(&activity));
        assert_eq!(host_list_key(&hot), "https://a\nhttps://b");
    }

    #[test]
    fn deletions_keep_only_plain_relative_files_with_either_slash() {
        let text = r#"[
            "reverse1999_Data/StreamingAssets/Windows/bundles/a.dat",
            "reverse1999_Data\\StreamingAssets\\Windows\\audios\\Windows\\b.bnk",
            "REVERSE1999_DATA/StreamingAssets/Windows/bundles/A.dat",
            "../outside.dll", "/rooted.dll", "\\\\server\\share\\x.dll", "C:/Windows/x.dll", "C:x.dll",
            "a/./b.dat", "a//b.dat", "folder/", "", "trailing.", "space /x.dat", "wild*.dat", 7, null
        ]"#;
        let deletions = deletions_from(text).unwrap();
        assert_eq!(
            deletions.files,
            [
                "reverse1999_Data/StreamingAssets/Windows/bundles/a.dat",
                "reverse1999_Data/StreamingAssets/Windows/audios/Windows/b.bnk",
            ]
        );
        assert_eq!(deletions.refused, 14);
        assert!(deletions_from("{\"not\":\"a list\"}").is_none());
        assert!(deletions_from("not json").is_none());
        assert_eq!(deletions_from("\u{feff}[]").unwrap(), Deletions::default());
    }

    #[test]
    fn the_diff_metadata_names_the_versions_it_moves_between() {
        let metadata = json!({
            "old_version": "120399_res_111.0.1030_app_3.8.0_total_32000921261_md5_027d0950ab7d5079313982998968e8fd_jiagu.zip",
            "new_version": "122420_res_111.0.1065_app_3.9.0_total_33181309025_md5_90e775b9a72ad4b0fb36f9206efedde0_jiagu.zip",
            "deletion_count": 338,
        });
        assert!(diff_moves(&metadata, "3.8.0", "3.9.0"));
        assert!(!diff_moves(&metadata, "3.8.1", "3.9.0"));
        assert!(!diff_moves(&metadata, "3.8.0", "3.9.1"));
        assert!(!diff_moves(&metadata, "", "3.9.0"));
        assert!(!diff_moves(&json!({ "old_version": "3.8.0", "new_version": "3.9.0" }), "3.8.0", "3.9.0"));
    }

    fn diff_folder(tag: &str, old: &str, new: &str) -> crate::backend::system::fs_util::TempDir {
        let dir = crate::backend::system::fs_util::TempDir::new(tag);
        let metadata = json!({
            "old_version": format!("1_res_1_app_{old}_total_1_md5_0_jiagu.zip"),
            "new_version": format!("2_res_1_app_{new}_total_1_md5_0_jiagu.zip"),
        });
        dir.write(DIFF_METADATA, metadata.to_string().as_bytes());
        dir.write(DIFF_DELETIONS, br#"["reverse1999_Data/StreamingAssets/Windows/bundles/old.dat", "../escape.dat"]"#);
        dir
    }

    #[test]
    fn the_diff_notes_go_only_from_the_root_and_only_for_the_update_they_describe() {
        let dir = diff_folder("bp-diff", "3.8.0", "3.9.0");
        dir.write("reverse1999_Data/metadata.json", b"{}");
        let named: Vec<(String, Option<u64>)> =
            diff_leftovers(dir.path(), Some("3.8.0"), "3.9.0", Some(&HashSet::new())).into_iter().map(|f| (f.path.to_string(), f.size)).collect();
        let meta_len = std::fs::metadata(dir.path().join(DIFF_METADATA)).unwrap().len();
        let del_len = std::fs::metadata(dir.path().join(DIFF_DELETIONS)).unwrap().len();
        assert_eq!(
            named,
            [
                (DIFF_METADATA.to_string(), Some(meta_len)),
                ("reverse1999_Data/StreamingAssets/Windows/bundles/old.dat".to_string(), None),
                (DIFF_DELETIONS.to_string(), Some(del_len)),
            ]
        );

        assert!(diff_leftovers(dir.path(), Some("3.7.0"), "3.9.0", Some(&HashSet::new())).is_empty(), "a note from another update stays");
        assert!(diff_leftovers(dir.path(), Some("3.9.0"), "3.9.0", Some(&HashSet::new())).is_empty(), "a reinstall of the same version is no diff");
        assert!(diff_leftovers(dir.path(), None, "3.9.0", Some(&HashSet::new())).is_empty(), "an unknown installed version is no diff");

        let nested = crate::backend::system::fs_util::TempDir::new("bp-nested");
        nested.write("reverse1999_Data/metadata.json", b"{}");
        nested.write("reverse1999_Data/deletions.json", b"[\"x.dat\"]");
        assert!(diff_leftovers(nested.path(), Some("3.8.0"), "3.9.0", Some(&HashSet::new())).is_empty(), "only the root holds the diff's notes");
    }

    #[test]
    fn an_unreadable_deletion_list_keeps_itself_and_its_files() {
        let dir = diff_folder("bp-broken", "3.8.0", "3.9.0");
        dir.write(DIFF_DELETIONS, b"{ broken");
        let named: Vec<String> = diff_leftovers(dir.path(), Some("3.8.0"), "3.9.0", Some(&HashSet::new())).into_iter().map(|f| f.path.to_string()).collect();
        assert_eq!(named, [DIFF_METADATA]);
    }

    #[test]
    fn a_deleted_path_the_same_diff_ships_is_kept() {
        let dir = diff_folder("bp-shipped", "3.8.0", "3.9.0");
        dir.write(DIFF_DELETIONS, br#"["Data/Old.dat", "data\\Shipped.dat"]"#);
        let written: HashSet<String> = ["data/shipped.dat", "metadata.json", "deletions.json"].map(String::from).into();
        let names = |files: Vec<Leftover>| files.into_iter().map(|f| f.path.to_string()).collect::<Vec<_>>();

        let named = names(diff_leftovers(dir.path(), Some("3.8.0"), "3.9.0", Some(&written)));
        assert_eq!(named, [DIFF_METADATA, "Data/Old.dat", DIFF_DELETIONS]);

        let unlisted = names(diff_leftovers(dir.path(), Some("3.8.0"), "3.9.0", None));
        assert_eq!(unlisted, [DIFF_METADATA], "without the diff's own file list nothing it names is removed");
    }

    #[test]
    fn only_tmp_folders_under_persistent_root_are_named_as_staging() {
        let dir = crate::backend::system::fs_util::TempDir::new("bp-staging");
        let root = "reverse1999_Data/StreamingAssets/PersistentRoot";
        dir.write(&format!("{root}/_tmp1/a.dat"), b"a");
        dir.write(&format!("{root}/_tmpPatch/b.dat"), b"b");
        dir.write(&format!("{root}/bundles/c.dat"), b"c");
        dir.write(&format!("{root}/_tmpfile"), b"d");
        let mut named = staging_leftovers(dir.path(), "reverse1999.exe");
        named.sort();
        assert_eq!(named, [format!("{root}/_tmp1").into_boxed_str(), format!("{root}/_tmpPatch").into_boxed_str()]);
        assert!(game_running(""), "a game with no process name counts as running");
    }

    #[test]
    fn the_recorded_version_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!(
            "peebify-bluepoch-test-version-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        record_version(&peebify_transfer::Sealed::nothing_written(), &dir, "2.1.0").unwrap();
        record_version(&peebify_transfer::Sealed::nothing_written(), &dir, "2.2.0").unwrap();
        assert_eq!(installed_version(&dir).as_deref(), Some("2.2.0"));
        let tmp = dir.join(format!("{VERSION_FILE}.tmp"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while tmp.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!tmp.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
