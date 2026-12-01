// ------------ Girls' Frontline 2 ------------
// Girls' Frontline 2: Exilium, from its own launcher config, resource list and client archive.
// Its Version.txt keeps the bundles the game downloaded itself, so an update never removes those.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::Sealed;
use peebify_transfer::net::url_host;
use peebify_transfer::part::discard_part;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::extract::resolve_7z_binary;
use crate::backend::downloads::install::{combine_url, file_url, merge_parts, Preview};
use crate::backend::downloads::manifest::{self, Container, Cx, Hash, Manifest, Pack, Policy, Publisher};
use crate::backend::downloads::members;
use crate::backend::downloads::validator::{recorded, Record, Triage};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::{host, http};

pub const AB_DIR_PARTS: [&str; 4] = [
    "GF2_Exilium_Data",
    "LocalCache",
    "Data",
    "AssetBundles_Windows",
];
const AB_REMOTE_DIR: &str = "AssetBundles_Windows";
const AB_DEST_PREFIX: &str = "GF2_Exilium_Data/LocalCache/Data/AssetBundles_Windows/";
const LOCAL_VERSION_FILE: &str = "Version.txt";
const CLIENT_MARKER_FILE: &str = "GF2_Exilium_Data/LocalCache/.peebify-gf2.json";
const CONFIG_CACHE_TIMEOUT: Duration = Duration::from_secs(300);

pub struct Config {
    pub client_version: String,
    pub client_url: String,
    pub ab_version: String,
    pub ab_base: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub md5: String,
    pub size: u64,
    pub bucket: String,
    pub voice: Option<String>,
}

impl Entry {
    // Reads one Version.txt line into a bundle entry, or None when a field is missing or malformed.
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.trim().split('#');
        let path = fields.next()?;
        let md5 = fields.next()?;
        let size = fields.next()?.trim().parse().ok()?;
        let bucket = fields.next()?.trim();
        if md5.len() != 32 || bucket.is_empty() {
            return None;
        }
        let name = path.rsplit('/').next()?.trim();
        if name.is_empty() || name.contains('\\') {
            return None;
        }
        Some(Self {
            voice: voice_language(name),
            name: name.to_string(),
            md5: md5.trim().to_lowercase(),
            size,
            bucket: bucket.to_string(),
        })
    }

    // Formats the bundle as a Version.txt line in the game's own layout.
    fn manifest_line(&self) -> String {
        format!(
            "{{0}}/{}#{}#{}#{}",
            self.name,
            self.md5.to_uppercase(),
            self.size,
            self.bucket
        )
    }

    // Turns the bundle into a manifest entry under the asset bundle folder with its CDN URL.
    fn entry(&self, ab_base: &str) -> manifest::Entry {
        let url = file_url(ab_base, &format!("{AB_REMOTE_DIR}/{}/{}", self.bucket, self.name));
        manifest::Entry::new(format!("{AB_DEST_PREFIX}{}", self.name), self.size, Hash::parse(&self.md5), url).live()
    }
}

// Returns the language prefix of a voice pack name, or None for an ordinary bundle.
fn voice_language(name: &str) -> Option<String> {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    if stem.len() != 34 {
        return None;
    }
    let (Some(prefix), Some(hash)) = (stem.get(..2), stem.get(2..)) else {
        return None;
    };
    let looks_like_pack = prefix.chars().all(|c| c.is_ascii_uppercase())
        && hash.chars().all(|c| c.is_ascii_hexdigit());
    looks_like_pack.then(|| prefix.to_string())
}

// Returns the profile's launcher config URL, or the server's override for it, or an error when it has none.
fn config_url(profile: &Value) -> Result<String, String> {
    game_profiles::endpoint(profile, "gf2ConfigUrl").ok_or_else(|| "no gf2ConfigUrl for profile".to_string())
}

// Returns the client archive's file name, defaulting to the origin zip.
fn client_package(profile: &Value) -> &str {
    profile
        .get("gf2ClientPackage")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("GF2_Exilium_Origin.zip")
}

// Reads the nested nexon_plug settings out of the launcher config response.
fn plug_config(response: &Value) -> Result<Value, String> {
    let raw = response
        .pointer("/data/flexible_config/nexon_plug")
        .and_then(|v| v.as_str())
        .ok_or("GF2 launcher config has no nexon_plug section")?;
    serde_json::from_str(raw).map_err(|e| format!("Invalid GF2 nexon_plug payload: {e}"))
}

// Returns a non-empty setting from the plug config, or an error naming the key.
fn plug_string(plug: &Value, key: &str) -> Result<String, String> {
    plug.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("GF2 launcher config has no {key}"))
}

// Returns the CDN bucket of a resource version, its last dotted part.
fn ab_bucket(ab_version: &str) -> &str {
    ab_version.rsplit('.').next().unwrap_or(ab_version)
}

// Parses a Version.txt body into bundle entries, skipping lines that do not read.
pub fn parse_manifest(text: &str) -> Vec<Entry> {
    text.lines().filter_map(Entry::parse).collect()
}

type ConfigCache = Mutex<HashMap<String, (Value, Instant)>>;

// Returns the shared five-minute cache of the plug config, one copy per launcher config URL.
fn config_cache() -> &'static ConfigCache {
    static CACHE: OnceLock<ConfigCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

// Returns the plug config of the game's own server, reusing a cached copy under five minutes old unless asked fresh.
async fn fetch_plug(profile: &Value, fresh: bool) -> Result<Value, String> {
    let url = config_url(profile)?;
    if !fresh {
        if let Some((plug, at)) = config_cache().lock().get(&url) {
            if at.elapsed() < CONFIG_CACHE_TIMEOUT {
                return Ok(plug.clone());
            }
        }
    }
    let response = http::get_json(&url).await?;
    let plug = plug_config(&response)?;
    config_cache().lock().insert(url, (plug.clone(), Instant::now()));
    Ok(plug)
}

pub struct ClientInfo {
    pub version: String,
    pub url: String,
    pub file: String,
}

// Returns the current client version, its archive URL and file name.
pub async fn fetch_client_info(profile: &Value) -> Result<ClientInfo, String> {
    let plug = fetch_plug(profile, false).await?;
    let version = plug_string(&plug, "game_client_version")?;
    let base = plug_string(&plug, "game_download_addr")?;
    let file = client_package(profile).to_string();
    Ok(ClientInfo {
        url: combine_url(&base, &format!("{version}/{file}")),
        version,
        file,
    })
}

pub struct Versions {
    pub client_version: String,
    pub ab_version: String,
}

// Returns the client and resource versions, optionally skipping the cached config.
pub async fn fetch_versions_with(profile: &Value, fresh: bool) -> Result<Versions, String> {
    let plug = fetch_plug(profile, fresh).await?;
    Ok(Versions {
        client_version: plug_string(&plug, "game_client_version")?,
        ab_version: plug_string(&plug, "ab_resource_version")?,
    })
}

// Fetches the full config with the resource list, failing when the list names no files.
pub async fn fetch_config(profile: &Value) -> Result<Config, String> {
    let plug = fetch_plug(profile, false).await?;
    let client = fetch_client_info(profile).await?;
    let ab_version = plug_string(&plug, "ab_resource_version")?;
    let ab_base = plug_string(&plug, "ab_resource_addr")?;

    let manifest_url = combine_url(
        &ab_base,
        &format!(
            "{AB_REMOTE_DIR}/{}/{LOCAL_VERSION_FILE}",
            ab_bucket(&ab_version)
        ),
    );
    let entries = parse_manifest(&http::get_text(&manifest_url).await?);
    if entries.is_empty() {
        return Err(format!(
            "GF2 resource manifest at {manifest_url} listed no files."
        ));
    }

    Ok(Config {
        client_url: client.url,
        client_version: client.version,
        ab_version,
        ab_base,
        entries,
    })
}

impl Config {
    // Yields the resource bundles that are not voice packs.
    pub fn base_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.voice.is_none())
    }

    // Returns the non-voice bundles as manifest entries.
    pub fn entries(&self) -> Vec<manifest::Entry> {
        self.base_entries().map(|e| e.entry(&self.ab_base)).collect()
    }

    // Sums the download size of the non-voice bundles.
    pub fn download_bytes(&self) -> u64 {
        self.base_entries().map(|e| e.size).sum()
    }

    // Counts the non-voice bundles.
    pub fn file_count(&self) -> u64 {
        self.base_entries().count() as u64
    }
}

// Returns the install's asset bundle folder.
pub fn ab_dir(install_path: &Path) -> PathBuf {
    AB_DIR_PARTS
        .iter()
        .fold(install_path.to_path_buf(), |p, part| p.join(part))
}

// Tells whether a manifest path lies in the asset bundle folder.
pub fn is_bundle(path: &str) -> bool {
    path.starts_with(AB_DEST_PREFIX)
}

// Returns the client version folder from an archive URL, or None when the URL has none.
pub fn client_version_from_url(url: &str) -> Option<&str> {
    url.rsplit('/').nth(1).filter(|v| !v.is_empty())
}

// Returns the bundles Version.txt records at the same hash and size, which skip their checksum.
pub fn unchanged_bundles(install_path: &Path, files: &[manifest::Entry]) -> HashSet<String> {
    let dir = ab_dir(install_path);
    let recorded: HashMap<String, Entry> =
        recorded_entries(&dir).into_iter().map(|e| (e.name.clone(), e)).collect();
    files
        .iter()
        .filter(|f| is_bundle(&f.path))
        .filter_map(|f| {
            let name = f.path.rsplit('/').next()?;
            let entry = recorded.get(name)?;
            let matches = entry.size == f.size
                && entry.md5.eq_ignore_ascii_case(&f.hash.expected())
                && std::fs::metadata(dir.join(name)).is_ok_and(|m| m.len() == f.size);
            matches.then(|| manifest_key(&f.path))
        })
        .collect()
}

// Turns a bundle manifest entry back into a Version.txt line, or None for files outside the CDN buckets.
fn version_line(file: &manifest::Entry) -> Option<Entry> {
    let name = file.path.rsplit('/').next()?.to_string();
    let bucket = file
        .url()
        .rsplit('/')
        .nth(1)
        .filter(|b| !b.is_empty() && *b != AB_REMOTE_DIR)?;
    Some(Entry {
        voice: voice_language(&name),
        name,
        md5: file.hash.expected(),
        size: file.size,
        bucket: bucket.to_string(),
    })
}

// Rewrites Version.txt with the bundles plus game-added lines still on disk, returning how many were kept.
pub fn write_local_manifest(install_path: &Path, files: &[manifest::Entry]) -> Result<usize, String> {
    let dir = ab_dir(install_path);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let mut body = String::new();
    let mut written: HashSet<String> = HashSet::new();
    for entry in files.iter().filter_map(version_line) {
        body.push_str(&entry.manifest_line());
        body.push('\n');
        written.insert(entry.name);
    }
    let mut carried = 0usize;
    for entry in recorded_entries(&dir) {
        if !written.contains(&entry.name)
            && std::fs::metadata(dir.join(&entry.name)).is_ok_and(|m| m.len() == entry.size)
        {
            body.push_str(&entry.manifest_line());
            body.push('\n');
            written.insert(entry.name);
            carried += 1;
        }
    }

    let path = dir.join(LOCAL_VERSION_FILE);
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::finalize_replace(&tmp, &path)?;
    Ok(carried)
}

// Reads the bundles Version.txt records, or none when the file is missing.
fn recorded_entries(ab_dir: &Path) -> Vec<Entry> {
    std::fs::read_to_string(ab_dir.join(LOCAL_VERSION_FILE))
        .map(|text| parse_manifest(&text))
        .unwrap_or_default()
}

// Reads the client version Peebify recorded, or None when there is no marker.
pub fn installed_client_version(install_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(install_path.join(CLIENT_MARKER_FILE)).ok()?;
    let marker: Value = serde_json::from_str(&text).ok()?;
    marker
        .get("clientVersion")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// Writes the client version marker file.
pub fn record_client_version(_sealed: &peebify_transfer::Sealed, install_path: &Path, version: &str) -> Result<(), String> {
    let text = serde_json::to_string_pretty(&json!({ "clientVersion": version }))
        .map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&install_path.join(CLIENT_MARKER_FILE), text.as_bytes())
}

// Tells whether a recorded client version differs from the current one.
pub fn client_update_pending(install_path: &Path, client_version: &str) -> bool {
    installed_client_version(install_path).is_some_and(|v| v != client_version)
}

// Tells whether the game exe exists and the recorded client version matches the current one.
pub fn client_is_current(install_path: &Path, exe_name: &str, client_version: &str) -> bool {
    install_path.join(exe_name).is_file()
        && installed_client_version(install_path).as_deref() == Some(client_version)
}

// ------------ Install Preview ------------
// The client package and the resources to download.

// Returns the install preview with the client archive and the resource bundles as parts.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let config = fetch_config(profile).await?;
    let client_bytes = http::content_length(&config.client_url).await.unwrap_or(0);
    let resource_bytes = config.download_bytes();

    let entries = vec![
        (
            "client".to_string(),
            format!("game client {}", config.client_version),
            client_bytes,
            1,
        ),
        (
            "resources".to_string(),
            "game resources".to_string(),
            resource_bytes,
            config.file_count(),
        ),
    ];

    Ok(Preview {
        version: config.ab_version.clone(),
        download_bytes: client_bytes + resource_bytes,
        install_bytes: 0,
        file_count: config.file_count() + 1,
        approximate: true,
        parts: merge_parts(&entries),
    })
}

// ------------ Install ------------
// Bundles the game records in Version.txt skip their checksum, and its lines survive when Peebify rewrites the file.
// The client archive's index feeds the install record, so an update takes only changed members out of the archive.
pub(in crate::backend) struct Gf2;

impl Publisher for Gf2 {
    // Builds the bundle manifest, adding the client as a whole archive, its changed files or its record.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let config = fetch_config(cx.profile).await?;
            let mut manifest = Manifest { entries: config.entries(), mirrors: vec![config.ab_base], ..Default::default() };
            log::info!(
                "{} resources {} resolved with {} files.",
                game_profiles::display_name(cx.profile),
                config.ab_version,
                manifest.entries.len()
            );
            manifest.version = config.ab_version;
            let kept = recorded_client(cx.dir).await;
            match cx.purpose {
                JobKind::Install => match client_archive(cx, &kept).await? {
                    Some(Client::Whole(container, files)) => {
                        manifest.containers.push(container);
                        manifest.listed = if files.is_empty() { kept } else { files };
                    }
                    Some(Client::Members(files)) => manifest.entries.extend(files),
                    None => manifest.listed = kept,
                },
                _ => manifest.entries.extend(kept),
            }
            Ok(manifest)
        })
    }

    // Returns the latest resource and client versions.
    fn latest<'a>(&'a self, profile: &'a Value, fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let versions = fetch_versions_with(profile, fresh).await?;
            Ok(json!({ "version": versions.ab_version, "clientVersion": versions.client_version }))
        })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Tells whether the client needs an update even when the resources are current.
    fn update_pending(&self, latest: &Value, dir: &Path) -> bool {
        latest["clientVersion"].as_str().filter(|v| !v.is_empty()).is_some_and(|client| client_update_pending(dir, client))
    }

    // Checks checksums and keeps records only for an install with no version file yet, such as a Steam copy.
    fn policy(&self, dir: &Path) -> Policy {
        let unrecorded = crate::backend::library::launch::local_game_version_at(dir).is_none();
        Policy { checksums: unrecorded, records: unrecorded, ..Policy::default() }
    }

    // Trusts recorded files and the bundles Version.txt vouches for unchanged.
    fn triage(&self, dir: &Path, files: &[manifest::Entry]) -> Triage {
        let mut triage = Record::load(dir).triage(dir, files);
        triage.trusted.extend(unchanged_bundles(dir, files));
        triage
    }

    // Records the client version, rewrites Version.txt with the bundles and updates the game config.
    fn after_seal<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            if let Some(client) = manifest.containers.first().and_then(|c| c.parts.first()) {
                note_client(job.profile(), dir, client, sealed)?;
            } else if let Some(version) = member_client_version(&manifest.entries) {
                if installed_client_version(dir).as_deref() != Some(version) {
                    note_client_version(job.profile(), dir, version, sealed)?;
                }
            }
            let bundles = manifest.entries.clone();
            let recorded = bundles.len();
            let path = dir.to_path_buf();
            let carried = host::spawn_blocking(move || write_local_manifest(&path, &bundles))
                .await
                .map_err(|e| format!("GF2 bundle finish task panicked: {e}"))??;
            log::info!(
                "GF2: recorded {recorded} resources in the install's Version.txt for the game to read ({carried} line(s) the game added kept)."
            );
            crate::backend::downloads::validator::update_game_config_file(sealed, dir, &manifest.version)?;
            Ok(true)
        })
    }

    // Tells the engine to keep the local index of installed files for Arknights.
    fn keeps_local_index(&self) -> bool {
        true
    }
}

// Returns the recorded client files, those with a CRC32, as members of their archive.
async fn recorded_client(dir: &Path) -> Vec<manifest::Entry> {
    let record = recorded(dir).await;
    let packs: Arc<[Pack]> = record.packs.clone().into();
    let is_member = |file: &manifest::Entry| matches!(file.hash, Hash::Crc32(_));
    record.entries().into_iter().filter(is_member).map(|file| file.member_of(&packs)).collect()
}

enum Client {
    Whole(Container, Vec<manifest::Entry>),
    Members(Vec<manifest::Entry>),
}

#[derive(Debug, PartialEq)]
enum ClientPlan {
    Whole(Vec<manifest::Entry>),
    Members(Vec<manifest::Entry>),
}

// Picks member updates when the index reads and a client is recorded, else the whole archive.
fn client_plan(listing: Result<Vec<manifest::Entry>, String>, recorded: &[manifest::Entry]) -> ClientPlan {
    match listing {
        Ok(files) if !files.is_empty() && !recorded.is_empty() => ClientPlan::Members(files),
        Ok(files) => ClientPlan::Whole(files),
        Err(e) => {
            log::warn!("GF2: could not read the client archive's index, so a repair will not cover the client: {e}");
            ClientPlan::Whole(Vec::new())
        }
    }
}

// Returns the archive members whose CRC32 or size differs from the recorded client.
fn changed_members<'a>(listing: &'a [manifest::Entry], recorded: &[manifest::Entry]) -> Vec<&'a manifest::Entry> {
    let known: HashMap<String, (u64, Hash)> = recorded.iter().map(|file| (manifest_key(&file.path), (file.size, file.hash))).collect();
    listing
        .iter()
        .filter(|file| {
            let same = known.get(&manifest_key(&file.path)).is_some_and(|&(size, hash)| size == file.size && hash == file.hash);
            !same || !matches!(file.hash, Hash::Crc32(_))
        })
        .collect()
}

// Returns the client version from the first archive member's URL, or None without one.
fn member_client_version(entries: &[manifest::Entry]) -> Option<&str> {
    entries.iter().find_map(|file| match &file.source {
        manifest::Source::Member { packs, .. } => packs.first().and_then(|pack| client_version_from_url(&pack.url)),
        _ => None,
    })
}

// Decides how the client comes with an install, or None when it is already current.
async fn client_archive(cx: &Cx<'_>, recorded: &[manifest::Entry]) -> Result<Option<Client>, String> {
    let client = fetch_client_info(cx.profile).await?;

    if client_is_current(cx.dir, game_profiles::executable_name(cx.profile), &client.version) {
        log::info!(
            "GF2 client {} already installed — only resources need checking.",
            client.version
        );
        return Ok(None);
    }

    let size = http::content_length(&client.url)
        .await
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            log::warn!(
                "GF2 client {}: {} gave no size for the package.",
                client.version,
                url_host(&client.url)
            );
            "Could not read the size of the GF2 client package. Try again in a moment.".to_string()
        })?;
    let packs: Arc<[Pack]> = vec![Pack { url: client.url.as_str().into(), size }].into();
    match client_plan(members::listing(&packs, &cx.job).await, recorded) {
        ClientPlan::Members(files) => {
            let changed = changed_members(&files, recorded);
            log::info!(
                "GF2 client {}: {} of {} file(s) changed since the recorded client, {} bytes to fetch from the archive.",
                client.version,
                changed.len(),
                files.len(),
                changed.iter().map(|file| file.fetch_size()).sum::<u64>()
            );
            Ok(Some(Client::Members(files)))
        }
        ClientPlan::Whole(files) => {
            resolve_7z_binary().await?;
            log::info!("GF2 client {} queued with the resources ({size} bytes).", client.version);
            let archive = manifest::Entry::new(client.file, size, Hash::None, client.url);
            Ok(Some(Client::Whole(Container { parts: vec![archive], ..Default::default() }, files)))
        }
    }
}

// Checks the unpacked client has its exe and records its version, deleting the archive if not.
fn note_client(profile: &Value, install_path: &Path, client: &manifest::Entry, sealed: &Sealed) -> Result<(), String> {
    let url = client.url();
    let version = client_version_from_url(url)
        .ok_or_else(|| format!("Could not read the GF2 client version from {url}"))?;
    let exe = game_profiles::executable_name(profile);
    if !install_path.join(exe).is_file() {
        let archive = crate::backend::system::fs_util::safe_join(install_path, &client.path)?;
        let _ = std::fs::remove_file(&archive);
        discard_part(&archive);
        return Err(format!(
            "The GF2 client package unpacked without {exe}. The download may be incomplete. Try installing again."
        ));
    }
    log::info!("GF2 client {version} unpacked.");
    record_client_version(sealed, install_path, version)
}

// Checks a member-updated client still has its exe and records its version.
fn note_client_version(profile: &Value, install_path: &Path, version: &str, sealed: &Sealed) -> Result<(), String> {
    let exe = game_profiles::executable_name(profile);
    if !install_path.join(exe).is_file() {
        return Err(format!("The GF2 client {version} is missing {exe} after its update. Run a repair, or install again."));
    }
    log::info!("GF2 client {version} updated from its archive file by file.");
    record_client_version(sealed, install_path, version)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Girls' Frontline 2 Tests ------------

    fn bundle(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let folder = ab_dir(dir.path());
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    const MD5: &str = "0123456789abcdef0123456789abcdef";

    fn res(name: &str, size: u64) -> manifest::Entry {
        let url = format!("https://cdn.example/prod/{AB_REMOTE_DIR}/27767/{name}");
        manifest::Entry::new(format!("{AB_DEST_PREFIX}{name}"), size, Hash::parse(MD5), url).live()
    }

    #[test]
    fn the_china_feed_names_its_own_cdn_folder_without_a_prod_segment() {
        let plug = json!({
            "ab_resource_addr": "https://gf2-cn.cdn.sunborngame.com/game_resources/",
            "ab_resource_version": "4.0.5136.15428.29758"
        });
        let response = json!({ "code": 0, "data": { "flexible_config": { "nexon_plug": plug.to_string() } } });
        let plug = plug_config(&response).unwrap();
        let base = plug_string(&plug, "ab_resource_addr").unwrap();
        let version = plug_string(&plug, "ab_resource_version").unwrap();
        let line = format!("{{0}}/a.bundle#{MD5}#5#{}", ab_bucket(&version));
        let bundle = Entry::parse(&line).unwrap().entry(&base);
        let wanted = "https://gf2-cn.cdn.sunborngame.com/game_resources/AssetBundles_Windows/29758/a.bundle";
        assert_eq!(bundle.url(), wanted);
    }

    #[test]
    fn a_voice_pack_name_is_recognised_and_a_non_ascii_name_does_not_panic() {
        assert_eq!(
            voice_language("JA0123456789abcdef0123456789abcdef.bundle").as_deref(),
            Some("JA")
        );
        assert_eq!(voice_language("0123456789abcdef0123456789abcdef.bundle"), None);
        let name = format!("\u{4e2d}{}.bundle", "a".repeat(31));
        assert_eq!(voice_language(&name), None);
    }

    #[test]
    fn a_client_update_is_pending_only_when_the_recorded_version_differs() {
        let dir = TempDir::new("client-pending");
        assert!(!client_update_pending(dir.path(), "1.2.0"));

        record_client_version(&peebify_transfer::Sealed::nothing_written(), dir.path(), "1.1.0").unwrap();
        assert!(client_update_pending(dir.path(), "1.2.0"));
        assert!(!client_update_pending(dir.path(), "1.1.0"));
    }

    #[test]
    fn an_install_with_no_version_file_is_checked_by_checksum_and_recorded() {
        let dir = TempDir::new("gf2-policy");
        let policy = Gf2.policy(dir.path());
        assert!(policy.checksums && policy.records, "a Steam copy learns its version from its first repair");
        let config = dir.path().join(crate::backend::downloads::validator::GAME_CONFIG_FILE);
        std::fs::write(config, r#"{"version":"1.0.0"}"#).unwrap();
        let policy = Gf2.policy(dir.path());
        assert!(!policy.checksums && !policy.records);
    }

    #[test]
    fn the_games_own_version_file_vouches_only_for_bundles_it_records_unchanged() {
        let dir = TempDir::new("game-vouches");
        bundle(&dir, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", b"data");
        bundle(&dir, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle", b"data");
        bundle(&dir, "cccccccccccccccccccccccccccccccc.bundle", b"data");
        std::fs::write(
            ab_dir(dir.path()).join(LOCAL_VERSION_FILE),
            "{0}/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle#0123456789ABCDEF0123456789ABCDEF#4#27767\n\
             {0}/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle#FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF#4#27767\n",
        )
        .unwrap();
        let files = [
            res("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", 4),
            res("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle", 4),
            res("cccccccccccccccccccccccccccccccc.bundle", 4),
        ];
        let trusted = unchanged_bundles(dir.path(), &files);
        assert_eq!(trusted, HashSet::from([manifest_key(&files[0].path)]));
        assert!(files.iter().all(|f| f.live), "a bundle replaces one the game reads");
    }

    #[tokio::test]
    async fn the_clients_files_are_the_recorded_ones_with_a_crc32() {
        let dir = TempDir::new("client-files");
        dir.write("GF2.exe", b"exe");
        dir.write("GF2_Exilium_Data/data.bin", b"data");
        bundle(&dir, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", b"data");
        let packs: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/1.2.0/GF2_Exilium_Origin.zip".into(), size: 7 }].into();
        let client = |path: &str, data: &[u8]| {
            manifest::Entry::new(path, data.len() as u64, Hash::Crc32(crc32fast::hash(data)), "").member_of(&packs)
        };
        let files = [client("GF2.exe", b"exe"), client("GF2_Exilium_Data/data.bin", b"data"), res("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", 4)];
        Record::of(dir.path(), "27767", &files).save(dir.path()).unwrap();

        let kept = recorded_client(dir.path()).await;

        let paths: Vec<&str> = kept.iter().map(|f| &*f.path).collect();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&"GF2.exe") && paths.contains(&"GF2_Exilium_Data/data.bin"), "{paths:?}");
        assert!(kept.iter().all(|f| matches!(&f.source, manifest::Source::Member { packs: p, at: None } if p[0].size == 7)));
    }

    fn zip_member(path: &str, data: &[u8], packs: &Arc<[Pack]>) -> manifest::Entry {
        manifest::Entry::new(path, data.len() as u64, Hash::Crc32(crc32fast::hash(data)), "").member_of(packs)
    }

    #[test]
    fn only_client_files_whose_crc32_or_size_changed_are_fetched() {
        let old: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/PCClient/3.0.5300/GF2_Exilium_Origin.zip".into(), size: 9 }].into();
        let new: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/PCClient/3.0.5400/GF2_Exilium_Origin.zip".into(), size: 9 }].into();
        let recorded = [
            zip_member("zf_cef.dll", b"stable", &old),
            zip_member("GameAssembly.dll", b"old code", &old),
            zip_member("GF2_Exilium_Data/resources.assets", b"same size", &old),
            zip_member("GF2_Exilium_Data/dropped.bin", b"gone", &old),
        ];
        let listing = [
            zip_member("ZF_CEF.DLL", b"stable", &new),
            zip_member("GameAssembly.dll", b"new code!", &new),
            zip_member("GF2_Exilium_Data/resources.assets", b"SAME SIZE", &new),
            zip_member("GF2_Exilium_Data/added.bin", b"new", &new),
            manifest::Entry::new("unhashed.bin", 6, Hash::None, "").member_of(&new),
        ];
        let changed: Vec<&str> = changed_members(&listing, &recorded).iter().map(|f| &*f.path).collect();
        assert_eq!(changed, ["GameAssembly.dll", "GF2_Exilium_Data/resources.assets", "GF2_Exilium_Data/added.bin", "unhashed.bin"]);
        assert_eq!(member_client_version(&listing), Some("3.0.5400"));
        assert_eq!(member_client_version(&recorded), Some("3.0.5300"));
        assert_eq!(member_client_version(&[res("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", 4)]), None);
    }

    #[test]
    fn the_whole_client_archive_is_fetched_without_an_index_or_a_record() {
        let packs: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/PCClient/3.0.5400/GF2_Exilium_Origin.zip".into(), size: 9 }].into();
        let listing = vec![zip_member("GF2.exe", b"exe", &packs)];
        let recorded = vec![zip_member("GF2.exe", b"old", &packs)];
        assert_eq!(client_plan(Ok(listing.clone()), &recorded), ClientPlan::Members(listing.clone()));
        assert_eq!(client_plan(Ok(listing.clone()), &[]), ClientPlan::Whole(listing), "nothing records the client's files");
        assert_eq!(client_plan(Ok(Vec::new()), &recorded), ClientPlan::Whole(Vec::new()), "an empty index lists nothing");
        assert_eq!(client_plan(Err("central directory parse failed".into()), &recorded), ClientPlan::Whole(Vec::new()));
    }

    #[test]
    fn client_files_fetched_from_the_archive_stay_out_of_version_txt() {
        let dir = TempDir::new("gf2-members-version");
        let packs: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/PCClient/3.0.5400/GF2_Exilium_Origin.zip".into(), size: 9 }].into();
        let files = [res("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", 4), zip_member("GameAssembly.dll", b"code", &packs)];
        write_local_manifest(dir.path(), &files).unwrap();
        let text = std::fs::read_to_string(ab_dir(dir.path()).join(LOCAL_VERSION_FILE)).unwrap();
        let names: Vec<String> = parse_manifest(&text).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle"]);
    }

    #[test]
    fn the_rewritten_manifest_keeps_lines_the_game_added() {
        let dir = TempDir::new("carry-over");
        bundle(&dir, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", b"data");
        bundle(&dir, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle", b"data");
        bundle(&dir, "CN000000000000000000000000000000ff.gf", b"data");
        bundle(&dir, "dddddddddddddddddddddddddddddddd.bundle", b"data");
        std::fs::write(
            ab_dir(dir.path()).join(LOCAL_VERSION_FILE),
            "{0}/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle#0123456789ABCDEF0123456789ABCDEF#4#27767\n\
             {0}/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle#0123456789ABCDEF0123456789ABCDEF#4#27767\n\
             {0}/CN000000000000000000000000000000ff.gf#0123456789ABCDEF0123456789ABCDEF#4#27767\n\
             {0}/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.bundle#0123456789ABCDEF0123456789ABCDEF#4#27767\n",
        )
        .unwrap();

        let carried = write_local_manifest(
            dir.path(),
            &[res("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle", 4)],
        )
        .unwrap();

        let text = std::fs::read_to_string(ab_dir(dir.path()).join(LOCAL_VERSION_FILE)).unwrap();
        let recorded: Vec<String> = parse_manifest(&text).into_iter().map(|e| e.name).collect();

        assert_eq!(carried, 2);
        assert_eq!(recorded.len(), 3);
        assert!(recorded.contains(&"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bundle".to_string()));
        assert!(
            recorded.contains(&"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.bundle".to_string()),
            "a bundle the game fetched was dropped from Version.txt"
        );
        assert!(recorded.contains(&"CN000000000000000000000000000000ff.gf".to_string()));
        assert!(
            !recorded.contains(&"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.bundle".to_string()),
            "a line whose file is gone was carried over"
        );
        assert!(
            !recorded.contains(&"dddddddddddddddddddddddddddddddd.bundle".to_string()),
            "a file nobody recorded was invented into the manifest"
        );
    }
}
