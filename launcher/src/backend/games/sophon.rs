// ------------ HoYoverse (Sophon) ------------
// HoYoverse's Sophon downloads for Genshin, Star Rail, Zenless and Honkai 3rd: builds of zstd chunk categories.
// Reads each build and its protobuf file lists into the manifest, and sizes the install preview.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{merge_parts, JobKind, Preview};
use crate::backend::downloads::manifest::{
    Before, Chunk, Cx, Entry, Hash, Manifest, Policy, Publisher, Source, Store, MAX_CHUNK_BYTES,
};
use crate::backend::downloads::validator::{self, Record, Triage};
use crate::backend::library::game_manager::local_game_version_at;
use crate::backend::system::fs_util::safe_join;
use crate::backend::system::host::{self, App};
use crate::backend::{downloads::engine, library::game_profiles, system::http};
use branches::{
    build_query, category_label, fetch_branch_auth_for_profile, fetch_build_at, install_categories, is_language_field,
    join_url, num, selected_categories, BranchAuth, Category, MAX_MANIFEST_BYTES,
};

mod branches;
mod patch;
pub use branches::{cached_branch_auth_for_profile, fetch_build, Build};
pub(in crate::backend) use branches::build_url;
#[cfg(test)]
mod tests;

const BUILD_URL: &str = "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild";
const HYP_API_URL: &str = "https://sg-hyp-api.hoyoverse.com/hyp/hyp-connect/api";
const HYP_LAUNCHER_ID: &str = "VYTpXlbWo8";
const HYP_LANG: &str = "en-us";

pub const CATEGORY_GAME: &str = "game";
pub const HOYO_AUDIO_LANGUAGE: &str = "en-us";

const CONTROL_MAX_RETRIES: u32 = 3;
const CONTROL_RETRY_BASE_MS: u64 = 1000;

const BRANCHES_CACHE_KEY: &str = "branches";
static BRANCHES_CACHE: http::TtlCache<Value> =
    http::TtlCache::new(std::time::Duration::from_secs(120), 1);

// ------------ Manifest Parsing ------------
// Sophon manifests are protobuf. This is a tiny hand-written reader for them, so we do
// not need a protobuf dependency, plus the file and chunk types it produces.
struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    // Starts a protobuf reader at the beginning of the buffer.
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    // Tells whether the reader has used up its buffer.
    fn eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    // Reads a protobuf varint, failing when it is truncated or longer than 64 bits.
    fn varint(&mut self) -> Result<u64, String> {
        let mut out: u64 = 0;
        let mut shift = 0u32;
        loop {
            let b = *self.buf.get(self.pos).ok_or("protobuf: truncated varint")?;
            self.pos += 1;
            out |= u64::from(b & 0x7f)
                .checked_shl(shift)
                .ok_or("protobuf: varint too long")?;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift > 63 {
                return Err("protobuf: varint overflow".into());
            }
        }
    }

    // Reads a length-delimited field, failing when it runs past the buffer.
    fn slice(&mut self) -> Result<&'a [u8], String> {
        let len = self.varint()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .filter(|e| *e <= self.buf.len())
            .ok_or("protobuf: length-delimited field overruns buffer")?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    // Reads a length-delimited field as text, replacing invalid UTF-8.
    fn string(&mut self) -> Result<String, String> {
        Ok(String::from_utf8_lossy(self.slice()?).into_owned())
    }

    // Skips a field of the given wire type, failing on a type it does not know.
    fn skip(&mut self, wire: u64) -> Result<(), String> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => self.pos = self.pos.saturating_add(8),
            2 => {
                self.slice()?;
            }
            5 => self.pos = self.pos.saturating_add(4),
            other => return Err(format!("protobuf: unsupported wire type {other}")),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Asset {
    pub name: String,
    pub chunks: Vec<Chunk>,
    pub asset_type: i32,
    pub size: u64,
    pub md5: String,
}

impl Asset {
    // Tells whether the asset is a folder rather than a file.
    pub fn is_dir(&self) -> bool {
        self.chunks.is_empty() && self.size == 0 && (self.asset_type != 0 || self.md5.is_empty())
    }
}

// Reads one chunk's name, md5, offset and sizes from its protobuf message.
fn parse_chunk(buf: &[u8]) -> Result<Chunk, String> {
    let mut r = Reader::new(buf);
    let mut c = Chunk::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => c.name = r.string()?.into(),
            (2, 2) => {
                let _ = hex::decode_to_slice(r.string()?.trim(), &mut c.md5);
            }
            (3, 0) => c.offset = r.varint()?,
            (4, 0) => c.compressed_size = r.varint()?,
            (5, 0) => c.size = r.varint()?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(c)
}

// Reads one asset's name, chunks, type, size and md5 from its protobuf message.
fn parse_asset(buf: &[u8]) -> Result<Asset, String> {
    let mut r = Reader::new(buf);
    let mut a = Asset::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => a.name = r.string()?,
            (2, 2) => a.chunks.push(parse_chunk(r.slice()?)?),
            (3, 0) => a.asset_type = r.varint()? as i32,
            (4, 0) => a.size = r.varint()?,
            (5, 2) => a.md5 = r.string()?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(a)
}

// Reads every asset out of a Sophon manifest.
pub fn parse_manifest(buf: &[u8]) -> Result<Vec<Asset>, String> {
    let mut r = Reader::new(buf);
    let mut assets = Vec::new();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => assets.push(parse_asset(r.slice()?)?),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(assets)
}

// Checks an asset's chunks are within the size limit and cover the file end to end.
pub fn validate_asset(asset: &Asset) -> Result<(), String> {
    let mut expected = 0u64;
    for c in &asset.chunks {
        if c.size > MAX_CHUNK_BYTES {
            return Err(format!(
                "{}: chunk {} claims {} bytes, more than the {MAX_CHUNK_BYTES} byte limit",
                asset.name, c.name, c.size
            ));
        }
        if c.offset != expected {
            return Err(format!(
                "{}: chunk {} starts at {} but {} was expected",
                asset.name, c.name, c.offset, expected
            ));
        }
        expected += c.size;
    }
    if expected != asset.size {
        return Err(format!(
            "{}: chunks cover {expected} bytes but the file is {}",
            asset.name, asset.size
        ));
    }
    Ok(())
}

// ------------ Manifest Download ------------
// Downloads and decompresses each category's manifest, with a size cap so a bad
// response cannot eat all the memory.

// Decompresses zstd data, failing when it would unpack past the limit.
fn decode_capped(bytes: &[u8], limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    zstd::stream::read::Decoder::new(bytes)?
        .take(limit + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > limit {
        return Err(std::io::Error::other(format!(
            "it unpacks to more than {limit} bytes"
        )));
    }
    Ok(out)
}

// Decodes and checks a category's manifest, failing when it lists no files.
fn decode_manifest(category: &Category, bytes: &[u8]) -> Result<Vec<Asset>, String> {
    let decoded;
    let raw = if category.manifest_compressed {
        decoded = decode_capped(bytes, MAX_MANIFEST_BYTES).map_err(|e| {
            format!(
                "sophon: manifest {} is not valid zstd: {e}",
                category.manifest_id
            )
        })?;
        &decoded[..]
    } else {
        bytes
    };
    let assets = parse_manifest(raw)?;
    for asset in &assets {
        validate_asset(asset).map_err(|e| {
            format!(
                "sophon: manifest {} is malformed: {e}",
                category.manifest_id
            )
        })?;
    }
    if assets.iter().all(Asset::is_dir) {
        return Err(format!("sophon: manifest {} lists no files", category.manifest_id));
    }
    log_empty_assets(&category.manifest_id, &assets);
    Ok(assets)
}

// Logs how many empty assets the manifest has of each kind.
fn log_empty_assets(manifest_id: &str, assets: &[Asset]) {
    let mut histogram: std::collections::BTreeMap<(i32, bool), usize> =
        std::collections::BTreeMap::new();
    for asset in assets.iter().filter(|a| a.chunks.is_empty() && a.size == 0) {
        *histogram
            .entry((asset.asset_type, asset.md5.is_empty()))
            .or_default() += 1;
    }
    if histogram.is_empty() {
        return;
    }
    let summary: Vec<String> = histogram
        .iter()
        .map(|((kind, no_md5), count)| {
            let md5 = if *no_md5 { "empty" } else { "set" };
            format!("type {kind} md5 {md5}: {count}")
        })
        .collect();
    log::info!(
        "sophon: manifest {manifest_id} zero size assets by kind ({})",
        summary.join(", ")
    );
}

// Decodes a manifest from the disk cache, else downloads, decodes and caches it.
async fn fetch_cached<T, D>(manifest_id: &str, url: &str, decode: D) -> Result<T, String>
where
    T: Send + 'static,
    D: Fn(&[u8]) -> Result<T, String> + Clone + Send + 'static,
{
    let cache_path = manifest_cache_path(manifest_id);

    if let Some(path) = &cache_path {
        if let Ok(bytes) = tokio::fs::read(path).await {
            let decoder = decode.clone();
            let decoded = host::spawn_blocking(move || decoder(&bytes[..]))
                .await
                .map_err(|e| format!("sophon: manifest decode task failed: {e}"))?;
            match decoded {
                Ok(value) => return Ok(value),
                Err(e) => {
                    log::warn!("sophon: cached manifest {manifest_id} is unreadable ({e}) — refetching");
                    let _ = tokio::fs::remove_file(path).await;
                }
            }
        }
    }

    let bytes = http::with_retry(
        || http::get_bytes(url),
        CONTROL_MAX_RETRIES,
        CONTROL_RETRY_BASE_MS,
        &format!("sophon manifest {manifest_id}"),
    )
    .await?;
    let raw = bytes.clone();
    let value = host::spawn_blocking(move || decode(&raw[..]))
        .await
        .map_err(|e| format!("sophon: manifest decode task failed: {e}"))??;

    if let Some(path) = cache_path {
        let saved = host::spawn_blocking(move || crate::backend::system::fs_util::write_atomic(&path, &bytes)).await;
        if let Ok(Err(e)) = saved {
            log::warn!("sophon: could not cache manifest {manifest_id}: {e}");
        }
    }
    Ok(value)
}

// Returns a category's file list, using the disk cache when it reads.
pub async fn fetch_manifest(category: &Category) -> Result<Vec<Asset>, String> {
    let cat = category.clone();
    fetch_cached(&category.manifest_id, &category.manifest_url, move |bytes| decode_manifest(&cat, bytes)).await
}

// Fetches several categories' file lists at once, eight at a time, in order.
pub async fn fetch_manifests(categories: &[&Category]) -> Result<Vec<Vec<Asset>>, String> {
    use futures::stream::{self, StreamExt, TryStreamExt};
    let owned: Vec<Category> = categories.iter().map(|c| (*c).clone()).collect();
    stream::iter(owned)
        .map(|c| async move { fetch_manifest(&c).await })
        .buffered(8)
        .try_collect()
        .await
}

// ------------ Installed State ------------
// The installed build and voice pack: from Peebify's install record, or from what HoYoPlay left and the files on disk.

// Returns the version from the install record, else from HoYoPlay's config.ini.
fn installed_version(install_dir: &Path) -> Option<String> {
    Record::version_at(install_dir).or_else(|| {
        std::fs::read_to_string(install_dir.join("config.ini"))
            .ok()
            .and_then(|text| hoyoplay_game_version(&text))
    })
}

// Reads game_version from HoYoPlay's config.ini, or None when it is missing.
fn hoyoplay_game_version(ini: &str) -> Option<String> {
    crate::backend::system::fs_util::ini_entries(ini.trim_start_matches('﻿'))
        .filter(|(section, _, _)| section.is_empty() || section.eq_ignore_ascii_case("general"))
        .find(|(_, key, value)| key.eq_ignore_ascii_case("game_version") && !value.is_empty())
        .map(|(_, _, value)| value.to_string())
}

// Returns the latest build tag from the branch, fetching the build when the branch has none.
pub(super) async fn latest_tag(profile: &Value) -> Result<String, String> {
    let auth = cached_branch_auth_for_profile(profile).await?;
    if !auth.tag.is_empty() {
        return Ok(auth.tag);
    }
    Ok(fetch_build(&auth).await?.tag)
}

// Counts the files present on disk at their listed size.
pub fn count_present_assets(install_dir: &Path, assets: &[Asset]) -> usize {
    assets
        .iter()
        .filter(|a| !a.is_dir())
        .filter(|a| {
            safe_join(install_dir, &a.name)
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .is_some_and(|m| m.is_file() && m.len() == a.size)
        })
        .count()
}

// Returns the language with the most files on disk, or None when none has any.
pub fn pick_voice_language(counts: &[(String, usize, usize)]) -> Option<String> {
    let mut best: Option<&(String, usize, usize)> = None;
    for entry in counts {
        if entry.1 > 0 && best.is_none_or(|b| entry.1 > b.1) {
            best = Some(entry);
        }
    }
    best.map(|(lang, _, _)| lang.clone())
}

// Detects the voice pack on disk by counting each language's files, or None without candidates.
pub async fn detect_voice_language(
    install_dir: &Path,
    build: &Build,
    languages: &[&str],
) -> Result<Option<String>, String> {
    let categories: Vec<&Category> = languages
        .iter()
        .filter_map(|lang| build.category(lang))
        .collect();
    if categories.is_empty() {
        return Ok(None);
    }
    let manifests = fetch_manifests(&categories).await?;
    let fields: Vec<String> = categories.iter().map(|c| c.matching_field.clone()).collect();
    let dir = install_dir.to_path_buf();
    let counts = host::spawn_blocking(move || {
        fields
            .into_iter()
            .zip(&manifests)
            .map(|(field, assets)| {
                let total = assets.iter().filter(|a| !a.is_dir()).count();
                (field, count_present_assets(&dir, assets), total)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|e| format!("voice pack detection panicked: {e}"))?;

    let significant: Vec<String> = counts
        .iter()
        .filter(|(_, present, total)| *present > 0 && *present * 10 >= *total)
        .map(|(lang, present, total)| format!("{lang} {present}/{total}"))
        .collect();
    if significant.len() > 1 {
        log::info!(
            "sophon: more than one voice pack is on disk in {} ({}); the one with the most files wins.",
            install_dir.display(),
            significant.join(", ")
        );
    }
    Ok(pick_voice_language(&counts))
}

static MANIFEST_CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

// Sets the folder manifests are cached in.
pub fn set_manifest_cache_dir(dir: PathBuf) {
    *MANIFEST_CACHE_DIR.lock() = Some(dir);
}

// Returns the cache path for a manifest id, or None for an unsafe id or no cache folder.
fn manifest_cache_path(manifest_id: &str) -> Option<PathBuf> {
    if manifest_id.is_empty()
        || !manifest_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    MANIFEST_CACHE_DIR
        .lock()
        .as_ref()
        .map(|d| d.join(manifest_id))
}

// Deletes cached manifests older than the given age.
pub fn sweep_manifest_cache(max_age: std::time::Duration) {
    let Some(dir) = MANIFEST_CACHE_DIR.lock().clone() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .map(|age| age > max_age)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ------------ Applied Voice Packs ------------
// The get-applied-voice-packs command: which voice languages an installed Hoyoverse game has.

// Returns the voice languages the install record holds, or null when unknown.
pub(in crate::backend) async fn get_applied_voice_packs(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let profile = match crate::backend::known_profile_or_error(app, crate::backend::arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if crate::backend::library::game_profiles::install_mode(profile) != Some("sophon") {
        return Ok(crate::backend::ok_with(json!({ "languages": Value::Null })));
    }
    let key = format!("games.{}.gamePath", crate::backend::library::game_profiles::profile_id(profile));
    let game_path = crate::backend::backend(app).config.get(key.as_str());
    let game_path = game_path.as_str().unwrap_or("").to_string();
    if game_path.is_empty() {
        return Ok(crate::backend::ok_with(json!({ "languages": Value::Null })));
    }
    let languages = host::spawn_blocking(move || {
        let record = Record::load(Path::new(&game_path));
        (!record.version.is_empty()).then(|| voice_languages(&record.groups))
    })
    .await
    .unwrap_or(None);
    Ok(crate::backend::ok_with(json!({ "languages": languages })))
}

// ------------ Install Preview ------------
// What an install of the current build downloads and installs, per category.
static BUILD_CACHE: http::TtlCache<Build> = http::TtlCache::new(std::time::Duration::from_secs(120), 4);

// Returns the build from a two-minute cache, else fetches it.
async fn cached_build(auth: &BranchAuth) -> Result<Build, String> {
    let key = format!("{}:{}:{}", auth.branch, auth.package_id, auth.tag);
    if let Some(build) = BUILD_CACHE.get(&key) {
        return Ok(build);
    }
    let build = fetch_build(auth).await?;
    BUILD_CACHE.set(&key, build.clone());
    Ok(build)
}

// Returns the download and install size per category of the current build.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let auth = cached_branch_auth_for_profile(profile).await?;
    let build = cached_build(&auth).await?;
    let audio_language = game_profiles::audio_language(game_profiles::profile_id(profile));
    let categories = install_categories(&build, &audio_language);

    let entries: Vec<(String, String, u64, u64)> = categories
        .iter()
        .map(|c| {
            (
                c.matching_field.clone(),
                category_label(&c.matching_field),
                c.total_bytes,
                c.file_count,
            )
        })
        .collect();

    Ok(Preview {
        version: build.tag.clone(),
        download_bytes: categories.iter().map(|c| c.compressed_bytes).sum(),
        install_bytes: categories.iter().map(|c| c.total_bytes).sum(),
        file_count: categories.iter().map(|c| c.file_count).sum(),
        approximate: false,
        parts: merge_parts(&entries),
    })
}

// ------------ Publisher ------------
// A build's manifest: each category is a chunk store, its files are chunked entries and its folders the manifest's.
// An install trusts the files the record has at the same checksum, and repair and clean-up follow the latest build.
pub(in crate::backend) struct Sophon;

impl Publisher for Sophon {
    // Builds the manifest for the chosen or installed voice pack, with patches for an update.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let auth = fetch_branch_auth_for_profile(cx.profile).await?;
            let build = fetch_build(&auth).await?;
            let audio_language = match cx.purpose {
                JobKind::Install => game_profiles::resolve_audio_language(cx.app, cx.profile, cx.dir, Some(&build)).await,
                JobKind::Repair | JobKind::Cleanup => installed_audio_language(cx.app, cx.profile, cx.dir, &build).await,
            };
            let categories = selected_categories(&build, &audio_language)?;
            if categories.is_empty() {
                return Err(format!("{}: sophon build has no usable categories.", game_profiles::display_name(cx.profile)));
            }
            let assets = fetch_manifests(&categories).await?;
            let deltas = match cx.purpose {
                JobKind::Install => {
                    let installed = Publisher::installed_version(self, cx.dir);
                    let recorded = validator::recorded(cx.dir).await.groups;
                    patch::update_deltas(&auth, &build.tag, installed.as_deref(), &recorded, &categories, &assets).await
                }
                JobKind::Repair | JobKind::Cleanup => Vec::new(),
            };
            Ok(Manifest { deltas, ..manifest_of(build.tag.clone(), &categories, assets) })
        })
    }

    // Returns the files of the installed build, failing when the build cannot be fetched by its tag.
    fn previous_files<'a>(&'a self, cx: &'a Cx<'a>, before: &'a Before) -> BoxFuture<'a, Result<Vec<Entry>, String>> {
        Box::pin(async move {
            let tag = before.version.as_deref().filter(|v| !v.is_empty()).ok_or("sophon: the installed version is unknown")?;
            let auth = cached_branch_auth_for_profile(cx.profile).await?;
            let build = fetch_build_at(&auth, Some(tag)).await?;
            if build.tag != tag {
                return Err(format!("sophon: asked for build {tag} and got {}", build.tag));
            }
            let audio_language = game_profiles::resolve_audio_language(cx.app, cx.profile, cx.dir, Some(&build)).await;
            let categories = selected_categories(&build, &audio_language)?;
            let assets = fetch_manifests(&categories).await?;
            Ok(manifest_of(build.tag.clone(), &categories, assets).entries)
        })
    }

    // Trusts the files the install record vouches for.
    fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        Triage { trusted: Record::load(dir).vouches(dir, files), ..Triage::default() }
    }

    // Returns the latest build tag.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": latest_tag(profile).await? })) })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Returns the installed version from the game config, else the record or config.ini.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        local_game_version_at(dir).or_else(|| installed_version(dir))
    }

    // Wants the latest build, checks checksums, and keeps records and nested files.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { latest: true, checksums: true, records: true, nested: true, ..Policy::default() }
    }
}

// Turns categories and their files into chunked entries, folders, groups and mirrors.
fn manifest_of(version: String, categories: &[&Category], assets: Vec<Vec<Asset>>) -> Manifest {
    let mut manifest = Manifest { version, ..Manifest::default() };
    for (category, assets) in categories.iter().zip(assets) {
        let store = Arc::new(Store { prefix: category.chunk_prefix.as_str().into(), compressed: category.chunk_compressed });
        if let Some(origin) = engine::url_origin(&category.chunk_prefix).filter(|o| !manifest.mirrors.contains(o)) {
            manifest.mirrors.push(origin);
        }
        manifest.groups.push(category.matching_field.clone());
        for asset in assets {
            if asset.is_dir() {
                manifest.dirs.push(asset.name.into());
                continue;
            }
            manifest.entries.push(Entry {
                path: asset.name.into(),
                size: asset.size,
                hash: Hash::parse(&asset.md5),
                source: Source::Chunks { store: Arc::clone(&store), chunks: asset.chunks.into() },
                live: false,
            });
        }
    }
    manifest
}

// ------------ Voice Packs ------------
// The voice pack an install holds, which repair and clean-up check even when another one is picked for the next Apply.

// Returns the full voice languages among the recorded groups.
pub(super) fn voice_languages(groups: &[String]) -> Vec<String> {
    groups.iter().filter(|g| !g.starts_with("mini-") && is_language_field(g)).cloned().collect()
}

// Returns the selected language when installed or nothing is recorded, else the recorded one.
fn installed_language(selected: String, groups: &[String]) -> String {
    let recorded = voice_languages(groups);
    if recorded.is_empty() || recorded.contains(&selected) {
        return selected;
    }
    recorded
        .into_iter()
        .find(|lang| game_profiles::VOICE_LANGUAGES.contains(&lang.as_str()))
        .unwrap_or(selected)
}

// Returns the voice language the install holds, which repair and clean-up check.
async fn installed_audio_language(app: &App, profile: &Value, game_path: &Path, build: &Build) -> String {
    let dir = game_path.to_path_buf();
    let groups = host::spawn_blocking(move || Record::load(&dir).groups).await.unwrap_or_default();
    let selected = game_profiles::resolve_audio_language(app, profile, game_path, Some(build)).await;
    let installed = installed_language(selected.clone(), &groups);
    if installed != selected {
        log::info!(
            "[voice] {}: checking the installed {installed} voice pack; {selected} is only downloaded on Apply.",
            game_profiles::profile_id(profile)
        );
    }
    installed
}
