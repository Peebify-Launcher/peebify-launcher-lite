// ------------ HoYoverse (Sophon) ------------
// HoYoverse's Sophon downloads for Genshin, Star Rail, Zenless and Honkai 3rd in every region: builds of zstd chunk
// categories. Reads each build and its protobuf file lists into the manifest, and sizes the install preview.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY};
use winreg::{RegKey, RegValue};

use crate::backend::downloads::engine::JobKind;
use crate::backend::downloads::install::{merge_parts, Preview};
use crate::backend::downloads::manifest::{
    Base, Before, Chunk, Cx, Delta, Entry, Hash, Leftovers, Manifest, OfficialLauncher, Patch, Policy, Publisher,
    Source, Store, MAX_CHUNK_BYTES,
};
use crate::backend::downloads::validator::{self, Record, Triage};
use crate::backend::downloads::{engine, extract};
use crate::backend::library::game_profiles;
use crate::backend::library::launch::local_game_version_at;
use crate::backend::system::fs_util::safe_join;
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

const BUILD_URL: &str = "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild";
const HYP_API_URL: &str = "https://sg-hyp-api.hoyoverse.com/hyp/hyp-connect/api";
const HYP_LAUNCHER_ID: &str = "VYTpXlbWo8";
const HYP_LANG: &str = "en-us";

pub const CATEGORY_GAME: &str = "game";
pub const HOYO_AUDIO_LANGUAGE: &str = "en-us";
const DX_SETUP: &str = "DXSETUP";

const CONTROL_MAX_RETRIES: u32 = 3;
const CONTROL_RETRY_BASE_MS: u64 = 1000;

static BRANCHES_CACHE: http::TtlCache<Value> =
    http::TtlCache::new(std::time::Duration::from_secs(120), 3);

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
            let (deltas, unpatched) = match cx.purpose {
                JobKind::Install => {
                    let installed = Publisher::installed_version(self, cx.dir);
                    let recorded = validator::recorded(cx.dir).await.groups;
                    let older = installed.as_deref().is_some_and(|tag| !tag.is_empty() && tag != build.tag);
                    let unpatched = older && patch_source(&auth, installed.as_deref(), &build.tag).is_none();
                    let deltas =
                        update_deltas(&auth, &build.tag, installed.as_deref(), &recorded, &categories, &assets).await;
                    (deltas, unpatched)
                }
                JobKind::Repair | JobKind::Cleanup => (Vec::new(), false),
            };
            Ok(Manifest { deltas, unpatched, ..manifest_of(build.tag.clone(), &categories, assets) })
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

    // Builds the manifest of the build the pre-download branch leads to, for the voice pack the install holds.
    fn predownload<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Option<Manifest>, String>> {
        Box::pin(async move {
            let Some(auth) = pre_download_auth_for_profile(cx.profile).await? else {
                return Ok(None);
            };
            let build = cached_build(&auth).await?;
            let audio_language = installed_audio_language(cx.app, cx.profile, cx.dir, &build).await;
            let categories = selected_categories(&build, &audio_language)?;
            if categories.is_empty() {
                return Ok(None);
            }
            let assets = fetch_manifests(&categories).await?;
            let installed = Publisher::installed_version(self, cx.dir);
            let recorded = validator::recorded(cx.dir).await.groups;
            let deltas =
                update_deltas(&auth, &build.tag, installed.as_deref(), &recorded, &categories, &assets).await;
            Ok(Some(Manifest { deltas, ..manifest_of(build.tag.clone(), &categories, assets) }))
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

    // Raises the frame-rate option in the game's registry settings where its profile names one.
    fn set_frame_rate(&self, profile: &Value, _root: &Path) -> Result<(), String> {
        set_frame_rate(profile)
    }

    // Writes the window size and mode into the game's registry settings where its profile names them.
    fn set_display(&self, profile: &Value, size: Option<(u32, u32)>, windowed: bool) -> Result<(), String> {
        set_display(profile, size, windowed)
    }

    // Names HoYoPlay, which updates the games it knows wherever they are while it runs, even from the tray.
    fn official_launcher(&self) -> Option<OfficialLauncher> {
        Some(OfficialLauncher { name: "HoYoPlay", process: "HYP.exe", beside_game: false })
    }

    // Names the DirectX setup folder some installs ship, which the games' integrity checks flag as tampering.
    fn leftovers<'a>(&'a self, _cx: &'a Cx<'a>, _manifest: &'a Manifest, _before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(async { Leftovers { dirs: vec![DX_SETUP.into()], ..Leftovers::default() } })
    }
}

// Tells whether a build file sits in the DirectX setup folder, which is never installed.
fn in_dx_setup(name: &str) -> bool {
    name.split(['/', '\\']).next().is_some_and(|top| top.eq_ignore_ascii_case(DX_SETUP))
}

// Turns categories and their files into chunked entries, folders, groups and mirrors.
fn manifest_of(version: String, categories: &[&Category], assets: Vec<Vec<Asset>>) -> Manifest {
    let mut manifest = Manifest { version, ..Manifest::default() };
    for (category, assets) in categories.iter().zip(assets) {
        let store = Arc::new(Store {
            prefix: category.chunk_prefix.as_str().into(),
            compressed: category.chunk_compressed,
            local: Vec::new(),
        });
        if let Some(origin) = engine::url_origin(&category.chunk_prefix).filter(|o| !manifest.mirrors.contains(o)) {
            manifest.mirrors.push(origin);
        }
        manifest.groups.push(category.matching_field.clone());
        for asset in assets.into_iter().filter(|asset| !in_dx_setup(&asset.name)) {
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

// ------------ Builds And Branches ------------
// Asks the Hoyoverse API of the game's region which build of a game is current, and which categories (game
// files, each voice language) it is made of, along with the credentials to fetch them.

const HOYOPLAY: &str = "hoyoplay";

#[derive(Debug, Clone)]
pub struct Category {
    pub matching_field: String,
    pub manifest_id: String,
    pub manifest_url: String,
    pub chunk_prefix: String,
    pub chunk_compressed: bool,
    pub manifest_compressed: bool,
    pub total_bytes: u64,
    pub compressed_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone)]
pub struct Build {
    pub tag: String,
    pub categories: Vec<Category>,
    pub unusable: Vec<String>,
}

impl Build {
    // Returns the category with the given matching field, or None.
    pub fn category(&self, matching_field: &str) -> Option<&Category> {
        self.categories
            .iter()
            .find(|c| c.matching_field == matching_field)
    }
}

// Tells whether a matching field names a voice language, with or without the mini prefix.
pub fn is_language_field(field: &str) -> bool {
    let f = field.strip_prefix("mini-").unwrap_or(field);
    matches!(f.as_bytes(), [a, b, b'-', c, d] if [a, b, c, d].iter().all(|x| x.is_ascii_lowercase()))
}

// Returns the game files first, then other non-voice categories, then the chosen voice pack.
pub fn install_categories<'a>(build: &'a Build, audio_language: &str) -> Vec<&'a Category> {
    let mut out: Vec<&Category> = build
        .categories
        .iter()
        .filter(|c| !is_language_field(&c.matching_field) && !c.matching_field.starts_with("mini-"))
        .collect();
    out.sort_by_key(|c| c.matching_field != CATEGORY_GAME);
    if let Some(audio) = build.category(audio_language) {
        out.push(audio);
    }
    out
}

// Returns the categories to install, failing when a needed one has no readable file list.
pub fn selected_categories<'a>(build: &'a Build, audio_language: &str) -> Result<Vec<&'a Category>, String> {
    let selected = |field: &str| field.is_empty() || field == audio_language || !(is_language_field(field) || field.starts_with("mini-"));
    match build.unusable.iter().find(|field| selected(field)) {
        Some(field) => Err(format!(
            "sophon: build {} lists the {} but its file list cannot be read, so nothing is installed from a partial list.",
            build.tag,
            if field.is_empty() { "a category".to_string() } else { category_label(field) }
        )),
        None => Ok(install_categories(build, audio_language)),
    }
}

// Returns a readable label for a category, such as game files or a language's audio.
pub fn category_label(matching_field: &str) -> String {
    match matching_field {
        CATEGORY_GAME => "game files".to_string(),
        "asb" => "asset bundles".to_string(),
        f if f.chars().all(|c| c.is_ascii_digit()) => "extra content".to_string(),
        f if is_language_field(f) => format!("{} audio", f.strip_prefix("mini-").unwrap_or(f)),
        f => f.to_string(),
    }
}

// Joins a URL prefix, name and suffix with a single slash.
fn join_url(prefix: &str, name: &str, suffix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    format!("{prefix}/{name}{suffix}")
}

// Reads a number or numeric string as an integer, or zero.
fn num(v: &Value) -> u64 {
    crate::backend::downloads::manifest::json_u64(Some(v)).unwrap_or(0)
}

// Reads a getBuild reply into its tag and categories, noting the ones without a usable download.
pub fn parse_build(body: &Value) -> Result<Build, String> {
    let data = body.get("data").ok_or_else(|| {
        format!(
            "sophon getBuild failed: {}",
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("no data")
        )
    })?;

    let listed = data
        .get("manifests")
        .and_then(|v| v.as_array())
        .ok_or("sophon getBuild returned no manifests")?;
    let read = |m: &Value| {
        let manifest = m.get("manifest")?;
        let id = manifest.get("id")?.as_str()?.to_string();
        let md = m.get("manifest_download")?;
        let cd = m.get("chunk_download")?;
        let stats = m.get("stats");
        Some(Category {
            matching_field: m.get("matching_field")?.as_str()?.to_string(),
            manifest_url: join_url(
                md.get("url_prefix")?.as_str()?,
                &id,
                md.get("url_suffix").and_then(|v| v.as_str()).unwrap_or(""),
            ),
            manifest_id: id,
            chunk_prefix: cd.get("url_prefix")?.as_str()?.to_string(),
            chunk_compressed: cd.get("compression").map(num).unwrap_or(0) != 0,
            manifest_compressed: md.get("compression").map(num).unwrap_or(0) != 0,
            total_bytes: stats
                .and_then(|s| s.get("uncompressed_size"))
                .map(num)
                .unwrap_or(0),
            compressed_bytes: stats
                .and_then(|s| s.get("compressed_size"))
                .map(num)
                .unwrap_or(0),
            file_count: stats
                .and_then(|s| s.get("file_count"))
                .map(num)
                .unwrap_or(0),
        })
    };
    let (mut categories, mut unusable) = (Vec::new(), Vec::new());
    for m in listed {
        match read(m) {
            Some(category) => categories.push(category),
            None => {
                let field = m.get("matching_field").and_then(Value::as_str).unwrap_or_default().to_string();
                log::warn!("sophon getBuild lists a manifest it gives no usable download for ({}).", if field.is_empty() { "unnamed" } else { &field });
                unusable.push(field);
            }
        }
    }

    if categories.is_empty() {
        return Err("sophon getBuild returned no usable manifests".into());
    }

    Ok(Build {
        tag: data
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        categories,
        unusable,
    })
}

pub const BRANCH_MAIN: &str = "main";
const BRANCH_PRE_DOWNLOAD: &str = "pre_download";

static PRE_DOWNLOAD_LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, PartialEq)]
pub struct BranchAuth {
    pub package_id: String,
    pub password: String,
    pub tag: String,
    pub branch: String,
    pub diff_tags: Vec<String>,
    pub build_url: String,
    pub patch_url: String,
}

// Finds the game's branch entry by game id, else by biz while only one game has that biz, as HI3's regions share one.
fn find_branch_entry<'a>(
    body: &'a Value,
    biz: &str,
    game_id: Option<&str>,
) -> Result<Option<&'a Value>, String> {
    let branches = body
        .get("data")
        .and_then(|d| d.get("game_branches"))
        .and_then(|v| v.as_array())
        .ok_or("sophon getGameBranches returned no branches")?;

    let by_id = game_id
        .and_then(|id| branches.iter().find(|b| b.pointer("/game/id").and_then(Value::as_str) == Some(id)));
    let mut by_biz = branches.iter().filter(|b| b.pointer("/game/biz").and_then(Value::as_str) == Some(biz));
    Ok(by_id.or_else(|| match (by_biz.next(), by_biz.next(), game_id) {
        (Some(only), None, _) => Some(only),
        (Some(first), Some(_), None) => Some(first),
        _ => None,
    }))
}

// Reads the package id, password, tag, branch name and diff tags of one branch.
pub fn parse_branch(
    body: &Value,
    biz: &str,
    game_id: Option<&str>,
    key: &str,
) -> Result<BranchAuth, String> {
    let entry = find_branch_entry(body, biz, game_id)?
        .and_then(|b| b.get(key))
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("sophon: no {key} branch for biz {biz}"))?;

    let field = |k: &str| {
        entry
            .get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    Ok(BranchAuth {
        package_id: field("package_id")
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no package_id"))?,
        password: field("password")
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no password"))?,
        tag: field("tag").unwrap_or_default(),
        branch: field("branch")
            .or_else(|| (key == BRANCH_MAIN).then(|| BRANCH_MAIN.to_string()))
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no branch name"))?,
        diff_tags: entry
            .get("diff_tags")
            .and_then(|v| v.as_array())
            .map(|tags| tags.iter().filter_map(|t| t.as_str()).filter(|t| !t.is_empty()).map(str::to_string).collect())
            .unwrap_or_default(),
        build_url: String::new(),
        patch_url: String::new(),
    })
}

// Returns the game's pre-download branch entry, or None when none is open.
fn pre_download_entry<'a>(body: &'a Value, biz: &str, game_id: Option<&str>) -> Option<&'a Value> {
    find_branch_entry(body, biz, game_id)
        .ok()
        .flatten()
        .and_then(|b| b.get(BRANCH_PRE_DOWNLOAD))
        .filter(|v| v.is_object())
}

// Returns a dedupe key and log line for an open pre-download, or None when there is none.
fn pre_download_log_key(body: &Value, biz: &str, game_id: Option<&str>) -> Option<(String, String)> {
    let entry = pre_download_entry(body, biz, game_id)?;
    Some(match parse_branch(body, biz, game_id, BRANCH_PRE_DOWNLOAD) {
        Ok(auth) => {
            let tag = if auth.tag.is_empty() {
                "an untagged build".to_string()
            } else {
                auth.tag
            };
            (
                format!("{biz}:{}:{tag}", auth.branch),
                format!("sophon: {biz} pre-download is open for {tag} on branch {}", auth.branch),
            )
        }
        Err(e) => {
            let fields: Vec<&str> = entry
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            (
                format!("{biz}:unreadable"),
                format!(
                    "sophon: {biz} pre-download entry could not be read ({e}); fields: {}",
                    fields.join(", ")
                ),
            )
        }
    })
}

// Logs an open pre-download once per build for the session.
fn note_pre_download(body: &Value, biz: &str, game_id: Option<&str>) {
    let Some((key, message)) = pre_download_log_key(body, biz, game_id) else {
        return;
    };
    let mut logged = PRE_DOWNLOAD_LOGGED.lock();
    if logged.contains(&key) {
        return;
    }
    logged.push(key);
    drop(logged);
    log::info!("{message}");
}

// Returns a HoYoPlay setting of the profile's region: the region's own value, then the global default.
fn hoyoplay(profile: &Value, key: &str, fallback: &str) -> Option<String> {
    let family = game_profiles::profile_str(profile, "overrideFamily");
    let global = family.is_empty() || family == HOYOPLAY;
    game_profiles::endpoint(profile, key).or_else(|| global.then(|| fallback.to_string()))
}

// Returns a HoYoPlay setting the profile's region needs, or an error naming the one not known yet.
fn required(profile: &Value, key: &str, fallback: &str) -> Result<String, String> {
    hoyoplay(profile, key, fallback)
        .ok_or_else(|| format!("{} is missing its {key} setting.", game_profiles::display_name(profile)))
}

// Builds a HoYoPlay API URL of the profile's region with its launcher id, language and extra parameters.
pub(in crate::backend) fn build_url(
    profile: &Value,
    endpoint: &str,
    params: &[(&str, &str)],
) -> Result<String, String> {
    let api = required(profile, "hypApiUrl", HYP_API_URL)?;
    let mut url = url::Url::parse(&format!("{}/{endpoint}", api.trim_end_matches('/')))
        .map_err(|e| format!("sophon: the HoYoPlay address {api} is not valid: {e}"))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("launcher_id", &required(profile, "hypLauncherId", HYP_LAUNCHER_ID)?);
        query.append_pair("language", &hoyoplay(profile, "hypLanguage", HYP_LANG).unwrap_or_else(|| HYP_LANG.into()));
        for (k, v) in params {
            query.append_pair(k, v);
        }
    }
    Ok(url.to_string())
}

// Fetches the game branches of the profile's region with retries, reusing a two-minute cached copy when allowed.
async fn fetch_branches(profile: &Value, allow_cached: bool) -> Result<Value, String> {
    let url = build_url(profile, "getGameBranches", &[])?;
    if allow_cached {
        if let Some(body) = BRANCHES_CACHE.get(&url) {
            return Ok(body);
        }
    }
    let body = http::with_retry(
        || http::get_json(&url),
        CONTROL_MAX_RETRIES,
        CONTROL_RETRY_BASE_MS,
        "sophon getGameBranches",
    )
    .await?;
    BRANCHES_CACHE.set(&url, body.clone());
    Ok(body)
}

// Returns the profile's HoYoPlay biz and game id.
fn biz_of(profile: &Value) -> Result<(String, Option<String>), String> {
    let biz = game_profiles::endpoint(profile, "hoyoBiz").ok_or("no hoyoBiz for sophon profile")?;
    Ok((biz, game_profiles::endpoint(profile, "hoyoGameId")))
}

// Fills in the build and patch addresses of the profile's region, left empty when the region has none yet.
fn with_downloads(profile: &Value, auth: BranchAuth) -> BranchAuth {
    BranchAuth {
        build_url: hoyoplay(profile, "buildUrl", BUILD_URL).unwrap_or_default(),
        patch_url: hoyoplay(profile, "patchBuildUrl", PATCH_BUILD_URL).unwrap_or_default(),
        ..auth
    }
}

// Returns the main branch credentials for the profile's game, noting any open pre-download.
async fn branch_auth_for_profile(profile: &Value, allow_cached: bool) -> Result<BranchAuth, String> {
    let (biz, game_id) = biz_of(profile)?;
    let body = fetch_branches(profile, allow_cached).await?;
    note_pre_download(&body, &biz, game_id.as_deref());
    parse_branch(&body, &biz, game_id.as_deref(), BRANCH_MAIN).map(|auth| with_downloads(profile, auth))
}

// Returns the pre-download branch credentials in a branch list, or nothing when no pre-download is open.
fn open_pre_download(body: &Value, biz: &str, game_id: Option<&str>) -> Result<Option<BranchAuth>, String> {
    match pre_download_entry(body, biz, game_id) {
        Some(_) => parse_branch(body, biz, game_id, BRANCH_PRE_DOWNLOAD).map(Some),
        None => Ok(None),
    }
}

// Returns the pre-download branch credentials for the profile's game, or nothing when none is open.
async fn pre_download_auth_for_profile(profile: &Value) -> Result<Option<BranchAuth>, String> {
    let (biz, game_id) = biz_of(profile)?;
    let open = open_pre_download(&fetch_branches(profile, true).await?, &biz, game_id.as_deref())?;
    Ok(open.map(|auth| with_downloads(profile, auth)))
}

// Returns the main branch credentials from a fresh branch list.
pub async fn fetch_branch_auth_for_profile(profile: &Value) -> Result<BranchAuth, String> {
    branch_auth_for_profile(profile, false).await
}

// Returns the main branch credentials, reusing a recent branch list.
pub async fn cached_branch_auth_for_profile(profile: &Value) -> Result<BranchAuth, String> {
    branch_auth_for_profile(profile, true).await
}

// Adds the branch, package id, password and optional tag to an endpoint URL.
fn build_query(endpoint: &str, auth: &BranchAuth, tag: Option<&str>) -> Result<String, String> {
    let mut url =
        url::Url::parse(endpoint).map_err(|e| format!("sophon: the build address {endpoint} is not valid: {e}"))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("branch", &auth.branch);
        query.append_pair("package_id", &auth.package_id);
        query.append_pair("password", &auth.password);
        if let Some(tag) = tag {
            query.append_pair("tag", tag);
        }
    }
    Ok(url.to_string())
}

// Fetches the current build of the branch.
pub async fn fetch_build(auth: &BranchAuth) -> Result<Build, String> {
    fetch_build_at(auth, None).await
}

// Fetches the branch's build at a tag, or the current one, with retries.
async fn fetch_build_at(auth: &BranchAuth, tag: Option<&str>) -> Result<Build, String> {
    if auth.build_url.is_empty() {
        return Err("sophon: this region's build address is not known yet".into());
    }
    let url = build_query(&auth.build_url, auth, tag)?;
    let body = http::with_retry(
        || http::get_json(&url),
        CONTROL_MAX_RETRIES,
        CONTROL_RETRY_BASE_MS,
        "sophon getBuild",
    )
    .await?;
    parse_build(&body)
}

const MAX_MANIFEST_BYTES: u64 = 1 << 30;

// ------------ HoYoverse Local Settings ------------
// What the HoYoverse games keep on this PC: the frame-rate and window settings in the game's registry key, which each
// profile names under unitySettings.

const WIDTH_VALUE: &str = "Screenmanager Resolution Width_h182942802";
const HEIGHT_VALUE: &str = "Screenmanager Resolution Height_h2627697771";
const IS_FULLSCREEN_VALUE: &str = "Screenmanager Is Fullscreen mode_h3981298716";
const FULLSCREEN_MODE_VALUE: &str = "Screenmanager Fullscreen mode_h3630240806";
const GRAPHICS_MODEL_VALUE: &str = "GraphicsSettings_Model_h2986158309";

// ------------ Registry Settings ------------
// Unity keeps the window size and mode as plain numbers; Star Rail keeps its graphics choices as JSON text.

// Opens the game's settings key for reading and writing, or tells why it cannot.
fn settings_key(profile: &Value) -> Result<RegKey, String> {
    let path = unity_settings(profile, "registry").ok_or("This game has no known settings key.")?;
    RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_READ | KEY_SET_VALUE).map_err(|_| {
        format!("{} has no saved settings yet. Start it once first.", game_profiles::display_name(profile))
    })
}

// Returns one field of the profile's unitySettings, or nothing when it is not set.
fn unity_settings<'a>(profile: &'a Value, field: &str) -> Option<&'a str> {
    profile.get("unitySettings")?.get(field)?.as_str()
}

// Writes the window size and windowed mode the game reads on its next start.
fn set_display(profile: &Value, size: Option<(u32, u32)>, windowed: bool) -> Result<(), String> {
    let Some(screen) = unity_settings(profile, "screen") else {
        return Ok(());
    };
    let key = settings_key(profile)?;
    let failed = |e: std::io::Error| format!("Could not save the window settings ({e}).");
    if let Some((width, height)) = size {
        key.set_value(WIDTH_VALUE, &width).map_err(failed)?;
        key.set_value(HEIGHT_VALUE, &height).map_err(failed)?;
    }
    if windowed {
        match screen {
            "isFullscreen" => key.set_value(IS_FULLSCREEN_VALUE, &0u32).map_err(failed)?,
            "fullscreenMode" => key.set_value(FULLSCREEN_MODE_VALUE, &3u32).map_err(failed)?,
            _ => {}
        }
    }
    Ok(())
}

// Raises the frame-rate field of the game's graphics settings to the profile's rate, keeping every other field.
fn set_frame_rate(profile: &Value) -> Result<(), String> {
    let (Some("graphicsModel"), Some(fps)) =
        (unity_settings(profile, "fps"), game_profiles::frame_rate_setting(profile))
    else {
        return Ok(());
    };
    let key = settings_key(profile)?;
    let name = game_profiles::display_name(profile);
    let unknown = || format!("{name}'s graphics settings are in a format Peebify doesn't know.");
    let raw = key.get_raw_value(GRAPHICS_MODEL_VALUE).map_err(|_| format!("{name} has no saved graphics settings yet."))?;
    if raw.vtype != REG_BINARY {
        return Err(unknown());
    }
    let end = raw.bytes.iter().position(|b| *b == 0).unwrap_or(raw.bytes.len());
    let mut settings: Value = serde_json::from_slice(&raw.bytes[..end]).map_err(|_| unknown())?;
    if !with_frame_rate(&mut settings, fps) {
        return Ok(());
    }
    let mut bytes = settings.to_string().into_bytes();
    bytes.push(0);
    key.set_raw_value(GRAPHICS_MODEL_VALUE, &RegValue { bytes: bytes.into(), vtype: REG_BINARY })
        .map_err(|e| format!("Could not save {name}'s graphics settings ({e})."))?;
    log::info!("[fps] set {name}'s own frame rate to {fps}");
    Ok(())
}

// Sets the FPS field of the settings object, telling whether it changed.
fn with_frame_rate(settings: &mut Value, fps: u32) -> bool {
    let Some(fields) = settings.as_object_mut() else {
        return false;
    };
    if fields.get("FPS").and_then(Value::as_u64).is_some_and(|now| now >= u64::from(fps)) {
        return false;
    }
    fields.insert("FPS".to_string(), json!(fps));
    true
}

// ------------ HoYoverse (Sophon) Patches ------------
// The patch side of a build: getPatchBuild's per-category patch lists (zstd protobuf), and the deltas an update takes
// from them. A file is patched only from an old file it names, and only where the list agrees with the build's own.

const PATCH_BUILD_URL: &str = "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getPatchBuild";

// ------------ Patch Lists ------------
// SophonDiff: every file of the new build with, per source version, where its patch sits in a shared blob and which
// old file it reads. The delete lists (field 2) are skipped: clean-up works from the install record.
#[derive(Debug, Clone, Default, PartialEq)]
struct DiffChunk {
    patch_name: String,
    patch_size: u64,
    patch_offset: u64,
    patch_length: u64,
    original_filename: String,
    original_file_length: u64,
    original_md5: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct DiffFile {
    name: String,
    size: u64,
    md5: String,
    chunks: Vec<(String, DiffChunk)>,
}

impl DiffFile {
    // Returns this file's patch from the given source version, or nothing when it has none.
    fn from_tag(&self, tag: &str) -> Option<&DiffChunk> {
        self.chunks.iter().find(|(from, _)| from == tag).map(|(_, chunk)| chunk)
    }
}

// Reads one patch entry: where the patch sits in its blob and which old file it reads.
fn parse_diff_chunk(buf: &[u8]) -> Result<DiffChunk, String> {
    let mut r = Reader::new(buf);
    let mut c = DiffChunk::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => c.patch_name = r.string()?,
            (4, 0) => c.patch_size = r.varint()?,
            (6, 0) => c.patch_offset = r.varint()?,
            (7, 0) => c.patch_length = r.varint()?,
            (8, 2) => c.original_filename = r.string()?,
            (9, 0) => c.original_file_length = r.varint()?,
            (10, 2) => c.original_md5 = r.string()?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(c)
}

// Reads one source version tag together with the patch the file has from it.
fn parse_chunk_entry(buf: &[u8]) -> Result<(String, DiffChunk), String> {
    let mut r = Reader::new(buf);
    let (mut tag, mut chunk) = (String::new(), DiffChunk::default());
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => tag = r.string()?,
            (2, 2) => chunk = parse_diff_chunk(r.slice()?)?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok((tag, chunk))
}

// Reads one file of the new build with its size, MD5 and patches per source version.
fn parse_diff_file(buf: &[u8]) -> Result<DiffFile, String> {
    let mut r = Reader::new(buf);
    let mut f = DiffFile::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => f.name = r.string()?,
            (2, 0) => f.size = r.varint()?,
            (3, 2) => f.md5 = r.string()?,
            (4, 2) => f.chunks.push(parse_chunk_entry(r.slice()?)?),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(f)
}

// Reads a whole patch list into its files, skipping fields it does not know.
fn parse_diff(buf: &[u8]) -> Result<Vec<DiffFile>, String> {
    let mut r = Reader::new(buf);
    let mut files = Vec::new();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => files.push(parse_diff_file(r.slice()?)?),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(files)
}

// Turns a downloaded patch list into its files, unpacking zstd first when it is compressed.
fn decode_diff(manifest_id: &str, compressed: bool, bytes: &[u8]) -> Result<Vec<DiffFile>, String> {
    if !compressed {
        return parse_diff(bytes);
    }
    let raw = decode_capped(bytes, MAX_MANIFEST_BYTES)
        .map_err(|e| format!("sophon: patch list {manifest_id} is not valid zstd: {e}"))?;
    parse_diff(&raw)
}

// ------------ Patch Builds ------------
// getPatchBuild names the build its patches lead to and, per category, its patch list, its blob folder and the
// source versions it has patches from (the keys of its stats).
#[derive(Debug, Clone, PartialEq)]
struct PatchCategory {
    matching_field: String,
    manifest_id: String,
    manifest_url: String,
    manifest_compressed: bool,
    diff_prefix: String,
    diff_suffix: String,
    from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct PatchBuild {
    tag: String,
    categories: Vec<PatchCategory>,
}

// Reads a getPatchBuild answer into its target build and per-category patch lists.
fn parse_patch_build(body: &Value) -> Result<PatchBuild, String> {
    let data = body.get("data").filter(|d| d.is_object()).ok_or_else(|| {
        format!(
            "sophon getPatchBuild failed: {}",
            body.get("message").and_then(|v| v.as_str()).unwrap_or("no data")
        )
    })?;
    let text = |v: Option<&Value>| v.and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let categories = data
        .get("manifests")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let id = m.pointer("/manifest/id")?.as_str()?.to_string();
                    let md = m.get("manifest_download")?;
                    let dd = m.get("diff_download")?;
                    Some(PatchCategory {
                        matching_field: m.get("matching_field")?.as_str()?.to_string(),
                        manifest_url: join_url(md.get("url_prefix")?.as_str()?, &id, &text(md.get("url_suffix"))),
                        manifest_id: id,
                        manifest_compressed: md.get("compression").map(num).unwrap_or(0) != 0,
                        diff_prefix: dd.get("url_prefix")?.as_str()?.to_string(),
                        diff_suffix: text(dd.get("url_suffix")),
                        from: m
                            .get("stats")
                            .and_then(|s| s.as_object())
                            .map(|s| s.keys().cloned().collect())
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(PatchBuild { tag: text(data.get("tag")), categories })
}

// Posts an empty request to getPatchBuild and returns its JSON, failing on anything but 200.
async fn post_json(url: &str) -> Result<Value, String> {
    let response = http::client()
        .post(url)
        .body("")
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} from getPatchBuild"));
    }
    let bytes = http::read_capped(response, url).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JSON from getPatchBuild: {e}"))
}

// Asks getPatchBuild for this branch's patches, retrying on failure.
async fn fetch_patch_build(auth: &BranchAuth) -> Result<PatchBuild, String> {
    if auth.patch_url.is_empty() {
        return Err("sophon: this region's patch address is not known yet".into());
    }
    let url = build_query(&auth.patch_url, auth, None)?;
    let body = http::with_retry(|| post_json(&url), CONTROL_MAX_RETRIES, CONTROL_RETRY_BASE_MS, "sophon getPatchBuild").await?;
    parse_patch_build(&body)
}

// Downloads one category's patch list through the shared manifest cache.
async fn fetch_diff(category: &PatchCategory) -> Result<Vec<DiffFile>, String> {
    let (id, compressed) = (category.manifest_id.clone(), category.manifest_compressed);
    fetch_cached(&category.manifest_id, &category.manifest_url, move |bytes| decode_diff(&id, compressed, bytes)).await
}

// ------------ Choosing Deltas ------------
// Patches come only from a version listed in diff_tags, only for categories already installed, and only where the patch
// build has stats for that version. Each file then needs an old file to read and must match the build's own entry.

// Returns the installed version to patch from, or nothing when patches cannot start there.
fn patch_source<'a>(auth: &BranchAuth, installed: Option<&'a str>, target: &str) -> Option<&'a str> {
    installed.filter(|tag| !tag.is_empty() && *tag != target && auth.diff_tags.iter().any(|d| d == tag))
}

// Picks the installed categories that have patches from the given version, with their index.
fn patched_categories(
    categories: &[&Category],
    recorded: &[String],
    build: &PatchBuild,
    from: &str,
) -> Vec<(usize, PatchCategory)> {
    categories
        .iter()
        .enumerate()
        .filter(|(_, c)| recorded.is_empty() || recorded.contains(&c.matching_field))
        .filter_map(|(i, c)| {
            build
                .categories
                .iter()
                .find(|p| p.matching_field == c.matching_field && p.from.iter().any(|t| t == from))
                .map(|p| (i, p.clone()))
        })
        .collect()
}

// Builds the deltas for one category, keeping only files whose patch and old file check out.
fn deltas_from(assets: &[Asset], files: &[DiffFile], from: &str, category: &PatchCategory) -> Vec<Delta> {
    let by_name: HashMap<&str, &Asset> =
        assets.iter().filter(|a| !a.is_dir()).map(|a| (a.name.as_str(), a)).collect();
    files
        .iter()
        .filter_map(|file| {
            let chunk = file.from_tag(from)?;
            if chunk.original_filename.is_empty() || chunk.patch_name.is_empty() || chunk.patch_length == 0 {
                return None;
            }
            let end = chunk.patch_offset.checked_add(chunk.patch_length)?;
            if chunk.patch_size != 0 && end > chunk.patch_size {
                return None;
            }
            let asset = by_name.get(file.name.as_str())?;
            let hash = Hash::parse(&asset.md5);
            if hash == Hash::None || asset.size != file.size || Hash::parse(&file.md5) != hash {
                return None;
            }
            let base_hash = Hash::parse(&chunk.original_md5);
            if base_hash == Hash::None {
                return None;
            }
            Some(Delta::single(
                Patch::range(
                    join_url(&category.diff_prefix, &chunk.patch_name, &category.diff_suffix),
                    chunk.patch_offset,
                    chunk.patch_length,
                ),
                Base::new(chunk.original_filename.as_str(), chunk.original_file_length, base_hash),
                asset.name.as_str(),
                extract::hpatchz_patcher(),
            ))
        })
        .collect()
}

// Returns every delta an update can use, or an empty list so the update downloads whole files.
async fn update_deltas(
    auth: &BranchAuth,
    target: &str,
    installed: Option<&str>,
    recorded: &[String],
    categories: &[&Category],
    assets: &[Vec<Asset>],
) -> Vec<Delta> {
    use futures::stream::{self, StreamExt};

    let Some(from) = patch_source(auth, installed, target) else {
        if let Some(tag) = installed.filter(|tag| *tag != target) {
            log::info!("sophon: no patches from {tag} to {target} (offered from: {}).", auth.diff_tags.join(", "));
        }
        return Vec::new();
    };
    let build = match fetch_patch_build(auth).await {
        Ok(build) => build,
        Err(e) => {
            log::warn!("sophon: could not read the patches from {from} to {target}, downloading files instead: {e}");
            return Vec::new();
        }
    };
    if build.tag != target {
        log::warn!("sophon: the patches lead to {} rather than {target}, downloading files instead.", build.tag);
        return Vec::new();
    }
    let planned = patched_categories(categories, recorded, &build, from);
    let lists: Vec<(usize, PatchCategory, Result<Vec<DiffFile>, String>)> = stream::iter(planned)
        .map(|(i, category)| async move {
            let list = fetch_diff(&category).await;
            (i, category, list)
        })
        .buffered(8)
        .collect()
        .await;

    let mut deltas = Vec::new();
    for (i, category, list) in lists {
        match list {
            Ok(files) => deltas.extend(deltas_from(assets.get(i).map_or(&[][..], Vec::as_slice), &files, from, &category)),
            Err(e) => log::warn!("sophon: the {} patch list is unreadable, downloading its files instead: {e}", category.matching_field),
        }
    }
    let bytes: u64 = deltas.iter().map(|d| d.patch.size).sum();
    log::info!("sophon: {} files can be patched from {from} to {target} with {bytes} bytes of patches.", deltas.len());
    deltas
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ HoYoverse Local Settings Tests ------------
    // The frame-rate field raised without touching the others.

    #[test]
    fn the_frame_rate_is_raised_and_the_other_fields_kept() {
        let mut settings = json!({ "FPS": 60, "EnableVSync": false });
        assert!(with_frame_rate(&mut settings, 120));
        assert_eq!(settings, json!({ "FPS": 120, "EnableVSync": false }));
        assert!(!with_frame_rate(&mut settings, 120));
        assert!(!with_frame_rate(&mut json!([1]), 120));
    }
}

#[cfg(test)]
mod sophon_tests {
    use crate::backend::downloads::manifest::{Base, Patch};
    use crate::backend::system::fs_util::{md5_hex, TempDir};

    use super::{
        decode_diff, deltas_from, open_pre_download, parse_branch, parse_build, parse_diff, parse_patch_build,
        patch_source, patched_categories, pre_download_log_key, DiffChunk, DiffFile, PatchBuild, PatchCategory,
        BRANCH_MAIN, BRANCH_PRE_DOWNLOAD, PATCH_BUILD_URL, *,
    };

    // ------------ HoYoverse (Sophon) Tests ------------
    // Manifest and patch-list decoding, branch parsing, delta selection, voice packs and the requests Sophon makes.

    #[test]
    fn manifests_that_unpack_past_the_limit_are_refused() {
        let packed = zstd::encode_all(&vec![0u8; 4096][..], 3).unwrap();
        assert_eq!(decode_capped(&packed, 4096).unwrap().len(), 4096);
        assert!(decode_capped(&packed, 4095).is_err());
        assert!(decode_capped(b"not zstd", 4096).is_err());
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_records_voice_languages_are_its_full_audio_categories() {
        assert_eq!(voice_languages(&strings(&["game", "asb", "ja-jp", "mini-en-us"])), strings(&["ja-jp"]));
        assert!(voice_languages(&strings(&["game", "1234"])).is_empty());
    }

    #[test]
    fn count_present_assets_needs_the_exact_size() {
        let dir = TempDir::new("count-present");
        dir.write("Audio/Japanese/a.pck", b"abcd");
        dir.write("Audio/Japanese/b.pck", b"ab");
        let sized =
            |name: &str, size: u64| Asset { name: name.to_string(), size, md5: "x".to_string(), ..Asset::default() };
        let assets = vec![
            sized("Audio/Japanese/a.pck", 4),
            sized("Audio/Japanese/b.pck", 4),
            sized("Audio/Japanese/c.pck", 4),
            Asset { name: "Audio/Japanese".to_string(), asset_type: 64, ..Asset::default() },
        ];
        assert_eq!(count_present_assets(&dir.0, &assets), 1);
    }

    #[test]
    fn pick_voice_language_takes_the_pack_with_the_most_files() {
        let counts = |list: &[(&str, usize)]| list.iter().map(|(l, n)| (l.to_string(), *n, 100)).collect::<Vec<_>>();
        assert_eq!(
            pick_voice_language(&counts(&[("en-us", 3), ("ja-jp", 90), ("ko-kr", 0)])),
            Some("ja-jp".to_string())
        );
        assert_eq!(pick_voice_language(&counts(&[("en-us", 40), ("ja-jp", 40)])), Some("en-us".to_string()));
        assert_eq!(pick_voice_language(&counts(&[("en-us", 0), ("ja-jp", 0)])), None);
        assert_eq!(pick_voice_language(&[]), None);
    }

    fn asset_of(name: &str, parts: &[&[u8]]) -> Asset {
        let mut offset = 0u64;
        let chunks = parts
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                let chunk = Chunk {
                    name: format!("chunk{i}").into(),
                    offset,
                    compressed_size: bytes.len() as u64,
                    size: bytes.len() as u64,
                    ..Chunk::default()
                };
                offset += bytes.len() as u64;
                chunk
            })
            .collect();
        Asset { name: name.to_string(), chunks, asset_type: 0, size: offset, md5: md5_hex(&parts.concat()) }
    }

    fn category(field: &str, prefix: &str) -> Category {
        Category {
            matching_field: field.to_string(),
            manifest_id: String::new(),
            manifest_url: String::new(),
            chunk_prefix: prefix.to_string(),
            chunk_compressed: true,
            manifest_compressed: false,
            total_bytes: 0,
            compressed_bytes: 0,
            file_count: 0,
        }
    }

    #[test]
    fn a_build_becomes_chunked_entries_sharing_one_store_per_category() {
        let game = category("game", "https://a.example.com/chunks");
        let voice = category("ja-jp", "https://a.example.com/audio");
        let folder = Asset { name: "GenshinImpact_Data/Empty".to_string(), asset_type: 64, ..Asset::default() };
        let assets = vec![
            vec![asset_of("a.blk", &[b"aaaa", b"bb"]), asset_of("b.blk", &[b"cc"]), folder],
            vec![asset_of("Audio/ja.pck", &[b"dd"])],
        ];
        let manifest = manifest_of("5.3.0".to_string(), &[&game, &voice], assets);
        assert_eq!(manifest.version, "5.3.0");
        assert_eq!(manifest.entries.iter().map(|e| &*e.path).collect::<Vec<_>>(), ["a.blk", "b.blk", "Audio/ja.pck"]);
        assert_eq!(manifest.dirs, vec![Box::<str>::from("GenshinImpact_Data/Empty")]);
        assert_eq!(manifest.mirrors, strings(&["https://a.example.com"]));
        assert_eq!(manifest.groups, strings(&["game", "ja-jp"]));
        let store = |e: &Entry| match &e.source {
            Source::Chunks { store, .. } => Arc::clone(store),
            _ => unreachable!(),
        };
        assert!(Arc::ptr_eq(&store(&manifest.entries[0]), &store(&manifest.entries[1])));
        assert_eq!(&*store(&manifest.entries[2]).prefix, "https://a.example.com/audio");
        let first = &manifest.entries[0];
        assert_eq!((first.size, first.fetch_size(), first.hash.expected()), (6, 6, md5_hex(b"aaaabb")));
    }

    fn build_body(manifests: Vec<Value>) -> Value {
        json!({ "data": { "tag": "5.3.0", "manifests": manifests } })
    }

    fn listed(field: &str) -> Value {
        json!({
            "matching_field": field,
            "manifest": { "id": format!("m-{field}") },
            "manifest_download": { "url_prefix": "https://a.example.com/manifests" },
            "chunk_download": { "url_prefix": "https://a.example.com/chunks" },
        })
    }

    fn broken(field: &str) -> Value {
        json!({ "matching_field": field, "manifest": { "id": format!("m-{field}") } })
    }

    fn fields(categories: Result<Vec<&Category>, String>) -> Result<Vec<String>, String> {
        categories.map(|list| list.iter().map(|c| c.matching_field.clone()).collect())
    }

    #[test]
    fn a_selected_category_the_build_lists_but_cannot_be_read_fails_the_job() {
        let build = parse_build(&build_body(vec![listed("game"), broken("en-us"), listed("ja-jp")])).unwrap();
        assert!(
            selected_categories(&build, "en-us").is_err(),
            "the installed voice pack would be dropped from the file list"
        );
        assert_eq!(fields(selected_categories(&build, "ja-jp")), Ok(strings(&["game", "ja-jp"])));
        assert_eq!(
            fields(selected_categories(&build, "ko-kr")),
            Ok(strings(&["game"])),
            "a language the build does not offer is no error"
        );

        let extras = parse_build(&build_body(vec![listed("game"), broken("1234"), listed("en-us")])).unwrap();
        assert!(selected_categories(&extras, "en-us").is_err());
        let unnamed =
            parse_build(&build_body(vec![listed("game"), json!({ "manifest": {} }), listed("en-us")])).unwrap();
        assert!(selected_categories(&unnamed, "en-us").is_err());
        let other_minis =
            parse_build(&build_body(vec![listed("game"), broken("mini-en-us"), listed("en-us")])).unwrap();
        assert_eq!(fields(selected_categories(&other_minis, "en-us")), Ok(strings(&["game", "en-us"])));
    }

    #[test]
    fn a_manifest_that_lists_no_files_is_an_error_not_an_empty_category() {
        let voice = category("en-us", "https://a.example.com/audio");
        assert!(decode_manifest(&voice, b"").is_err());
    }

    #[test]
    fn a_missing_chunk_offset_reads_as_zero() {
        let chunk = parse_chunk(&[0x0a, 1, b'a', 0x28, 7]).unwrap();
        assert_eq!(&*chunk.name, "a");
        assert_eq!(chunk.offset, 0);
        assert_eq!(chunk.size, 7);
    }

    #[test]
    fn an_empty_file_is_not_a_directory() {
        let empty_file = Asset { name: "marker".to_string(), md5: md5_hex(b""), ..Asset::default() };
        assert!(!empty_file.is_dir());
        let dir = Asset { name: "folder".to_string(), ..Asset::default() };
        assert!(dir.is_dir());
        let typed_dir = Asset { name: "folder".to_string(), asset_type: 64, md5: md5_hex(b""), ..Asset::default() };
        assert!(typed_dir.is_dir());
    }

    #[test]
    fn an_oversized_chunk_is_rejected() {
        let mut asset = asset_of("Data/blob.blk", &[b"aaaa"]);
        asset.chunks[0].size = MAX_CHUNK_BYTES + 1;
        asset.size = MAX_CHUNK_BYTES + 1;
        assert!(validate_asset(&asset).unwrap_err().contains("byte limit"));
    }

    fn branches_body(pre_download: Value) -> Value {
        serde_json::json!({
            "data": {
                "game_branches": [
                    {
                        "game": { "id": "other", "biz": "nap_global" },
                        "main": { "package_id": "p0", "password": "w0", "tag": "1.0.0" },
                        "pre_download": null
                    },
                    {
                        "game": { "id": "gopR6Cufr3", "biz": "hk4e_global" },
                        "main": {
                            "package_id": "p1",
                            "branch": "main",
                            "password": "w1",
                            "tag": "5.0.0",
                            "diff_tags": ["4.8.0", "", "4.7.0"]
                        },
                        "pre_download": pre_download
                    }
                ]
            }
        })
    }

    #[test]
    fn the_main_branch_defaults_its_branch_name_to_main() {
        let body = branches_body(Value::Null);
        let auth = parse_branch(&body, "nap_global", None, BRANCH_MAIN).unwrap();
        assert_eq!(auth.branch, "main");
        assert_eq!(auth.package_id, "p0");
        let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_MAIN).unwrap();
        assert_eq!(auth.tag, "5.0.0");
        assert_eq!(auth.branch, "main");
    }

    #[test]
    fn the_pre_download_branch_carries_its_own_branch_name() {
        let body = branches_body(serde_json::json!({
            "package_id": "p2",
            "branch": "predownload",
            "password": "w2",
            "tag": "5.1.0"
        }));
        let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_PRE_DOWNLOAD).unwrap();
        assert_eq!(
            auth,
            BranchAuth {
                package_id: "p2".to_string(),
                password: "w2".to_string(),
                tag: "5.1.0".to_string(),
                branch: "predownload".to_string(),
                diff_tags: Vec::new(),
                build_url: String::new(),
                patch_url: String::new(),
            }
        );
        let (key, message) = pre_download_log_key(&body, "hk4e_global", Some("gopR6Cufr3")).unwrap();
        assert_eq!(key, "hk4e_global:predownload:5.1.0");
        assert!(message.contains("5.1.0"));
        assert!(!message.contains("w2"));
    }

    #[test]
    fn a_closed_pre_download_is_not_reported() {
        let body = branches_body(Value::Null);
        assert!(parse_branch(&body, "hk4e_global", None, BRANCH_PRE_DOWNLOAD).is_err());
        assert!(pre_download_log_key(&body, "hk4e_global", None).is_none());
        assert!(pre_download_log_key(&body, "nap_global", None).is_none());
    }

    #[test]
    fn a_pre_download_is_offered_only_while_its_branch_is_open() {
        let closed = branches_body(Value::Null);
        assert_eq!(open_pre_download(&closed, "hk4e_global", Some("gopR6Cufr3")), Ok(None));
        let branch =
            serde_json::json!({ "package_id": "p2", "branch": "predownload", "password": "w2", "tag": "5.1.0" });
        let open = branches_body(branch);
        let auth = open_pre_download(&open, "hk4e_global", Some("gopR6Cufr3")).unwrap().unwrap();
        assert_eq!((auth.branch.as_str(), auth.tag.as_str()), ("predownload", "5.1.0"));
        let broken = branches_body(serde_json::json!({ "branch": "predownload", "tag": "5.1.0" }));
        assert!(open_pre_download(&broken, "hk4e_global", Some("gopR6Cufr3")).is_err());
    }

    #[test]
    fn a_pre_download_without_a_branch_name_is_reported_without_its_secrets() {
        let body = branches_body(serde_json::json!({
            "package_id": "p2",
            "password": "w2",
            "tag": "5.1.0"
        }));
        assert!(parse_branch(&body, "hk4e_global", None, BRANCH_PRE_DOWNLOAD).is_err());
        let (key, message) = pre_download_log_key(&body, "hk4e_global", None).unwrap();
        assert_eq!(key, "hk4e_global:unreadable");
        assert!(message.contains("package_id"));
        assert!(!message.contains("w2"));
    }

    #[test]
    fn a_repair_checks_the_installed_voice_pack_not_one_only_picked() {
        let installed = strings(&["game", "en-us"]);
        assert_eq!(installed_language("ja-jp".to_string(), &installed), "en-us");
        assert_eq!(installed_language("en-us".to_string(), &installed), "en-us");
        let both = strings(&["game", "en-us", "ja-jp"]);
        assert_eq!(installed_language("ja-jp".to_string(), &both), "ja-jp");
        assert_eq!(installed_language("ja-jp".to_string(), &[]), "ja-jp");
        assert_eq!(installed_language("ja-jp".to_string(), &strings(&["game"])), "ja-jp");
    }

    #[test]
    fn hoyoplay_version_comes_from_the_general_section() {
        let ini = "\u{feff}[general]\r\nchannel=1\r\ngame_version = 5.1.0 \r\n[other]\r\ngame_version=9.9.9\r\n";
        assert_eq!(hoyoplay_game_version(ini), Some("5.1.0".to_string()));
    }

    #[test]
    fn hoyoplay_version_ignores_empty_and_foreign_sections() {
        assert_eq!(hoyoplay_game_version("[general]\ngame_version=\n"), None);
        assert_eq!(hoyoplay_game_version("[launcher]\ngame_version=1.0\n"), None);
        assert_eq!(hoyoplay_game_version("GAME_VERSION=2.0"), Some("2.0".to_string()));
        assert_eq!(hoyoplay_game_version(""), None);
    }

    #[test]
    fn diff_tags_are_read_from_the_main_branch() {
        let body = branches_body(Value::Null);
        let auth = parse_branch(&body, "hk4e_global", Some("gopR6Cufr3"), BRANCH_MAIN).unwrap();
        assert_eq!(auth.diff_tags, strings(&["4.8.0", "4.7.0"]));
        assert!(parse_branch(&body, "nap_global", None, BRANCH_MAIN).unwrap().diff_tags.is_empty());
    }

    fn auth_with(diff_tags: &[&str]) -> BranchAuth {
        BranchAuth {
            package_id: "p1".to_string(),
            password: "w1".to_string(),
            tag: "4.7.0".to_string(),
            branch: "main".to_string(),
            diff_tags: strings(diff_tags),
            build_url: String::new(),
            patch_url: String::new(),
        }
    }

    #[test]
    fn builds_are_asked_for_by_tag_and_patches_by_branch() {
        let auth = auth_with(&["4.6.0"]);
        assert_eq!(
            build_query(BUILD_URL, &auth, Some("4.6.0")).unwrap(),
            "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild?branch=main&package_id=p1&password=w1&tag=4.6.0"
        );
        assert_eq!(
            build_query(BUILD_URL, &auth, None).unwrap(),
            "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getBuild?branch=main&package_id=p1&password=w1"
        );
        assert_eq!(
            build_query(PATCH_BUILD_URL, &auth, None).unwrap(),
            "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getPatchBuild?branch=main&package_id=p1&password=w1"
        );
    }

    #[test]
    fn only_a_listed_installed_version_is_patched_from() {
        let auth = auth_with(&["4.6.0", "4.5.0"]);
        assert_eq!(patch_source(&auth, Some("4.6.0"), "4.7.0"), Some("4.6.0"));
        assert_eq!(patch_source(&auth, Some("4.5.0"), "4.7.0"), Some("4.5.0"));
        assert_eq!(patch_source(&auth, Some("4.4.0"), "4.7.0"), None);
        assert_eq!(patch_source(&auth, Some("4.7.0"), "4.7.0"), None);
        assert_eq!(patch_source(&auth, None, "4.7.0"), None);
        assert_eq!(patch_source(&auth_with(&[]), Some("4.6.0"), "4.7.0"), None);
    }

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }

    fn put_bytes(field: u64, data: &[u8], out: &mut Vec<u8>) {
        varint((field << 3) | 2, out);
        varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn put_int(field: u64, v: u64, out: &mut Vec<u8>) {
        varint(field << 3, out);
        varint(v, out);
    }

    fn encode_chunk(c: &DiffChunk) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(1, c.patch_name.as_bytes(), &mut out);
        put_bytes(2, b"4.6.0", &mut out);
        put_bytes(3, b"build", &mut out);
        put_int(4, c.patch_size, &mut out);
        put_bytes(5, b"0123456789abcdef0123456789abcdef", &mut out);
        put_int(6, c.patch_offset, &mut out);
        put_int(7, c.patch_length, &mut out);
        put_bytes(8, c.original_filename.as_bytes(), &mut out);
        put_int(9, c.original_file_length, &mut out);
        put_bytes(10, c.original_md5.as_bytes(), &mut out);
        out
    }

    fn encode_diff(files: &[DiffFile]) -> Vec<u8> {
        let mut out = Vec::new();
        for f in files {
            let mut file = Vec::new();
            put_bytes(1, f.name.as_bytes(), &mut file);
            put_int(2, f.size, &mut file);
            put_bytes(3, f.md5.as_bytes(), &mut file);
            for (tag, chunk) in &f.chunks {
                let mut entry = Vec::new();
                put_bytes(1, tag.as_bytes(), &mut entry);
                put_bytes(2, &encode_chunk(chunk), &mut entry);
                put_bytes(4, &entry, &mut file);
            }
            put_bytes(1, &file, &mut out);
        }
        let (mut unused, mut list, mut entry) = (Vec::new(), Vec::new(), Vec::new());
        put_bytes(1, b"gone.blk", &mut unused);
        put_int(2, 9, &mut unused);
        put_bytes(1, &unused, &mut list);
        put_bytes(1, b"4.6.0", &mut entry);
        put_bytes(2, &list, &mut entry);
        put_bytes(2, &entry, &mut out);
        out
    }

    fn diff_chunk(original: &str) -> DiffChunk {
        DiffChunk {
            patch_name: "blob1".to_string(),
            patch_size: 1000,
            patch_offset: 10,
            patch_length: 50,
            original_filename: original.to_string(),
            original_file_length: 3,
            original_md5: md5_hex(b"old"),
        }
    }

    fn diff_file(asset: &Asset, chunks: Vec<(&str, DiffChunk)>) -> DiffFile {
        DiffFile {
            name: asset.name.clone(),
            size: asset.size,
            md5: asset.md5.clone(),
            chunks: chunks.into_iter().map(|(tag, c)| (tag.to_string(), c)).collect(),
        }
    }

    #[test]
    fn a_patch_list_decodes_from_zstd_protobuf() {
        let asset = asset_of("StarRail_Data/a.block", &[b"new!"]);
        let files = vec![
            diff_file(&asset, vec![("4.6.0", diff_chunk("StarRail_Data/old.block")), ("4.5.0", diff_chunk(""))]),
            DiffFile { name: "untouched.dat".to_string(), size: 7, md5: md5_hex(b"x"), chunks: Vec::new() },
        ];
        let raw = encode_diff(&files);
        assert_eq!(parse_diff(&raw).unwrap(), files);
        let packed = zstd::encode_all(&raw[..], 3).unwrap();
        assert_eq!(decode_diff("m", true, &packed).unwrap(), files);
        assert_eq!(decode_diff("m", false, &raw).unwrap(), files);
        assert!(decode_diff("m", true, b"not zstd").is_err());
        assert!(parse_diff(&raw[..raw.len() - 3]).is_err());
    }

    fn patch_category(field: &str, from: &[&str]) -> PatchCategory {
        PatchCategory {
            matching_field: field.to_string(),
            manifest_id: format!("manifest_{field}"),
            manifest_url: format!("https://m.example.com/manifest_{field}"),
            manifest_compressed: true,
            diff_prefix: format!("https://d.example.com/diffs/{field}/"),
            diff_suffix: String::new(),
            from: strings(from),
        }
    }

    #[test]
    fn a_changed_file_is_patched_from_the_old_file_it_names() {
        let renamed = asset_of("StarRail_Data/new.block", &[b"new!"]);
        let same = asset_of("GameAssembly.dll", &[b"code", b"more"]);
        let assets = vec![renamed.clone(), same.clone()];
        let files = vec![
            diff_file(&renamed, vec![("4.6.0", diff_chunk("StarRail_Data/old.block"))]),
            diff_file(
                &same,
                vec![("4.5.0", diff_chunk("GameAssembly.dll")), ("4.6.0", diff_chunk("GameAssembly.dll"))],
            ),
        ];
        let deltas = deltas_from(&assets, &files, "4.6.0", &patch_category("game", &["4.6.0"]));
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].patch, Patch::range("https://d.example.com/diffs/game/blob1", 10, 50));
        assert_eq!(deltas[0].bases, vec![Base::new("StarRail_Data/old.block", 3, Hash::parse(&md5_hex(b"old")))]);
        assert_eq!(deltas[0].outputs, vec![Box::<str>::from("StarRail_Data/new.block")]);
        assert_eq!(&*deltas[1].bases[0].path, "GameAssembly.dll");
        assert_eq!(deltas[1].outputs, vec![Box::<str>::from("GameAssembly.dll")]);
    }

    #[test]
    fn files_without_an_agreeing_old_file_stay_on_chunks() {
        let asset = asset_of("a.blk", &[b"new!"]);
        let category = patch_category("game", &["4.6.0"]);
        let none = |file: DiffFile| deltas_from(std::slice::from_ref(&asset), &[file], "4.6.0", &category).is_empty();
        let named = || diff_file(&asset, vec![("4.6.0", diff_chunk("a.blk"))]);

        assert!(none(diff_file(&asset, vec![("4.6.0", diff_chunk(""))])));
        assert!(none(diff_file(&asset, vec![("4.5.0", diff_chunk("a.blk"))])));
        assert!(none(DiffFile { md5: md5_hex(b"other"), ..named() }));
        assert!(none(DiffFile { size: 5, ..named() }));
        assert!(none(DiffFile { name: "b.blk".to_string(), ..named() }));
        assert!(none(diff_file(
            &asset,
            vec![("4.6.0", DiffChunk { original_md5: String::new(), ..diff_chunk("a.blk") })]
        )));
        assert!(none(diff_file(&asset, vec![("4.6.0", DiffChunk { patch_offset: 990, ..diff_chunk("a.blk") })])));
        assert!(none(diff_file(&asset, vec![("4.6.0", DiffChunk { patch_length: 0, ..diff_chunk("a.blk") })])));
        assert!(!none(named()));
    }

    #[test]
    fn only_installed_categories_with_stats_for_the_version_are_patched() {
        let (game, added, voice, other_voice) =
            (category("game", "c"), category("10126", "c"), category("en-us", "c"), category("ja-jp", "c"));
        let categories = [&game, &added, &voice, &other_voice];
        let build = PatchBuild {
            tag: "4.7.0".to_string(),
            categories: vec![
                patch_category("game", &["4.6.0", "4.5.0"]),
                patch_category("10126", &["4.6.0"]),
                patch_category("en-us", &["4.5.0"]),
                patch_category("ja-jp", &["4.6.0"]),
            ],
        };
        let fields = |picked: Vec<(usize, PatchCategory)>| {
            picked.into_iter().map(|(i, p)| (i, p.matching_field)).collect::<Vec<_>>()
        };
        let recorded = strings(&["game", "en-us"]);
        assert_eq!(fields(patched_categories(&categories, &recorded, &build, "4.6.0")), vec![(0, "game".to_string())]);
        assert_eq!(
            fields(patched_categories(&categories, &recorded, &build, "4.5.0")),
            vec![(0, "game".to_string()), (2, "en-us".to_string())]
        );
        assert_eq!(
            fields(patched_categories(&categories, &[], &build, "4.6.0")),
            vec![(0, "game".to_string()), (1, "10126".to_string()), (3, "ja-jp".to_string())]
        );
        let empty = PatchBuild { tag: String::new(), categories: Vec::new() };
        assert!(patched_categories(&categories, &recorded, &empty, "4.6.0").is_empty());
    }

    #[test]
    fn a_patch_build_lists_its_categories_and_source_versions() {
        let body = serde_json::json!({
            "retcode": 0,
            "data": {
                "tag": "4.7.0",
                "manifests": [
                    {
                        "manifest": { "id": "manifest_a" },
                        "diff_download": { "compression": 1, "url_prefix": "https://d.example.com/diffs/10049", "url_suffix": "" },
                        "manifest_download": { "compression": 1, "url_prefix": "https://m.example.com/manifests/", "url_suffix": "" },
                        "matching_field": "game",
                        "stats": { "4.6.0": { "compressed_size": "10" } }
                    },
                    {
                        "manifest": { "id": "manifest_b" },
                        "diff_download": { "url_prefix": "https://d.example.com/diffs/10050" },
                        "manifest_download": { "compression": 0, "url_prefix": "https://m.example.com/manifests" },
                        "matching_field": "10126",
                        "stats": {}
                    },
                    { "manifest": { "id": "broken" }, "matching_field": "en-us" }
                ]
            }
        });
        let build = parse_patch_build(&body).unwrap();
        assert_eq!(build.tag, "4.7.0");
        assert_eq!(build.categories.len(), 2);
        let game = &build.categories[0];
        assert_eq!(game.manifest_url, "https://m.example.com/manifests/manifest_a");
        assert!(game.manifest_compressed);
        assert_eq!(game.diff_prefix, "https://d.example.com/diffs/10049");
        assert_eq!(game.from, strings(&["4.6.0"]));
        assert!(!build.categories[1].manifest_compressed);
        assert!(build.categories[1].from.is_empty());

        let none = parse_patch_build(&serde_json::json!({ "data": { "tag": "", "manifests": [] } })).unwrap();
        assert!(none.categories.is_empty());
        assert!(parse_patch_build(&serde_json::json!({ "retcode": -1, "message": "nope", "data": null })).is_err());
    }

    #[test]
    fn the_directx_setup_folder_is_never_part_of_a_build() {
        assert!(in_dx_setup("DXSETUP/DXSETUP.exe") && in_dx_setup(r"dxsetup\Apr2005_d3dx9_25_x64.cab"));
        assert!(!in_dx_setup("GenshinImpact_Data/DXSETUP/a.cab") && !in_dx_setup("DXSETUP2/a.cab"));
    }

    #[test]
    fn a_region_reads_its_own_hoyoplay_and_never_falls_back_to_the_global_one() {
        use crate::backend::library::game_profiles::profile;
        let global = profile("genshin");
        let launcher = super::hoyoplay(global, "hypLauncherId", "VYTpXlbWo8");
        assert_eq!(launcher.as_deref(), Some("VYTpXlbWo8"));
        let china = profile("genshin-cn");
        assert_eq!(
            super::hoyoplay(china, "hypApiUrl", "https://global.example").as_deref(),
            Some("https://hyp-api.mihoyo.com/hyp/hyp-connect/api")
        );
        assert_eq!(super::hoyoplay(china, "hypLauncherId", "VYTpXlbWo8").as_deref(), Some("jGHBHlcOq1"));
        let build = super::hoyoplay(china, "buildUrl", BUILD_URL).unwrap();
        assert_eq!(build, "https://downloader-api.mihoyo.com/downloader/sophon_chunk/api/getBuild");
        let unfilled = serde_json::json!({ "id": "test-cn", "overrideFamily": "hoyoplay-cn" });
        assert_eq!(super::hoyoplay(&unfilled, "hypLauncherId", "VYTpXlbWo8"), None);
        assert_eq!(super::hoyoplay(&unfilled, "buildUrl", BUILD_URL), None);
        let sea = profile("hi3-sea");
        assert_eq!(super::hoyoplay(sea, "buildUrl", BUILD_URL).as_deref(), Some(BUILD_URL));
        assert_eq!(super::hoyoplay(sea, "hypLauncherId", "VYTpXlbWo8").as_deref(), Some("VYTpXlbWo8"));
    }

    #[test]
    fn a_shared_biz_finds_a_region_only_by_its_own_game_id() {
        let branch = |id: &str, tag: &str| {
            serde_json::json!({
                "game": { "id": id, "biz": "bh3_global" },
                "main": { "package_id": "p", "password": "w", "tag": tag, "branch": "main" }
            })
        };
        let body = serde_json::json!({
            "data": { "game_branches": [branch("5TIVvvcwtM", "8.4.0"), branch("g0mMIvshDb", "8.4.1")] }
        });
        assert_eq!(parse_branch(&body, "bh3_global", Some("g0mMIvshDb"), BRANCH_MAIN).unwrap().tag, "8.4.1");
        assert!(parse_branch(&body, "bh3_global", Some("uxB4MC7nzC"), BRANCH_MAIN).is_err(), "never the global game");
        assert_eq!(parse_branch(&body, "bh3_global", None, BRANCH_MAIN).unwrap().tag, "8.4.0");
    }
}
