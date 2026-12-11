// ------------ Kuro Games ------------
// Wuthering Waves and Punishing: Gray Raven. Reads Kuro's launcher config (one live channel, or a set of
// resource-quality bundles), fetches the file lists from its CDNs, and tracks which quality is on disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::Sealed;
use peebify_transfer::krdiff::{self, Info, KrFile};
use peebify_transfer::net::url_host;
use peebify_transfer::part::{discard_part, part_path_for};
use serde_json::{json, Value};

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::extract::Extracted;
use crate::backend::downloads::install::{combine_url, file_url, resource_list_preview, Preview};
use crate::backend::downloads::manifest::{
    json_u64, Base, Before, Container, Cx, Delta, Entry, Hash, Leftover, Leftovers, Manifest, OfficialLauncher, Patch,
    PatchFile, PatchJob, Patched, Patcher, Policy, Publisher, Unpacked, Unpacker,
};
use crate::backend::downloads::members;
use crate::backend::downloads::validator::{write_game_config, GAME_CONFIG_FILE};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{json_version, manifest_key, md5_hex, safe_join};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;
use crate::backend::{err_response, ok_with};

const LIVE_CHANNEL: &str = "default";
const PREDOWNLOAD_CHANNEL: &str = "predownload";
pub(super) const PACK_RECORD_DIR: &str = "launcherDownloadConfig";
const RESOURCE_DIR: &str = "Client/Saved/Resources";

// ------------ Publisher ------------
// A quality's packs are one exclusive group: once on disk, files only other qualities use go at their listed size.
// An install fetches the selected quality and patches what Kuro offers; a repair checks the installed one.
#[derive(Default)]
pub(in crate::backend) struct Kuro {
    bundle: Mutex<Option<Bundle>>,
    cleanup: Mutex<Cleanup>,
}

impl Publisher for Kuro {
    // Resolves the manifest for the selected or installed quality, planning patches for an install.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let selected = selected_quality(cx.app, cx.profile);
            let quality = match cx.purpose {
                JobKind::Install => selected.clone(),
                JobKind::Repair | JobKind::Cleanup => {
                    installed_quality(cx.profile, cx.dir, selected.as_deref()).or(selected.clone())
                }
            };
            let (mut manifest, bundle, game_config) = resolve(cx.profile, quality.as_deref()).await?;
            let mut cleanup = Cleanup { others: quality == selected, ..Cleanup::default() };
            if cx.purpose == JobKind::Install {
                let installed = self.installed_version(cx.dir);
                let name = game_profiles::display_name(cx.profile);
                if bundle.is_none() && installed.is_none() {
                    manifest = with_archives(name, &game_config, manifest, cx.dir).await;
                }
                let (cdns, packs) = packs(&game_config, bundle.as_ref(), cx.dir, installed.as_deref());
                let planned = plan(name, &cdns, &packs, &manifest).await;
                (manifest.deltas, manifest.unpatched) = (planned.deltas, planned.unpatched);
                cleanup = Cleanup { others: cleanup.others, ..planned.cleanup };
                note_quality_switch(cx.app, cx.profile, cx.dir);
            }
            *self.bundle.lock() = bundle;
            *self.cleanup.lock() = cleanup;
            Ok(manifest)
        })
    }

    // Builds the manifest of the version the pre-download channel or quality packs offer, with its patches, while open.
    fn predownload<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Option<Manifest>, String>> {
        Box::pin(async move {
            let url = game_profiles::endpoint(cx.profile, "gameConfigUrl").ok_or("no gameConfigUrl for profile")?;
            let game_config = http::with_retry(|| http::get_json(&url), 3, 1000, "Kuro game config").await?;
            if game_config["resourcePacks"].is_object() {
                return quality_predownload(cx, &game_config, self.installed_version(cx.dir)).await;
            }
            let Some(channel) = predownload_channel(&game_config) else {
                return Ok(None);
            };
            let name = game_profiles::display_name(cx.profile);
            let mut manifest = channel_manifest(name, channel, PREDOWNLOAD_CHANNEL).await?;
            let installed = self.installed_version(cx.dir);
            let name_of = PREDOWNLOAD_CHANNEL.to_string();
            let pack = PackOffer { name: name_of, config: &channel["config"], installed };
            manifest.deltas = plan(name, &cdn_urls(channel), &[pack], &manifest).await.deltas;
            Ok(Some(manifest))
        })
    }

    // Fetches Kuro's game config, which carries the latest version.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let url = game_profiles::endpoint(profile, "gameConfigUrl").ok_or("no gameConfigUrl for profile")?;
            log::debug!("Fetching game config from: {url}");
            http::get_json(&url).await
        })
    }

    // Returns the install preview for the chosen quality.
    fn preview<'a>(&'a self, profile: &'a Value, quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile, quality))
    }

    // Checks checksums and keeps records only for an install with no version file yet, such as a Steam copy.
    fn policy(&self, dir: &Path) -> Policy {
        let unrecorded = crate::backend::library::launch::local_game_version_at(dir).is_none();
        Policy { checksums: unrecorded, records: unrecorded, ..Policy::default() }
    }

    // Writes the game config and pack records for the quality just installed.
    fn after_seal<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let bundle = self.bundle.lock().clone();
            write_config(sealed, dir, &manifest.version, app_id(job.profile()).as_deref(), bundle.as_ref())?;
            Ok(true)
        })
    }

    // Names files that patches delete and files only other qualities use, owning the saves resources.
    fn leftovers<'a>(&'a self, cx: &'a Cx<'a>, manifest: &'a Manifest, before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(async move {
            let cleanup = self.cleanup.lock().clone();
            let bundle = self.bundle.lock().clone();
            let name = game_profiles::display_name(cx.profile);
            let mut files = cleanup.deletes;
            if before.record.is_empty() && !cleanup.later.is_empty() {
                files.extend(later_deletes(name, &cleanup.cdns, &cleanup.later).await);
            }
            if let (Some(bundle), true) = (bundle.as_ref(), cleanup.others) {
                files.extend(other_quality_files(name, bundle, &manifest.entries).await);
            }
            Leftovers { files, owned: vec![RESOURCE_DIR.into()], ..Leftovers::default() }
        })
    }

    // Returns the selected resource quality as the install's variant.
    fn variant(&self, app: &App, profile: &Value) -> Option<String> {
        selected_quality(app, profile)
    }

    // Reads the latest version from the live channel, else from the first quality pack.
    fn latest_version(&self, latest: &Value) -> Option<String> {
        latest[LIVE_CHANNEL]
            .get("version")
            .filter(|v| !v.is_null())
            .or_else(|| latest.get("version"))
            .and_then(crate::backend::system::fs_util::json_version)
            .or_else(|| bundle_config_version(latest))
    }

    // Refuses a Steam launch when the quality Steam forces is not on disk, saying how to fix it.
    fn launch_refusal(&self, app: &App, profile: &Value, root: &Path, via_steam: bool) -> Option<String> {
        if !via_steam {
            return None;
        }
        let quality = steam_quality(app, profile)?;
        if qualities_on_disk(profile, root).contains(&quality) {
            return None;
        }
        let (profile_id, display_name) = (game_profiles::profile_id(profile), game_profiles::display_name(profile));
        let label = bundle_name(&quality);
        log::warn!("{profile_id}: Steam starts it at {label} quality, but the {label} files aren't on disk");
        Some(format!(
            "Steam always starts {display_name} at {label} quality, but the {label} files aren't installed. \
             Apply {label} under Resource quality to download them, or turn off Launch through Steam."
        ))
    }

    // Returns the launch arguments for the quality on disk that is closest to the selected one.
    fn launch_args(&self, app: &App, profile: &Value, root: &Path) -> Vec<String> {
        let Some(by_quality) = profile.get("resourceQualityArgs") else {
            return Vec::new();
        };
        let Some(selected) = selected_quality(app, profile) else {
            return Vec::new();
        };
        let choice = launch_quality(profile, root, &selected);
        log::info!(
            "{}: launching at {choice} quality (selected {selected}, on disk {:?})",
            game_profiles::profile_id(profile),
            qualities_on_disk(profile, root)
        );
        by_quality
            .get(&choice)
            .and_then(Value::as_array)
            .map(|args| {
                args.iter()
                    .filter_map(|a| a.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    // Clears the pending quality switch note.
    fn forget_pending(&self, app: &App, profile_id: &str) {
        forget_quality_switch(app, profile_id);
    }

    // Names Kuro Games' launcher, which sits in the folder that holds the game folder.
    fn official_launcher(&self) -> Option<OfficialLauncher> {
        Some(OfficialLauncher { name: "Kuro Games' launcher", process: "launcher.exe", beside_game: true })
    }

    // Tells the engine to keep the local index of installed files for Arknights.
    fn keeps_local_index(&self) -> bool {
        true
    }

    // Raises the frame-rate choice in the game's LocalStorage database where its profile asks for it.
    fn set_frame_rate(&self, profile: &Value, root: &Path) -> Result<(), String> {
        set_frame_rate(profile, root)
    }
}

// ------------ Download Manifest ------------
// The file list, CDN mirrors and version of the live channel or of a quality's packs.

// Fetches the game config and builds the manifest of the live channel or of a quality's packs.
pub(super) async fn resolve(
    profile: &Value,
    quality: Option<&str>,
) -> Result<(Manifest, Option<Bundle>, Value), String> {
    let config_url = game_profiles::endpoint(profile, "gameConfigUrl").ok_or("no gameConfigUrl for profile")?;
    let name = game_profiles::display_name(profile);
    let game_config =
        http::with_retry(|| http::get_json(&config_url), 3, 1000, "Kuro game config").await?;
    if is_bundle_config(&game_config) {
        let quality = quality
            .or_else(|| game_profiles::resource_quality_default(profile))
            .ok_or_else(|| format!("{name}: no resource quality is set for this game."))?;
        let (manifest, bundle) = resolve_bundle(name, &game_config, &bundle_name(quality)).await?;
        return Ok((manifest, bundle, game_config));
    }
    let manifest = channel_manifest(name, live_channel(&game_config)?, LIVE_CHANNEL).await?;
    Ok((manifest, None, game_config))
}

// Builds the manifest of one channel of the game config, failing when it names no CDN or file list.
async fn channel_manifest(name: &str, channel: &Value, label: &str) -> Result<Manifest, String> {
    let cdns = cdn_urls(channel);
    if cdns.is_empty() {
        return Err("game config has no cdnList url".to_string());
    }
    let index_file = channel["config"]["indexFile"].as_str().unwrap_or("");
    if index_file.trim().is_empty() {
        return Err(format!(
            "{name}: the server returned a configuration without a file list."
        ));
    }
    let base_rel = channel["config"]["baseUrl"].as_str().unwrap_or("");

    let (primary, index) = fetch_index(name, &cdns, index_file).await?;
    let entries = listed_entries(name, label, &index, &combine_url(&cdns[primary], base_rel))?;
    let version = channel_version(channel);
    Ok(Manifest { version, entries, mirrors: mirrors_from(&cdns, primary), ..Default::default() })
}

// Returns the pre-download channel of a live-channel game config while it names a version and a file list.
fn predownload_channel(game_config: &Value) -> Option<&Value> {
    if switched_off(game_config) {
        return None;
    }
    let channel = game_config.get(PREDOWNLOAD_CHANNEL).filter(|channel| channel.is_object())?;
    let listed = channel["config"]["indexFile"].as_str().is_some_and(|index| !index.trim().is_empty());
    (listed && !channel_version(channel).is_empty() && !cdn_urls(channel).is_empty()).then_some(channel)
}

// Builds the next version's manifest from the pre-download of the installed quality's packs, with their patches.
async fn quality_predownload(
    cx: &Cx<'_>,
    game_config: &Value,
    installed: Option<String>,
) -> Result<Option<Manifest>, String> {
    let selected = selected_quality(cx.app, cx.profile);
    let Some(quality) = installed_quality(cx.profile, cx.dir, selected.as_deref()).or(selected) else {
        return Ok(None);
    };
    let Some(preload) = quality_preload(game_config, &quality) else {
        return Ok(None);
    };
    let name = game_profiles::display_name(cx.profile);
    let (mut entries, mut seen, mut mirrors) = (Vec::new(), HashSet::new(), Vec::new());
    for pack in &preload.packs {
        let index_file = pack.config["indexFile"].as_str().unwrap_or("").trim();
        let (cdn, index) = fetch_index(name, &preload.cdns, index_file).await?;
        if mirrors.is_empty() {
            mirrors = mirrors_from(&preload.cdns, cdn);
        }
        let base = combine_url(&mirrors[0], pack.config["baseUrl"].as_str().unwrap_or(""));
        let listed = listed_entries(name, &pack.name, &index, &base)?;
        entries.extend(listed.into_iter().filter(|entry| seen.insert(manifest_key(&entry.path))));
    }
    let (version, quality) = (preload.packs[0].version.clone(), bundle_name(&quality));
    log::info!("{name}: {version} is open to pre-download at {quality} quality ({} files).", entries.len());
    let mut manifest = Manifest { version, entries, mirrors, ..Default::default() };
    let offers: Vec<PackOffer> = preload
        .packs
        .iter()
        .map(|pack| PackOffer {
            name: pack.name.clone(),
            config: pack.config,
            installed: pack_version(cx.dir, &pack.name).or_else(|| installed.clone()),
        })
        .collect();
    manifest.deltas = plan(name, &preload.cdns, &offers, &manifest).await.deltas;
    Ok(Some(manifest))
}

// Builds one manifest from all packs of a quality, failing when they use different base folders.
async fn resolve_bundle(
    name: &str,
    game_config: &Value,
    bundle: &str,
) -> Result<(Manifest, Option<Bundle>), String> {
    let packs = bundle_packs(game_config, bundle).map_err(|e| format!("{name}: {e}."))?;
    let cdns = cdn_urls(game_config);
    if cdns.is_empty() {
        return Err("game config has no cdnList url".to_string());
    }

    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut base_rel: Option<&str> = None;
    let mut mirrors: Vec<String> = Vec::new();
    let mut version = String::new();
    for pack_name in &packs {
        let pack = &game_config["resourcePacks"][pack_name];
        let index_file = pack["indexFile"].as_str().unwrap_or("").trim();
        if index_file.is_empty() {
            return Err(format!(
                "{name}: the {pack_name} pack of the {bundle} quality has no file list."
            ));
        }
        let pack_base = pack["baseUrl"].as_str().unwrap_or("");
        match base_rel {
            None => base_rel = Some(pack_base),
            Some(base) if base != pack_base => {
                return Err(format!(
                    "{name}: the {bundle} packs download from different folders, which Peebify can't handle yet."
                ));
            }
            Some(_) => {}
        }
        let (cdn, index) = fetch_index(name, &cdns, index_file).await?;
        if mirrors.is_empty() {
            mirrors = mirrors_from(&cdns, cdn);
        }
        if version.is_empty() {
            version = channel_version(pack);
        }
        for entry in listed_entries(name, pack_name, &index, &combine_url(&mirrors[0], pack_base))? {
            if seen.insert(crate::backend::system::fs_util::manifest_key(&entry.path)) {
                entries.push(entry);
            }
        }
    }
    log::info!(
        "{name}: {bundle} quality is {} ({} files).",
        packs.join(" + "),
        entries.len()
    );
    let bundle = Bundle {
        name: bundle.to_string(),
        other_indexes: other_quality_indexes(game_config, &packs),
        packs,
        cdns,
    };
    Ok((Manifest { version, entries, mirrors, ..Default::default() }, Some(bundle)))
}

// Fetches a file list from the first CDN that answers, without an MD5 check.
async fn fetch_index(
    name: &str,
    cdns: &[String],
    index_file: &str,
) -> Result<(usize, Value), String> {
    fetch_checked_index(name, cdns, index_file, None).await
}

// Fetches a file list from the first CDN that answers, checking its MD5 when one is given.
pub(super) async fn fetch_checked_index(
    name: &str,
    cdns: &[String],
    index_file: &str,
    md5: Option<&str>,
) -> Result<(usize, Value), String> {
    let mut last_error = String::new();
    for (i, cdn_url) in cdns.iter().enumerate() {
        let resource_list_url = combine_url(cdn_url, index_file);
        match http::with_retry(
            || async { read_index(&http::get_text(&resource_list_url).await?, md5, &resource_list_url) },
            3,
            1000,
            "Kuro index",
        )
        .await
        {
            Ok(index) => return Ok((i, index)),
            Err(e) => {
                if i + 1 < cdns.len() {
                    log::warn!(
                        "{name}: the file list from {} failed ({e}), trying the next CDN.",
                        url_host(cdn_url)
                    );
                }
                last_error = e;
            }
        }
    }
    Err(last_error)
}

// Parses a file list, failing when its MD5 does not match the expected one.
pub(super) fn read_index(text: &str, md5: Option<&str>, url: &str) -> Result<Value, String> {
    if let Some(want) = md5.map(str::trim).filter(|want| !want.is_empty()) {
        let got = md5_hex(text.as_bytes());
        if !got.eq_ignore_ascii_case(want) {
            return Err(format!("The file list from {url} has MD5 {got}, not {want}."));
        }
    }
    serde_json::from_str(text).map_err(|e| format!("Invalid JSON from {url}: {e}"))
}

// Returns the CDNs with the one that answered first.
fn mirrors_from(cdns: &[String], primary: usize) -> Vec<String> {
    std::iter::once(primary).chain((0..cdns.len()).filter(|i| *i != primary)).map(|i| cdns[i].clone()).collect()
}

// Returns the channel's unique non-empty CDN URLs in order.
fn cdn_urls(channel: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for url in channel["cdnList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["url"].as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        if !out.iter().any(|seen| seen == url) {
            out.push(url.to_string());
        }
    }
    out
}

// Returns the live channel of the game config, or an error when it is missing.
fn live_channel(game_config: &Value) -> Result<&Value, String> {
    game_config
        .get(LIVE_CHANNEL)
        .filter(|c| !c.is_null())
        .ok_or_else(|| format!("Could not find a '{LIVE_CHANNEL}' configuration."))
}

// Returns a channel or pack version as text, or empty when it has none.
fn channel_version(channel: &Value) -> String {
    channel.get("version").and_then(crate::backend::system::fs_util::json_version).unwrap_or_default()
}

// Returns the file list's entries under either of its two key names, or none.
pub(super) fn index_list(index: &Value) -> &[Value] {
    index
        .get("resource")
        .or_else(|| index.get("resources"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

// Turns a file list into live manifest entries under the given base URL.
fn index_entries(index: &Value, base: &str) -> Vec<Entry> {
    index_list(index).iter().map(|v| Entry::from_json(v, base).live()).collect()
}

// Turns a file list into entries, failing when the pack lists no files.
fn listed_entries(name: &str, pack: &str, index: &Value, base: &str) -> Result<Vec<Entry>, String> {
    let entries = index_entries(index, base);
    if entries.is_empty() {
        return Err(format!("{name}: the server returned an empty file list for the {pack} pack."));
    }
    Ok(entries)
}

// Returns the first positive size among the given config keys.
pub(super) fn config_size_at(config: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| json_u64(config.get(*key)))
        .filter(|n| *n > 0)
}

pub(super) struct Headline {
    pub(super) download_bytes: Option<u64>,
    pub(super) install_bytes: Option<u64>,
    pub(super) version: String,
}

// Reads the download size, install size and version from the game config alone.
pub(super) async fn headline(
    profile: &Value,
    quality: Option<&str>,
) -> Result<Headline, String> {
    let config_url = game_profiles::endpoint(profile, "gameConfigUrl").ok_or("no gameConfigUrl for profile")?;
    let game_config = http::get_json(&config_url).await?;
    if is_bundle_config(&game_config) {
        let bytes = quality
            .or_else(|| game_profiles::resource_quality_default(profile))
            .and_then(|q| bundle_bytes(&game_config, &bundle_name(q)));
        return Ok(Headline {
            download_bytes: bytes.map(|(download, _)| download),
            install_bytes: bytes.map(|(_, install)| install),
            version: bundle_config_version(&game_config).unwrap_or_default(),
        });
    }
    let channel = live_channel(&game_config)?;
    let config = channel.get("config").unwrap_or(&Value::Null);

    Ok(Headline {
        download_bytes: config_size_at(config, &["size", "fullSize"]),
        install_bytes: config_size_at(config, &["unCompressSize", "size", "fullSize"]),
        version: channel_version(channel),
    })
}

// ------------ Archive Install ------------
// A fresh install of a live channel with a zipConfig takes its small files from a few .krzip zips, not a request each.
// Only files the per-file list names at the same size and MD5 come out of them; the rest still download one by one.
const ARCHIVE_EXT: &str = ".krzip";

struct Archives {
    parts: Vec<Entry>,
    held: HashMap<String, Vec<Entry>>,
    rest: Vec<Entry>,
}

// Returns a channel's zipConfig while it names a file list for the same version as the channel.
fn zip_config(channel: &Value) -> Option<&Value> {
    let zip = channel["config"].get("zipConfig").filter(|zip| zip.is_object())?;
    let listed = zip["indexFile"].as_str().is_some_and(|index| !index.trim().is_empty());
    (listed && same_version(&channel_version(zip), &channel_version(channel))).then_some(zip)
}

// Splits the file list into the archives that hold its files, the files each one supplies, and the rest.
fn archives_for(index: &Value, base: &str, entries: &[Entry]) -> Option<Archives> {
    let listed: HashMap<String, &Entry> = entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let offered: HashMap<&str, (u64, Hash)> = index_list(index)
        .iter()
        .filter(|item| item.get("fromFolder").is_none())
        .filter_map(listed_file)
        .filter(|(dest, size, _)| *size > 0 && dest.to_ascii_lowercase().ends_with(ARCHIVE_EXT))
        .filter(|(dest, ..)| !dest.contains(['/', '\\']))
        .map(|(dest, size, hash)| (dest, (size, hash)))
        .collect();
    let (mut parts, mut held, mut taken) = (Vec::new(), HashMap::new(), HashSet::new());
    for info in index["zipInfos"].as_array().into_iter().flatten() {
        let Some((name, (size, hash))) = info["dest"].as_str().and_then(|name| Some((name, *offered.get(name)?))) else {
            continue;
        };
        let files: Vec<Entry> = info["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(listed_file)
            .filter_map(|(dest, size, hash)| {
                listed.get(&manifest_key(dest)).filter(|entry| entry.size == size && entry.hash == hash).copied()
            })
            .filter(|entry| taken.insert(manifest_key(&entry.path)))
            .cloned()
            .collect();
        if !files.is_empty() {
            parts.push(Entry::new(name, size, hash, file_url(base, name)).live());
            held.insert(name.to_string(), files);
        }
    }
    let rest = entries.iter().filter(|entry| !taken.contains(&manifest_key(&entry.path))).cloned().collect();
    (!parts.is_empty()).then_some(Archives { parts, held, rest })
}

// Tells whether archives suit the folder: one is there from an earlier try, or at most half the files they hold are.
fn suits_archives(dir: &Path, archives: &Archives) -> bool {
    let begun = archives.parts.iter().any(|part| {
        safe_join(dir, &part.path).is_ok_and(|path| path.is_file() || part_path_for(&path).is_file())
    });
    let held: Vec<&Entry> = archives.held.values().flatten().collect();
    let present = held.iter().filter(|file| safe_join(dir, &file.path).is_ok_and(|path| path.is_file())).count();
    begun || present * 2 <= held.len()
}

// Takes a fresh install's small files from the archives its zipConfig lists, keeping the file list when it cannot.
async fn with_archives(name: &str, game_config: &Value, manifest: Manifest, dir: &Path) -> Manifest {
    let Some(zip) = live_channel(game_config).ok().and_then(zip_config) else {
        return manifest;
    };
    let (index_file, md5) = (zip["indexFile"].as_str().unwrap_or_default().trim(), zip["indexFileMd5"].as_str());
    let (cdn, index) = match fetch_checked_index(name, &manifest.mirrors, index_file, md5).await {
        Ok(found) => found,
        Err(e) => {
            log::warn!("{name}: the archive list could not be read, so files download one by one: {e}");
            return manifest;
        }
    };
    let base = combine_url(&manifest.mirrors[cdn], zip["baseUrl"].as_str().unwrap_or_default());
    let Some(archives) = archives_for(&index, &base, &manifest.entries) else {
        log::info!("{name}: no archive holds files the file list names, so files download one by one.");
        return manifest;
    };
    let path = dir.to_path_buf();
    let Ok((true, archives)) = host::spawn_blocking(move || (suits_archives(&path, &archives), archives)).await else {
        log::info!("{name}: most archived files are already on disk, so files download one by one.");
        return manifest;
    };
    let bytes: u64 = archives.parts.iter().map(|part| part.size).sum();
    let room: u64 = archives.held.values().flatten().map(|file| file.size).sum();
    let taken: usize = archives.held.values().map(Vec::len).sum();
    log::info!(
        "{name}: {taken} files come from {} archive(s), {:.2} GB; {} files download one by one.",
        archives.parts.len(),
        bytes as f64 / 1e9,
        archives.rest.len()
    );
    let unpack = KrZips { held: archives.held, bytes, done: Arc::default(), report: Mutex::default() };
    let containers = vec![Container { parts: archives.parts, unpack: Some(Arc::new(unpack)), room }];
    Manifest { entries: archives.rest, containers, ..manifest }
}

struct KrZips {
    held: HashMap<String, Vec<Entry>>,
    bytes: u64,
    done: Arc<AtomicU64>,
    report: Mutex<Option<Arc<dyn Fn(f64) + Send + Sync>>>,
}

impl Unpacker for KrZips {
    // Tells whether a file name is one of Kuro's .krzip archives.
    fn is_package(&self, name: &str) -> bool {
        name.to_ascii_lowercase().ends_with(ARCHIVE_EXT)
    }

    // Unpacks the files an archive supplies, removing an archive found damaged so that it downloads again.
    fn unpack<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        archive: &'a Path,
        wanted: Option<&'a HashSet<String>>,
    ) -> BoxFuture<'a, Result<Unpacked, String>> {
        Box::pin(async move {
            let name = archive.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let files: Vec<Entry> = self
                .held
                .get(&name)
                .into_iter()
                .flatten()
                .filter(|file| wanted.is_none_or(|wanted| wanted.contains(&manifest_key(&file.path))))
                .cloned()
                .collect();
            let report = Arc::clone(self.report.lock().get_or_insert_with(|| {
                let count = self.held.values().map(Vec::len).sum();
                let label = format!("Unpacking {}...", game_profiles::display_name(job.profile()));
                job.unpacking(archive, self.bytes, count, label)
            }));
            let start = self.done.load(Ordering::SeqCst);
            let size = std::fs::metadata(archive).map_or(0, |meta| meta.len());
            let (done, total) = (Arc::clone(&self.done), self.bytes.max(1) as f64);
            let (core, from, into, listed) = (Arc::clone(job), archive.to_path_buf(), dir.to_path_buf(), files.clone());
            log::info!("Unpacking {} file(s) from {name}.", files.len());
            let unpacked = host::spawn_blocking(move || {
                let progress = |bytes: u64| {
                    let now = done.fetch_add(bytes, Ordering::SeqCst) + bytes;
                    report((now as f64 / total * 100.0).min(99.0));
                };
                members::unpack_local(&from, &into, &listed, &core.gate, &progress)
            })
            .await
            .map_err(|e| format!("unpack task panicked: {e}"))
            .and_then(|unpacked| unpacked);
            self.done.store(start.saturating_add(size), Ordering::SeqCst);
            if let Err(e) = unpacked {
                if !job.is_cancelled() && members::is_damaged_zip(&e) {
                    let _ = std::fs::remove_file(archive);
                    discard_part(archive);
                    log::warn!("Removed the damaged {name} so the next attempt downloads it again.");
                }
                return Err(job.cancel_aware(e));
            }
            Ok(Unpacked { written: Extracted::files(dir, files.iter().map(|file| &*file.path)), files })
        })
    }
}

// ------------ Resource Quality ------------
// Which quality's packs an install uses, switching between them, and the pack records the official launcher reads.

// Tells whether the game config offers resource-quality bundles.
pub(super) fn is_bundle_config(game_config: &Value) -> bool {
    game_config["bundles"].is_object() && game_config["resourcePacks"].is_object()
}

// Returns the config's bundle name for a quality, its upper-case form.
pub(super) fn bundle_name(quality: &str) -> String {
    quality.to_ascii_uppercase()
}

// Returns the pack names of a quality, failing when it is missing or empty.
fn bundle_packs(game_config: &Value, bundle: &str) -> Result<Vec<String>, String> {
    let packs: Vec<String> = game_config["bundles"][bundle]["resourcePacks"]
        .as_array()
        .ok_or_else(|| format!("the server offers no {bundle} quality"))?
        .iter()
        .filter_map(|p| p.as_str().map(str::to_string))
        .collect();
    if packs.is_empty() {
        return Err(format!("the {bundle} quality lists no resource packs"));
    }
    Ok(packs)
}

// Returns the version of the first quality's first pack, or None when no bundle lists one.
pub(super) fn bundle_config_version(game_config: &Value) -> Option<String> {
    let first_pack = game_config["bundles"]
        .as_object()?
        .values()
        .find_map(|bundle| bundle["resourcePacks"].get(0)?.as_str())?;
    Some(channel_version(&game_config["resourcePacks"][first_pack])).filter(|v| !v.is_empty())
}

// Sums the download and install sizes of a quality's packs, or None when one lacks a size.
pub(super) fn bundle_bytes(game_config: &Value, bundle: &str) -> Option<(u64, u64)> {
    let mut download = 0u64;
    let mut install = 0u64;
    for pack_name in bundle_packs(game_config, bundle).ok()? {
        let pack = &game_config["resourcePacks"][pack_name.as_str()];
        download += config_size_at(pack, &["size"])?;
        install += config_size_at(pack, &["unCompressSize", "size"])?;
    }
    Some((download, install))
}

// Returns the quality whose launch arguments Steam's own launch arguments always include.
fn steam_pinned_quality(profile: &Value) -> Option<String> {
    let fixed: Vec<&str> = profile.get("steamLaunchArgs")?.as_array()?.iter().filter_map(Value::as_str).collect();
    profile["resourceQualityArgs"].as_object()?.iter().find_map(|(quality, args)| {
        let args = args.as_array()?;
        (!args.is_empty() && args.iter().all(|arg| arg.as_str().is_some_and(|arg| fixed.contains(&arg))))
            .then(|| quality.clone())
    })
}

// Returns the quality Steam forces when the game launches through a detected Steam copy.
pub(super) fn steam_quality(app: &App, profile: &Value) -> Option<String> {
    let pinned = steam_pinned_quality(profile)?;
    let config = &app.backend().config;
    let profile_id = game_profiles::profile_id(profile);
    if config.get(&format!("games.{profile_id}.launchViaSteam")) == Value::Bool(false) {
        return None;
    }
    let game_path = config.get(&format!("games.{profile_id}.gamePath"));
    let root = Path::new(game_path.as_str().filter(|p| !p.is_empty())?);
    crate::backend::library::steam::detect(root, profile)?;
    crate::backend::library::steam::steam_exe()?;
    Some(pinned)
}

// Returns the quality Steam forces, else the user's choice when valid, else the default.
pub(super) fn selected_quality(app: &App, profile: &Value) -> Option<String> {
    let default = game_profiles::resource_quality_default(profile)?;
    if let Some(quality) = steam_quality(app, profile) {
        return Some(quality);
    }
    let key = format!("games.{}.resourceQuality", game_profiles::profile_id(profile));
    let chosen = app.backend().config.get(&key);
    Some(match chosen.as_str() {
        Some(q) if profile["resourceQualityArgs"].get(q).is_some() => q.to_string(),
        _ => default.to_string(),
    })
}

// Returns the qualities the game config records as installed, in lower case.
fn recorded_qualities(install_path: &Path) -> Vec<String> {
    std::fs::read_to_string(install_path.join(GAME_CONFIG_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|config| {
            config["bundles"]
                .as_object()
                .map(|bundles| bundles.keys().map(|k| k.to_ascii_lowercase()).collect())
        })
        .unwrap_or_default()
}

// Returns a quality's resource folder from the profile's path template, or None without one.
fn quality_dir(profile: &Value, install_path: &Path, quality: &str) -> Option<PathBuf> {
    let parts = profile.get("resourceQualityDir")?.as_array()?;
    Some(parts.iter().filter_map(Value::as_str).fold(install_path.to_path_buf(), |dir, part| {
        dir.join(part.replace("{QUALITY}", &bundle_name(quality)))
    }))
}

// Tells whether a folder exists and has anything in it.
fn folder_has_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

// Tells whether a folder holds a finished pak file and no partial downloads.
fn folder_is_whole(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut finished = false;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.contains(".part") {
            return false;
        }
        finished |= name.ends_with(".pak");
    }
    finished
}

// Returns the qualities whose resource folders hold a finished download.
fn qualities_in_folders(profile: &Value, install_path: &Path) -> Vec<String> {
    profile["resourceQualityArgs"]
        .as_object()
        .into_iter()
        .flat_map(|qualities| qualities.keys())
        .filter(|q| quality_dir(profile, install_path, q).is_some_and(|dir| folder_is_whole(&dir)))
        .cloned()
        .collect()
}

// Returns the qualities on disk, assuming the default for an install with no recorded quality.
pub(super) fn qualities_on_disk(profile: &Value, install_path: &Path) -> Vec<String> {
    let Some(default) = game_profiles::resource_quality_default(profile) else {
        return Vec::new();
    };
    let recorded: Vec<String> = recorded_qualities(install_path)
        .into_iter()
        .filter(|q| profile["resourceQualityArgs"].get(q).is_some())
        .collect();
    if profile.get("resourceQualityDir").is_some() {
        let backed: Vec<String> = recorded
            .iter()
            .filter(|q| quality_dir(profile, install_path, q).is_some_and(|dir| folder_has_files(&dir)))
            .cloned()
            .collect();
        if !backed.is_empty() {
            return backed;
        }
        let found = qualities_in_folders(profile, install_path);
        if !found.is_empty() {
            return found;
        }
    }
    if recorded.is_empty() && install_path.join(GAME_CONFIG_FILE).is_file() {
        return vec![default.to_string()];
    }
    recorded
}

// Returns the selected quality when it is on disk, else another quality that is.
pub(super) fn launch_quality(profile: &Value, install_path: &Path, selected: &str) -> String {
    installed_quality(profile, install_path, Some(selected)).unwrap_or_else(|| selected.to_string())
}

// Returns the settings key that notes a pending quality switch.
pub(super) fn quality_switch_key(profile_id: &str) -> String {
    format!("games.{profile_id}.qualitySwitch")
}

// Clears a pending quality switch note, doing nothing when there is none.
pub(super) fn forget_quality_switch(app: &App, profile_id: &str) {
    let state = app.backend();
    let key = quality_switch_key(profile_id);
    if state.config.get(&key).is_null() {
        return;
    }
    crate::backend::system::config::set_config_value(app, &key, Value::Null);
    state.config.flush();
}

// Returns the preferred quality if it is on disk, else the first one on disk, or None.
pub(super) fn installed_quality(
    profile: &Value,
    install_path: &Path,
    preferred: Option<&str>,
) -> Option<String> {
    let on_disk = qualities_on_disk(profile, install_path);
    preferred
        .filter(|p| on_disk.iter().any(|q| q == p))
        .map(str::to_string)
        .or_else(|| on_disk.into_iter().next())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Bundle {
    pub(super) name: String,
    pub(super) packs: Vec<String>,
    pub(super) other_indexes: Vec<String>,
    pub(super) cdns: Vec<String>,
}

// Returns the file list names of packs that only other qualities use.
fn other_quality_indexes(game_config: &Value, packs: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for bundle in game_config["bundles"].as_object().into_iter().flat_map(|b| b.values()) {
        for pack in bundle["resourcePacks"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if packs.iter().any(|p| p == pack) {
                continue;
            }
            let index = game_config["resourcePacks"][pack]["indexFile"].as_str().unwrap_or("").trim();
            if !index.is_empty() && !out.iter().any(|seen| seen == index) {
                out.push(index.to_string());
            }
        }
    }
    out
}

// Notes a pending switch when the selected quality is not among the ones on disk.
pub(super) fn note_quality_switch(app: &App, profile: &Value, install_path: &Path) {
    let Some(quality) = selected_quality(app, profile) else {
        return;
    };
    let on_disk = qualities_on_disk(profile, install_path);
    if on_disk.is_empty() || on_disk.contains(&quality) {
        return;
    }
    let profile_id = game_profiles::profile_id(profile);
    log::info!(
        "{profile_id} is switching to {} quality ({} on disk).",
        bundle_name(&quality),
        on_disk.iter().map(|q| bundle_name(q)).collect::<Vec<_>>().join(" + ")
    );
    crate::backend::system::config::set_config_value(app, &quality_switch_key(profile_id), json!(quality));
    app.backend().config.flush();
}

// Names files only other qualities list, leaving a list that cannot be fetched alone.
async fn other_quality_files(name: &str, bundle: &Bundle, kept: &[Entry]) -> Vec<Leftover> {
    let mut theirs: Vec<Entry> = Vec::new();
    for index_file in &bundle.other_indexes {
        match fetch_index(name, &bundle.cdns, index_file).await {
            Ok((_, index)) => theirs.extend(index_entries(&index, "")),
            Err(e) => log::warn!("{name}: could not read {index_file}, so its files stay: {e}"),
        }
    }
    let files = unkept(theirs, kept);
    if !files.is_empty() {
        log::info!("{name}: {} file(s) belong only to qualities other than {}.", files.len(), bundle.name);
    }
    files
}

// Returns the files not in the kept list, once each, sized from their own list.
pub(super) fn unkept(theirs: Vec<Entry>, kept: &[Entry]) -> Vec<Leftover> {
    let mut seen: HashSet<String> = kept.iter().map(|e| manifest_key(&e.path)).collect();
    theirs
        .into_iter()
        .filter(|file| {
            let key = manifest_key(&file.path);
            !key.is_empty() && seen.insert(key)
        })
        .map(|file| Leftover::sized(file.path, file.size))
        .collect()
}

// Writes the game config with its quality bundles and records the installed packs.
fn write_config(
    sealed: &Sealed,
    install_path: &Path,
    version: &str,
    app_id: Option<&str>,
    bundle: Option<&Bundle>,
) -> Result<(), String> {
    let version = version.trim();
    let bundles = match bundle {
        Some(bundle) => Some(json!({
            bundle.name.clone(): { "version": version, "state": "", "resourcePacks": bundle.packs }
        })),
        None => recorded_bundles(install_path, version),
    };
    write_game_config(sealed, install_path, version, app_id, bundles)?;
    if let Some(bundle) = bundle {
        if let Err(e) = write_pack_records(install_path, &bundle.packs, version) {
            log::warn!("Could not record the installed resource packs: {e}");
        }
    }
    Ok(())
}

// Returns the recorded bundles with their version moved to the new one.
fn recorded_bundles(install_path: &Path, version: &str) -> Option<Value> {
    let text = std::fs::read_to_string(install_path.join(GAME_CONFIG_FILE)).ok()?;
    let mut bundles = serde_json::from_str::<Value>(&text).ok()?["bundles"].take();
    for bundle in bundles.as_object_mut()?.values_mut() {
        bundle["version"] = json!(version);
    }
    Some(bundles)
}

// Writes a record for each installed pack and removes records of packs no longer installed.
fn write_pack_records(install_path: &Path, packs: &[String], version: &str) -> Result<(), String> {
    let dir = install_path.join(PACK_RECORD_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for pack in packs {
        let record = json!({ "packName": pack, "version": version });
        crate::backend::system::fs_util::write_atomic(
            &dir.join(format!("{pack}.json")),
            record.to_string().as_bytes(),
        )?;
    }
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let stale = path.extension().is_some_and(|ext| ext == "json")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| !packs.iter().any(|p| p == stem));
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

// Returns the numeric app id from the game config URL, or None when it has none.
pub(super) fn app_id(profile: &Value) -> Option<String> {
    let url = game_profiles::endpoint(profile, "gameConfigUrl")?;
    url.split('/').find_map(|segment| {
        let (id, key) = segment.split_once('_')?;
        (!id.is_empty() && !key.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| id.to_string())
    })
}

// ------------ Install Preview ------------
// The download and install size of the selected quality, and which qualities are on disk.

// Returns the preview from the config's sizes, falling back to the full file list.
pub(super) async fn preview(profile: &Value, quality: Option<&str>) -> Result<Preview, String> {
    let headline = headline(profile, quality).await?;
    if let (Some(download), false) = (headline.download_bytes, headline.version.is_empty()) {
        return Ok(Preview {
            version: headline.version,
            download_bytes: download,
            install_bytes: headline.install_bytes.unwrap_or(download),
            file_count: 0,
            approximate: false,
            parts: Vec::new(),
        });
    }
    Ok(resource_list_preview(resolve(profile, quality).await?.0))
}

// Returns which qualities are on disk, the one Steam forces and, when asked, each quality's sizes.
pub(in crate::backend) async fn get_resource_quality(app: &App, args: &[Value]) -> Result<Value, String> {
    if let Some(refusal) = crate::backend::unknown_game_refusal(args.first().and_then(|v| v.as_str())) {
        return Ok(refusal);
    }
    let game_id = match args.first().and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => app.backend().config.active_game_id(),
    };
    let profile = game_profiles::profile(&game_id);
    let Some(qualities) = profile["resourceQualityArgs"].as_object() else {
        return Ok(ok_with(json!({ "installed": [], "sizes": null, "steamQuality": null })));
    };
    let key = format!("games.{}.gamePath", game_profiles::profile_id(profile));
    let game_path = app.backend().config.get(&key);
    let installed = match game_path.as_str().filter(|p| !p.is_empty()) {
        Some(path) => qualities_on_disk(profile, std::path::Path::new(path)),
        None => Vec::new(),
    };
    let steam = steam_quality(app, profile);

    let with_sizes = args.get(1).and_then(Value::as_bool).unwrap_or(false);
    if !with_sizes {
        return Ok(ok_with(json!({ "installed": installed, "sizes": Value::Null, "steamQuality": steam })));
    }

    let config_url = game_profiles::endpoint(profile, "gameConfigUrl").unwrap_or_default();
    let sizes = match http::get_json(&config_url).await {
        Ok(config) if is_bundle_config(&config) => {
            let mut sizes = serde_json::Map::new();
            for quality in qualities.keys() {
                let bundle = bundle_name(quality);
                if let Some((download, install)) = bundle_bytes(&config, &bundle) {
                    sizes.insert(
                        quality.clone(),
                        json!({ "downloadBytes": download, "installBytes": install }),
                    );
                }
            }
            Value::Object(sizes)
        }
        Ok(_) => Value::Null,
        Err(e) => {
            log::debug!("Resource quality sizes unavailable for {game_id}: {e}");
            Value::Null
        }
    };
    Ok(ok_with(json!({ "installed": installed, "sizes": sizes, "steamQuality": steam })))
}

// ------------ Quality Check ------------
// Compares what is selected with what is on disk and with what a launch would pass the game, counting each quality's
// own files against its file list. It changes nothing: the answer decides whether Apply or a repair is what is needed.

// Returns the packs of a quality that no other quality uses.
fn exclusive_packs(game_config: &Value, bundle: &str) -> Result<Vec<String>, String> {
    let packs = bundle_packs(game_config, bundle)?;
    let others: HashSet<&str> = game_config["bundles"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| name.as_str() != bundle)
        .flat_map(|(_, other)| other["resourcePacks"].as_array().into_iter().flatten().filter_map(Value::as_str))
        .collect();
    Ok(packs.into_iter().filter(|pack| !others.contains(pack.as_str())).collect())
}

// Counts the entries present on disk at their listed size, and the total.
fn count_present(install_path: &Path, entries: &[Entry]) -> (usize, usize) {
    let present = entries
        .iter()
        .filter(|entry| {
            crate::backend::system::fs_util::safe_join(install_path, &entry.path)
                .ok()
                .and_then(|path| std::fs::metadata(path).ok())
                .is_some_and(|meta| meta.is_file() && meta.len() == entry.size)
        })
        .count();
    (present, entries.len())
}

// Reports the selected, on-disk and launch quality with each quality's file counts, changing nothing.
pub(in crate::backend) async fn check_resource_quality(app: &App, args: &[Value]) -> Result<Value, String> {
    if let Some(refusal) = crate::backend::unknown_game_refusal(args.first().and_then(|v| v.as_str())) {
        return Ok(refusal);
    }
    let game_id = match args.first().and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        Some(id) => id.to_string(),
        None => app.backend().config.active_game_id(),
    };
    let profile = game_profiles::profile(&game_id);
    let profile_id = game_profiles::profile_id(profile);
    let name = game_profiles::display_name(profile);
    let (Some(qualities), Some(selected)) =
        (profile["resourceQualityArgs"].as_object(), selected_quality(app, profile))
    else {
        return Ok(err_response(format!("{name} has no resource quality to check.")));
    };
    let game_path = app.backend().config.get(&format!("games.{profile_id}.gamePath"));
    let Some(path) = game_path.as_str().filter(|p| !p.is_empty()).map(PathBuf::from).filter(|p| p.is_dir()) else {
        return Ok(err_response(format!("{name} isn't installed.")));
    };
    let config_url = game_profiles::endpoint(profile, "gameConfigUrl").unwrap_or_default();
    let game_config = match http::with_retry(|| http::get_json(&config_url), 3, 1000, "Kuro game config").await {
        Ok(config) if is_bundle_config(&config) => config,
        Ok(_) => return Ok(err_response(format!("{name}'s server offers no resource qualities."))),
        Err(e) => return Ok(err_response(e)),
    };
    let cdns = cdn_urls(&game_config);
    let on_disk = qualities_on_disk(profile, &path);

    let mut files = serde_json::Map::new();
    for quality in qualities.keys() {
        let there = on_disk.contains(quality)
            || *quality == selected
            || quality_dir(profile, &path, quality).is_some_and(|dir| folder_has_files(&dir));
        if !there {
            continue;
        }
        let Ok(packs) = exclusive_packs(&game_config, &bundle_name(quality)) else {
            continue;
        };
        let mut entries = Vec::new();
        for pack in &packs {
            let index_file = game_config["resourcePacks"][pack.as_str()]["indexFile"].as_str().unwrap_or("").trim();
            if index_file.is_empty() {
                continue;
            }
            match fetch_index(name, &cdns, index_file).await {
                Ok((_, index)) => entries.extend(index_entries(&index, "")),
                Err(e) => return Ok(err_response(e)),
            }
        }
        let dir = path.clone();
        let (present, total) = host::spawn_blocking(move || count_present(&dir, &entries))
            .await
            .unwrap_or((0, 0));
        files.insert(quality.clone(), json!({ "present": present, "total": total }));
    }

    let launch_with = launch_quality(profile, &path, &selected);
    log::info!(
        "{name}: quality check: selected {selected}, on disk {on_disk:?}, launches at {launch_with}, files {}",
        Value::Object(files.clone())
    );
    Ok(ok_with(json!({ "selected": selected, "launchWith": launch_with, "onDisk": on_disk, "files": files })))
}

// ------------ Kuro Local Settings ------------
// What Wuthering Waves keeps in its own folder: the frame-rate choice in its LocalStorage database.

const FRAME_RATE_KEY: &str = "CustomFrameRate";
const FRAME_RATES: [u32; 4] = [30, 45, 60, 120];

// ------------ Frame Rate ------------
// The menu's frame-rate choice is stored as its index in the list the game offers, as text.

// Sets the game's frame-rate choice to the profile's rate, leaving a database the game has not written yet alone.
fn set_frame_rate(profile: &Value, root: &Path) -> Result<(), String> {
    let Some(index) = game_profiles::frame_rate_setting(profile).and_then(frame_rate_index) else {
        return Ok(());
    };
    let database = root.join("Client").join("Saved").join("LocalStorage").join("LocalStorage.db");
    if !database.is_file() {
        return Ok(());
    }
    let failed = |e: rusqlite::Error| format!("Could not update the Wuthering Waves settings database ({e}).");
    let connection = rusqlite::Connection::open(&database).map_err(failed)?;
    connection.busy_timeout(Duration::from_secs(3)).map_err(failed)?;
    let current: Option<String> = connection
        .query_row("SELECT value FROM LocalStorage WHERE key = ?1", [FRAME_RATE_KEY], |row| row.get(0))
        .ok();
    let wanted = index.to_string();
    match current {
        Some(current) if current.trim().parse::<usize>().is_ok_and(|now| now < index) => {
            connection
                .execute("UPDATE LocalStorage SET value = ?1 WHERE key = ?2", [wanted.as_str(), FRAME_RATE_KEY])
                .map_err(failed)?;
            log::info!("[fps] set Wuthering Waves' frame-rate choice to {}", FRAME_RATES[index]);
        }
        _ => {}
    }
    Ok(())
}

// Returns where a frame rate sits in the game's frame-rate list, or nothing when it is not offered.
fn frame_rate_index(fps: u32) -> Option<usize> {
    FRAME_RATES.iter().position(|rate| *rate == fps)
}

// ------------ Kuro Patch Updates ------------
// Updates installed packs with Kuro's krpdiff patches where offered, finds a pre-download among the quality packs, and
// names the files an update leaves behind. Wuthering Waves patches from its last two versions; PGR ships whole files.

const PATCH_EXT: &str = ".krpdiff";

#[derive(Clone, Debug, Default, PartialEq)]
struct Cleanup {
    deletes: Vec<Leftover>,
    later: Vec<Offered>,
    cdns: Vec<String>,
    others: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Offered {
    index_file: String,
    md5: String,
}

struct Planned {
    deltas: Vec<Delta>,
    cleanup: Cleanup,
    unpatched: bool,
}

struct PackOffer<'a> {
    name: String,
    config: &'a Value,
    installed: Option<String>,
}

// ------------ Choosing a Patch ------------
// A pack patches from the version it is at: a patchConfig entry for that version that names the disk space its patch
// needs is a real binary patch, and one without is only the list of whole files that changed since.
#[derive(Debug, PartialEq)]
enum Offer<'a> {
    Patches(&'a Value),
    Files(&'a Value),
    Nothing,
}

// Tells whether two versions match once trailing zero parts are dropped, never for an empty one.
fn same_version(a: &str, b: &str) -> bool {
    let trimmed = |v: &str| {
        let mut parts: Vec<&str> = v.trim().split('.').collect();
        while parts.len() > 1 && parts.last().is_some_and(|p| p.chars().all(|c| c == '0')) {
            parts.pop();
        }
        parts.join(".")
    };
    !a.trim().is_empty() && trimmed(a) == trimmed(b)
}

// Returns the binary patch or changed-file list offered from the installed version, or Nothing.
fn offer<'a>(config: &'a Value, installed: &str) -> Offer<'a> {
    let mut files = None;
    for entry in config["patchConfig"].as_array().into_iter().flatten() {
        let from = entry.get("version").and_then(json_version).unwrap_or_default();
        let indexed = entry["indexFile"].as_str().is_some_and(|index| !index.trim().is_empty());
        if !indexed || !same_version(&from, installed) {
            continue;
        }
        if json_u64(entry["ext"].get("requiredDiskSpace")).is_some_and(|room| room > 0) {
            return Offer::Patches(entry);
        }
        files.get_or_insert(entry);
    }
    files.map_or(Offer::Nothing, Offer::Files)
}

// Reads a pack's installed version from its pack record, or None when missing or for another pack.
fn pack_version(dir: &Path, pack: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(PACK_RECORD_DIR).join(format!("{pack}.json"))).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    let named = record.get("packName").and_then(Value::as_str).is_none_or(|name| name == pack);
    record.get("version").and_then(json_version).filter(|_| named)
}

// Returns the CDNs and each pack to patch with its installed version, for a quality or the live channel.
fn packs<'a>(
    game_config: &'a Value,
    bundle: Option<&Bundle>,
    dir: &Path,
    installed: Option<&str>,
) -> (Vec<String>, Vec<PackOffer<'a>>) {
    match bundle {
        Some(bundle) => {
            let packs = bundle
                .packs
                .iter()
                .map(|pack| PackOffer {
                    name: pack.clone(),
                    config: &game_config["resourcePacks"][pack.as_str()],
                    installed: pack_version(dir, pack),
                })
                .collect();
            (bundle.cdns.clone(), packs)
        }
        None => match live_channel(game_config) {
            Ok(channel) => {
                let pack = PackOffer {
                    name: LIVE_CHANNEL.to_string(),
                    config: &channel["config"],
                    installed: installed.map(str::to_string),
                };
                (cdn_urls(channel), vec![pack])
            }
            Err(_) => (Vec::new(), Vec::new()),
        },
    }
}

// ------------ Pre-download ------------
// A quality-pack config publishes the next version early in one of three places: a predownload object with its own
// packs, a predownload object that is one whole config, or a predownload object inside each pack.
struct PreloadPack<'a> {
    name: String,
    config: &'a Value,
    version: String,
}

struct Preload<'a> {
    cdns: Vec<String>,
    packs: Vec<PreloadPack<'a>>,
}

// Returns a pre-download pack while it names a file list and a version, its own or the one beside it.
fn preload_pack<'a>(name: &str, config: &'a Value, beside: Option<&Value>) -> Option<PreloadPack<'a>> {
    let listed = config["indexFile"].as_str().is_some_and(|index| !index.trim().is_empty());
    let named = |version: Option<&Value>| version.and_then(json_version).filter(|version| !version.trim().is_empty());
    let version = named(config.get("version")).or_else(|| named(beside))?;
    listed.then(|| PreloadPack { name: name.to_string(), config, version })
}

// Returns the pack names of a quality: its bundle's packs, else the pack named after the quality itself.
fn quality_pack_names(game_config: &Value, quality: &str) -> Vec<String> {
    bundle_packs(game_config, &bundle_name(quality)).unwrap_or_else(|_| {
        let own = quality.to_ascii_lowercase();
        game_config["resourcePacks"].get(&own).map(|_| vec![own]).unwrap_or_default()
    })
}

// Tells whether the config turns its pre-download off, which only a switch set to zero does.
fn switched_off(game_config: &Value) -> bool {
    [&game_config["config"]["predownloadSwitch"], &game_config["predownloadSwitch"]]
        .iter()
        .any(|switch| switch.as_u64() == Some(0) || switch.as_str().is_some_and(|text| text.trim() == "0"))
}

// Returns the pre-download a quality-pack config offers for a quality's packs, or nothing while none is open.
fn quality_preload<'a>(game_config: &'a Value, quality: &str) -> Option<Preload<'a>> {
    if switched_off(game_config) {
        return None;
    }
    let key = PREDOWNLOAD_CHANNEL;
    let top = game_config.get(key).filter(|preload| preload.is_object());
    let packs: Vec<PreloadPack> = match top {
        Some(top) if top["resourcePacks"].is_object() => {
            let source = if top["bundles"].is_object() { top } else { game_config };
            let names = quality_pack_names(source, quality);
            names.iter().filter_map(|name| preload_pack(name, &top["resourcePacks"][name.as_str()], None)).collect()
        }
        Some(top) => {
            let config = if top["config"].is_object() { &top["config"] } else { top };
            preload_pack(key, config, top.get("version")).into_iter().collect()
        }
        None => quality_pack_names(game_config, quality)
            .iter()
            .filter_map(|name| preload_pack(name, &game_config["resourcePacks"][name.as_str()][key], None))
            .collect(),
    };
    let cdns = top.map(cdn_urls).filter(|cdns| !cdns.is_empty()).unwrap_or_else(|| cdn_urls(game_config));
    (!packs.is_empty() && !cdns.is_empty()).then_some(Preload { cdns, packs })
}

// ------------ Planning ------------
// Each group of a patch index becomes one delta when the full file list agrees with every file it writes; anything
// else stays a whole-file download. A failed fetch only costs the patches.

// Plans the patches each outdated pack offers and what they delete, downloading whole files otherwise.
async fn plan(name: &str, cdns: &[String], packs: &[PackOffer<'_>], manifest: &Manifest) -> Planned {
    let cleanup = Cleanup { cdns: cdns.to_vec(), ..Cleanup::default() };
    let mut planned = Planned { deltas: Vec::new(), cleanup, unpatched: false };
    for pack in packs {
        let Some(installed) = pack.installed.as_deref() else {
            continue;
        };
        if same_version(installed, &manifest.version) {
            continue;
        }
        let entry = match offer(pack.config, installed) {
            Offer::Patches(entry) => entry,
            Offer::Files(entry) => {
                let index_file = entry["indexFile"].as_str().unwrap_or_default().trim().to_string();
                let md5 = entry["indexFileMd5"].as_str().unwrap_or_default().to_string();
                planned.cleanup.later.push(Offered { index_file, md5 });
                log::info!("{name}: the {} pack has no patch from {installed}, so it downloads whole files.", pack.name);
                continue;
            }
            Offer::Nothing => {
                log::info!("{name}: the {} pack offers nothing from {installed}, so it downloads whole files.", pack.name);
                planned.unpatched |= pack.config["patchConfig"].as_array().is_some_and(|offered| !offered.is_empty());
                continue;
            }
        };
        let index_file = entry["indexFile"].as_str().unwrap_or_default().trim();
        let md5 = entry["indexFileMd5"].as_str();
        let (cdn, index) = match fetch_checked_index(name, cdns, index_file, md5).await {
            Ok(found) => found,
            Err(e) => {
                log::warn!("{name}: the {} patch list from {installed} could not be read, so it downloads whole files: {e}", pack.name);
                continue;
            }
        };
        let base = combine_url(&cdns[cdn], entry["baseUrl"].as_str().unwrap_or_default());
        let (deltas, refused) = group_deltas(&index, &base, &manifest.entries);
        let bytes: u64 = deltas.iter().map(|delta| delta.patch.size).sum();
        log::info!(
            "{name}: the {} pack patches from {installed} with {} patch(es), {:.2} GB{}.",
            pack.name,
            deltas.len(),
            bytes as f64 / 1e9,
            if refused > 0 { format!("; {refused} group(s) download whole files") } else { String::new() }
        );
        planned.deltas.extend(deltas);
        planned.cleanup.deletes.extend(delete_leftovers(&index));
    }
    planned
}

// Returns a listed file's MD5, or None when it is missing or not an MD5.
fn md5_of(value: &Value) -> Option<Hash> {
    Some(Hash::parse(value["md5"].as_str()?)).filter(|hash| matches!(hash, Hash::Md5(_)))
}

// Returns a listed file's path, size and MD5, or None when any is missing.
fn listed_file(value: &Value) -> Option<(&str, u64, Hash)> {
    let dest = value["dest"].as_str().filter(|dest| !manifest_key(dest).is_empty())?;
    Some((dest, json_u64(value.get("size"))?, md5_of(value)?))
}

// Returns one side of a patch group's files, or None when empty, malformed or repeating a path.
fn group_files(group: &Value, side: &str) -> Option<Vec<(Box<str>, u64, Hash)>> {
    let list = group[side].as_array().filter(|list| !list.is_empty())?;
    let mut seen = HashSet::new();
    list.iter()
        .map(|file| listed_file(file).filter(|(dest, ..)| seen.insert(manifest_key(dest))).map(|(d, s, h)| (d.into(), s, h)))
        .collect()
}

// Builds a delta per group that agrees with the file list and reads no other group's output.
fn group_deltas(index: &Value, base: &str, entries: &[Entry]) -> (Vec<Delta>, usize) {
    let listed: HashMap<String, &Entry> = entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let patches: HashMap<&str, (u64, Hash)> = index_list(index)
        .iter()
        .filter(|resource| resource.get("fromFolder").is_none())
        .filter_map(listed_file)
        .filter(|(dest, size, _)| dest.ends_with(PATCH_EXT) && *size > 0)
        .map(|(dest, size, hash)| (dest, (size, hash)))
        .collect();
    let groups = index["groupInfos"].as_array().map_or(&[][..], Vec::as_slice);
    let mut built: Vec<(Vec<String>, Delta)> = Vec::new();
    for group in groups {
        let patch = group["dest"].as_str().and_then(|dest| Some((dest, *patches.get(dest)?)));
        let (Some((dest, (size, hash))), Some(srcs), Some(dsts)) = (patch, group_files(group, "srcFiles"), group_files(group, "dstFiles")) else {
            continue;
        };
        let agrees = dsts.iter().all(|(path, size, hash)| {
            listed.get(&manifest_key(path)).is_some_and(|entry| entry.size == *size && entry.hash == *hash)
        });
        if !agrees {
            continue;
        }
        let keys = dsts.iter().map(|(path, ..)| manifest_key(path)).collect();
        let bases = srcs.into_iter().map(|(path, size, hash)| Base::new(path, size, hash)).collect();
        let outputs = dsts.into_iter().map(|(path, ..)| path).collect();
        let patch = Patch::whole(file_url(base, dest), size, hash);
        built.push((keys, Delta::new(patch, bases, outputs, Arc::new(KrPatch))));
    }
    let writers: HashMap<&str, usize> =
        built.iter().enumerate().flat_map(|(i, (keys, _))| keys.iter().map(move |key| (key.as_str(), i))).collect();
    let independent: Vec<bool> = built
        .iter()
        .enumerate()
        .map(|(i, (_, delta))| delta.bases.iter().all(|b| writers.get(manifest_key(&b.path).as_str()).is_none_or(|w| *w == i)))
        .collect();
    let deltas: Vec<Delta> = built.into_iter().zip(independent).filter(|(_, ok)| *ok).map(|((_, delta), _)| delta).collect();
    let refused = groups.len() - deltas.len();
    (deltas, refused)
}

// ------------ Left Behind ------------
// An update's patch list names the old paths it moved away from; a file-level list is read only when no install record
// can name the dropped files instead.

// Names the files a patch list deletes, sized from its old files where known.
fn delete_leftovers(index: &Value) -> Vec<Leftover> {
    let groups = index["groupInfos"].as_array().into_iter().flatten();
    let sizes: HashMap<String, u64> = groups
        .flat_map(|group| group["srcFiles"].as_array().into_iter().flatten())
        .filter_map(|file| Some((manifest_key(file["dest"].as_str()?), json_u64(file.get("size"))?)))
        .collect();
    let mut seen = HashSet::new();
    index["deleteFiles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file.as_str().or_else(|| file["dest"].as_str()))
        .filter(|path| {
            let key = manifest_key(path);
            !key.is_empty() && seen.insert(key)
        })
        .map(|path| match sizes.get(&manifest_key(path)) {
            Some(size) => Leftover::sized(path, *size),
            None => Leftover::new(path),
        })
        .collect()
}

// Fetches the changed-file lists of packs without patches and names the files they delete.
async fn later_deletes(name: &str, cdns: &[String], later: &[Offered]) -> Vec<Leftover> {
    let mut files = Vec::new();
    for offered in later {
        match fetch_checked_index(name, cdns, &offered.index_file, Some(&offered.md5)).await {
            Ok((_, index)) => files.extend(delete_leftovers(&index)),
            Err(e) => log::warn!("{name}: could not read the list of files the update drops: {e}"),
        }
    }
    files
}

// ------------ Applying ------------
// A krpdiff joins its old files and its new files in its own order. The patch's lists are matched by name and size to
// the files the engine checked, so a patch that is not the one the file list describes is refused before it writes.
struct KrPatch;

#[derive(Debug)]
struct Arranged {
    bases: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
    order: Vec<usize>,
}

impl Arranged {
    // Places the patch's output MD5s in the order the engine's outputs are listed.
    fn hashes(&self, md5s: &[String]) -> Vec<Option<Hash>> {
        let mut hashes = vec![None; self.order.len()];
        for (at, md5) in self.order.iter().zip(md5s) {
            hashes[*at] = Some(Hash::parse(md5));
        }
        hashes
    }
}

// Matches the patch's files to the engine's by path and size, failing on any mismatch.
fn match_files(side: &str, listed: &[KrFile], files: &[PatchFile]) -> Result<Vec<usize>, String> {
    if listed.len() != files.len() {
        return Err(format!("the patch has {} {side} file(s) but the file list names {}", listed.len(), files.len()));
    }
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        if by_key.insert(manifest_key(&file.rel), i).is_some() {
            return Err(format!("the file list names {} twice", file.rel));
        }
    }
    listed
        .iter()
        .map(|kr| {
            let at = by_key
                .remove(&manifest_key(&kr.path))
                .ok_or_else(|| format!("the patch's {side} file {} is not in the file list", kr.path))?;
            if files[at].size != kr.size {
                return Err(format!("the patch's {side} file {} is {} bytes, not {}", kr.path, kr.size, files[at].size));
            }
            Ok(at)
        })
        .collect()
}

// Orders the old and new files the way the patch expects, refusing a patch that does not fit.
fn arrange(info: &Info, bases: &[PatchFile], outputs: &[PatchFile]) -> Result<Arranged, String> {
    let old = match_files("old", &info.old, bases)?;
    let new = match_files("new", &info.new, outputs)?;
    Ok(Arranged {
        bases: old.iter().map(|at| bases[*at].path.clone()).collect(),
        outputs: new.iter().map(|at| outputs[*at].path.clone()).collect(),
        order: new,
    })
}

impl Patcher for KrPatch {
    // Applies the krpdiff off the async runtime and returns the MD5 of each file it wrote.
    fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>> {
        Box::pin(async move {
            let job = job.clone();
            host::spawn_blocking(move || {
                let info = krdiff::inspect(&job.patch).map_err(|e| e.to_string())?;
                let arranged = arrange(&info, &job.bases, &job.outputs)?;
                let applied = krdiff::apply(&job.patch, &arranged.bases, &arranged.outputs, &job).map_err(|e| e.to_string())?;
                let md5s: Vec<String> = applied.outputs.into_iter().map(|output| output.md5).collect();
                Ok(Patched::hashed(arranged.hashes(&md5s)))
            })
            .await
            .map_err(|e| format!("patch task failed: {e}"))?
        })
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Kuro Local Settings Tests ------------
    // The frame-rate index.

    #[test]
    fn only_an_offered_frame_rate_has_an_index() {
        assert_eq!(frame_rate_index(120), Some(3));
        assert_eq!(frame_rate_index(60), Some(2));
        assert_eq!(frame_rate_index(144), None);
    }
}

#[cfg(test)]
mod kuro_tests {
    use peebify_transfer::Sealed;
    use peebify_transfer::krdiff::{Info, KrFile};

    use crate::backend::downloads::engine::{required_free_bytes, HEADROOM_INSTALL};
    use crate::backend::downloads::manifest::{Base, Hash, Patch, PatchFile};
    use crate::backend::downloads::validator::update_game_config_file;
    use crate::backend::system::fs_util::TempDir;

    use super::{arrange, delete_leftovers, group_deltas, offer, pack_version, same_version, Offer, *};

    // ------------ Kuro Tests ------------
    // Config parsing, quality bundles, the records a bundle install leaves for the official launcher, patch planning
    // and the files an update leaves behind.

    #[test]
    fn kuro_indexes_are_read_under_either_key() {
        let entry = json!({ "dest": "a.pak", "size": 4, "md5": "x" });

        let either = index_entries(&json!({ "resources": [entry] }), "https://cdn.example/zip/");
        assert_eq!(index_entries(&json!({ "resource": [entry] }), "").len(), 1);
        assert_eq!(either.len(), 1);
        assert_eq!(either[0].url(), "https://cdn.example/zip/a.pak");
        assert!(either[0].live, "a Kuro file replaces one the game runs from");
        assert!(index_entries(&json!({ "resource": [] }), "").is_empty());
        assert!(index_entries(&json!({}), "").is_empty());
    }

    #[test]
    fn a_quality_switch_finds_the_packs_only_other_qualities_use() {
        let config = json!({
            "bundles": {
                "SD": { "resourcePacks": ["common", "sd"] },
                "HD": { "resourcePacks": ["common", "hd"] },
                "UHD": { "resourcePacks": ["common", "uhd"] }
            },
            "resourcePacks": {
                "common": { "indexFile": "common.json" },
                "sd": { "indexFile": "sd.json" },
                "hd": { "indexFile": "hd.json" },
                "uhd": { "indexFile": " " }
            }
        });
        let uhd = vec!["common".to_string(), "uhd".to_string()];
        assert_eq!(other_quality_indexes(&config, &uhd), vec!["sd.json", "hd.json"]);
    }

    #[test]
    fn an_update_names_the_files_only_other_qualities_use() {
        let kept = index_entries(
            &json!({ "resource": [{ "dest": "Client/Content/Paks/shared.pak", "size": 6, "md5": MD5_A }] }),
            "",
        );
        let theirs = index_entries(
            &json!({ "resource": [
                { "dest": "Client/Content/SD/a-SD.pak", "size": 11, "md5": MD5_A },
                { "dest": "Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/b-HD.pak", "size": "22", "md5": MD5_B },
                { "dest": "client\\content\\paks\\SHARED.pak", "size": 6, "md5": MD5_A },
                { "dest": "Client/Content/SD/a-SD.pak", "size": 11, "md5": MD5_A },
                { "dest": "", "size": 1, "md5": MD5_A },
            ] }),
            "",
        );
        assert_eq!(
            unkept(theirs, &kept),
            vec![
                Leftover::sized("Client/Content/SD/a-SD.pak", 11),
                Leftover::sized("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/b-HD.pak", 22),
            ],
            "each at the size its own list gives; a file the new build keeps, a repeat and an empty path are not named"
        );
    }

    #[test]
    fn a_pack_whose_file_list_is_empty_fails_the_job_instead_of_dropping_its_files() {
        let listed = json!({ "resource": [{ "dest": "Client/a.pak", "size": 4, "md5": MD5_A }] });
        assert_eq!(listed_entries("Game", "hd", &listed, "https://a.example.com/zip").unwrap().len(), 1);
        for broken in [json!({}), json!({ "resource": [] }), json!({ "code": 404, "msg": "not found" })] {
            let refused = listed_entries("Game", "hd", &broken, "https://a.example.com/zip").unwrap_err();
            assert!(refused.contains("hd"), "{refused}");
        }
    }

    #[test]
    fn every_cdn_serves_the_patches_as_well_as_the_files() {
        use crate::backend::downloads::engine::{mirror_covers, mirror_rebase};
        let cdns = vec!["https://a.example.com/".to_string(), "https://b.example.com/".to_string()];
        let mirrors = mirrors_from(&cdns, 1);
        assert_eq!(mirrors, ["https://b.example.com/", "https://a.example.com/"], "the CDN that answered comes first");
        let file = combine_url(&combine_url(&mirrors[0], "launcher/game/G153/zip"), "Client/a.pak");
        let patch = combine_url(
            &combine_url(&cdns[1], "launcher/game/G153/uhd/3.7.2/resources"),
            "3.7.2_3.8.0_group_3.krpdiff",
        );
        for url in [&file, &patch] {
            assert!(mirror_covers(url, &mirrors), "{url}");
            let moved = mirror_rebase(url, &mirrors, &mirrors[1]).unwrap();
            assert_eq!(moved, url.replace("https://b.example.com", "https://a.example.com"));
        }
    }

    #[test]
    fn each_kuro_game_records_its_own_app_id() {
        let wuwa = json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/G153/50004_obOH/index.json" });
        let pgr = json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/G143/50015_LWdk/index.json" });
        assert_eq!(app_id(&wuwa).as_deref(), Some("50004"));
        assert_eq!(app_id(&pgr).as_deref(), Some("50015"));
        assert_eq!(app_id(&json!({ "installMode": "gf2" })), None);
        assert_eq!(app_id(&json!({ "gameConfigUrl": "https://x.example.com/a/index.json" })), None);
        let bundled =
            json!({ "gameConfigUrl": "https://cdn.example.com/launcher/game/50004_P7xc/G153/official/index.json" });
        assert_eq!(app_id(&bundled).as_deref(), Some("50004"));
        assert_eq!(app_id(game_profiles::profile("wuwa-cn")).as_deref(), Some("10003"));
        assert_eq!(app_id(game_profiles::profile("pgr-cn")).as_deref(), Some("10012"));

        let dir = TempDir::new("game-config");
        write_config(&Sealed::nothing_written(), dir.path(), " 2.4.0 ", app_id(&pgr).as_deref(), None).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
                .unwrap();
        assert_eq!(written["version"], json!("2.4.0"));
        assert_eq!(written["appId"], json!("50015"));
        update_game_config_file(&Sealed::nothing_written(), dir.path(), "3.0").unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
                .unwrap();
        assert_eq!(written["version"], json!("3.0"));
        assert!(written.get("appId").is_none());
        assert!(!dir.path().join(format!("{GAME_CONFIG_FILE}.tmp")).exists());
    }

    fn bundle_config() -> Value {
        let pack = |name: &str, size: u64| {
            json!({
                "version": "3.7.0",
                "indexFile": format!("launcher/game/G153/50004/3.7.0/abc/{name}/indexFile.json"),
                "baseUrl": "launcher/game/G153/50004/3.7.0/abc/zip/",
                "size": size,
                "unCompressSize": size,
            })
        };
        json!({
            "cdnList": [{ "url": "https://cdn.example.com/" }],
            "resourcePacks": {
                "common": pack("common", 40), "sd": pack("sd", 22), "hd": pack("hd", 46), "uhd": pack("uhd", 66)
            },
            "bundles": {
                "SD": { "resourcePacks": ["common", "sd"] },
                "HD": { "resourcePacks": ["common", "hd"] },
                "UHD": { "resourcePacks": ["common", "uhd"] }
            }
        })
    }

    #[test]
    fn a_bundle_config_resolves_each_quality_to_its_packs() {
        let config = bundle_config();
        assert!(is_bundle_config(&config));
        assert!(!is_bundle_config(&json!({ "default": { "version": "3.7.0" } })));
        assert_eq!(bundle_packs(&config, &bundle_name("uhd")).unwrap(), ["common", "uhd"]);
        assert!(bundle_packs(&config, "8K").is_err());
        assert_eq!(bundle_config_version(&config).as_deref(), Some("3.7.0"));
        assert_eq!(bundle_bytes(&config, "SD"), Some((62, 62)));
        assert_eq!(bundle_bytes(&config, "UHD"), Some((106, 106)));
    }

    #[test]
    fn a_bundle_install_is_recorded_the_way_the_official_launcher_reads_it() {
        let dir = TempDir::new("bundle-config");
        let records = dir.path().join(PACK_RECORD_DIR);
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(records.join("hd.json"), "{}").unwrap();

        let sd = Bundle {
            name: "SD".into(),
            packs: vec!["common".into(), "sd".into()],
            ..Bundle::default()
        };
        write_config(&Sealed::nothing_written(), dir.path(), "3.7.0", Some("50004"), Some(&sd)).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
                .unwrap();
        assert_eq!(written["appId"], json!("50004"));
        assert_eq!(written["bundles"]["SD"]["resourcePacks"], json!(["common", "sd"]));
        assert!(written.get("reUseVersion").is_none());
        assert!(records.join("common.json").is_file());
        assert!(records.join("sd.json").is_file());
        assert!(!records.join("hd.json").exists());

        write_config(&Sealed::nothing_written(), dir.path(), "3.8.0", None, None).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(GAME_CONFIG_FILE)).unwrap())
                .unwrap();
        assert_eq!(written["version"], json!("3.8.0"));
        assert_eq!(written["bundles"]["SD"]["version"], json!("3.8.0"));
    }

    #[test]
    fn the_installed_quality_comes_from_the_recorded_bundles() {
        let wuwa = game_profiles::profile("wuwa");
        let dir = TempDir::new("installed-quality");
        assert!(qualities_on_disk(wuwa, dir.path()).is_empty());
        assert_eq!(installed_quality(wuwa, dir.path(), Some("sd")), None);

        std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.6.1"}"#).unwrap();
        assert_eq!(qualities_on_disk(wuwa, dir.path()), ["hd"]);

        std::fs::write(
            dir.path().join(GAME_CONFIG_FILE),
            r#"{"version":"3.7.0","bundles":{"HD":{},"UHD":{}}}"#,
        )
        .unwrap();
        assert_eq!(installed_quality(wuwa, dir.path(), Some("uhd")).as_deref(), Some("uhd"));
        assert_eq!(installed_quality(wuwa, dir.path(), Some("sd")).as_deref(), Some("hd"));
        assert!(qualities_on_disk(game_profiles::profile("pgr"), dir.path()).is_empty());
    }

    #[test]
    fn steam_pins_the_quality_its_launch_entry_passes() {
        assert_eq!(steam_pinned_quality(game_profiles::profile("wuwa")), None);
        let pinned = json!({ "steamLaunchArgs": ["-krqlv=hd"], "resourceQualityArgs": { "hd": ["-krqlv=hd"] } });
        assert_eq!(steam_pinned_quality(&pinned).as_deref(), Some("hd"));
        assert_eq!(steam_pinned_quality(game_profiles::profile("pgr")), None);
        let unpinned = json!({ "steamLaunchArgs": ["-dx12"], "resourceQualityArgs": { "hd": ["-krqlv=hd"] } });
        assert_eq!(steam_pinned_quality(&unpinned), None);
    }

    fn quality_folder(root: &Path, quality: &str, files: &[&str]) {
        let dir = root.join("Client/Content").join(quality);
        std::fs::create_dir_all(&dir).unwrap();
        for file in files {
            std::fs::write(dir.join(file), b"x").unwrap();
        }
    }

    #[test]
    fn a_copy_nothing_recorded_is_read_from_its_quality_folders() {
        let wuwa = game_profiles::profile("wuwa");
        let dir = TempDir::new("steam-copy");
        quality_folder(dir.path(), "UHD", &["pakchunk1-UHD-WindowsNoEditor.pak", "pakchunk1-UHD-WindowsNoEditor.sig"]);
        quality_folder(
            dir.path(),
            "HD",
            &["pakchunk1-HD-WindowsNoEditor.pak", "pakchunk2-HD-WindowsNoEditor.pak.part"],
        );
        quality_folder(dir.path(), "SD", &[]);
        assert_eq!(
            qualities_on_disk(wuwa, dir.path()),
            ["uhd"],
            "an unfinished download or an empty folder is not a quality"
        );
        assert_eq!(
            launch_quality(wuwa, dir.path(), "hd"),
            "uhd",
            "the quality that is there beats the one that is selected"
        );
        assert_eq!(launch_quality(wuwa, dir.path(), "uhd"), "uhd");
    }

    #[test]
    fn a_record_for_a_quality_that_is_not_on_disk_is_not_believed() {
        let wuwa = game_profiles::profile("wuwa");
        let dir = TempDir::new("wrong-record");
        std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"UHD":{}}}"#).unwrap();
        quality_folder(dir.path(), "HD", &["pakchunk1-HD-WindowsNoEditor.pak"]);
        assert_eq!(qualities_on_disk(wuwa, dir.path()), ["hd"]);
        assert_eq!(launch_quality(wuwa, dir.path(), "uhd"), "hd", "the game is launched at what it has");

        let empty = TempDir::new("record-only");
        std::fs::write(empty.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"UHD":{}}}"#).unwrap();
        assert_eq!(
            qualities_on_disk(wuwa, empty.path()),
            ["uhd"],
            "folders that say nothing leave the record standing"
        );
    }

    #[test]
    fn a_recorded_quality_wins_over_a_half_finished_switch() {
        let wuwa = game_profiles::profile("wuwa");
        let dir = TempDir::new("half-switch");
        std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.1","bundles":{"HD":{}}}"#).unwrap();
        quality_folder(dir.path(), "HD", &["pakchunk1-HD-WindowsNoEditor.pak"]);
        quality_folder(dir.path(), "UHD", &["pakchunk1-UHD-WindowsNoEditor.pak"]);
        assert_eq!(
            qualities_on_disk(wuwa, dir.path()),
            ["hd"],
            "UHD is not recorded, so its files are not yet the install"
        );
    }

    #[test]
    fn a_quality_is_checked_against_the_packs_only_it_uses() {
        let config = bundle_config();
        assert_eq!(exclusive_packs(&config, "UHD").unwrap(), ["uhd"]);
        assert_eq!(exclusive_packs(&config, "SD").unwrap(), ["sd"]);
        assert!(exclusive_packs(&config, "8K").is_err());

        let dir = TempDir::new("count-present");
        std::fs::create_dir_all(dir.path().join("Client/Content/UHD")).unwrap();
        std::fs::write(dir.path().join("Client/Content/UHD/a.pak"), b"1234").unwrap();
        std::fs::write(dir.path().join("Client/Content/UHD/b.pak"), b"12").unwrap();
        let entries = index_entries(
            &json!({ "resource": [
                { "dest": "Client/Content/UHD/a.pak", "size": 4, "md5": "x" },
                { "dest": "Client/Content/UHD/b.pak", "size": 9, "md5": "x" },
                { "dest": "Client/Content/UHD/c.pak", "size": 1, "md5": "x" }
            ]}),
            "",
        );
        assert_eq!(
            count_present(dir.path(), &entries),
            (1, 3),
            "a file of the wrong size or a missing one is not in place"
        );
    }

    #[test]
    fn an_install_with_no_version_file_is_checked_by_checksum_and_recorded() {
        let dir = TempDir::new("kuro-policy");
        let policy = Kuro::default().policy(dir.path());
        assert!(policy.checksums && policy.records, "a Steam copy learns its version from its first repair");
        std::fs::write(dir.path().join(GAME_CONFIG_FILE), r#"{"version":"3.7.0"}"#).unwrap();
        let policy = Kuro::default().policy(dir.path());
        assert!(!policy.checksums && !policy.records && !policy.latest);
    }

    #[test]
    fn the_latest_version_is_the_live_channels_then_the_feeds_then_the_bundles() {
        let kuro = Kuro::default();
        assert_eq!(
            kuro.latest_version(&json!({ "default": { "version": "2.1" }, "version": "1.0" })).as_deref(),
            Some("2.1")
        );
        assert_eq!(
            kuro.latest_version(&json!({ "default": { "version": null }, "version": "2.2" })).as_deref(),
            Some("2.2")
        );
        assert_eq!(kuro.latest_version(&bundle_config()).as_deref(), Some("3.7.0"));
        assert_eq!(kuro.latest_version(&json!({})), None);
    }

    #[test]
    fn kuro_needs_room_for_the_larger_of_its_download_and_install() {
        const GIB: u64 = 1 << 30;
        let required = |download, install| {
            let (write_bytes, multiplier) = Kuro::default().write_space(download, install);
            required_free_bytes(write_bytes, multiplier, HEADROOM_INSTALL)
        };
        assert_eq!(required(30 * GIB, 0), 30 * GIB + HEADROOM_INSTALL);
        assert_eq!(required(0, 0), 0, "unknown sizes need nothing");
    }

    #[test]
    fn a_null_channel_version_is_empty_not_the_word_null() {
        assert_eq!(channel_version(&json!({ "version": null })), "");
        assert_eq!(channel_version(&json!({})), "");
        assert_eq!(channel_version(&json!({ "version": "2.5.1" })), "2.5.1");
        assert_eq!(channel_version(&json!({ "version": 3 })), "3");
        assert!(live_channel(&json!({ "default": null })).is_err());
        assert!(live_channel(&json!({ "predownload": {} })).is_err());
        assert!(live_channel(&json!({ "default": {} })).is_ok());
    }

    #[test]
    fn a_pre_download_is_offered_only_while_its_channel_names_a_version_a_file_list_and_a_cdn() {
        let open = json!({ "predownload": {
            "version": "2.6.0",
            "cdnList": [{ "url": "https://a.example.com/" }],
            "config": { "indexFile": "launcher/2.6.0/index.json", "baseUrl": "launcher/2.6.0/res/" },
        }});
        assert_eq!(predownload_channel(&open).map(channel_version).as_deref(), Some("2.6.0"));
        for closed in [json!({}), json!({ "predownload": null }), json!({ "predownload": {} })] {
            assert!(predownload_channel(&closed).is_none(), "{closed}");
        }
        let mut unlisted = open.clone();
        unlisted["predownload"]["config"]["indexFile"] = json!(" ");
        assert!(predownload_channel(&unlisted).is_none());
        let mut no_cdn = open;
        no_cdn["predownload"]["cdnList"] = json!([]);
        assert!(predownload_channel(&no_cdn).is_none());
    }

    fn quality_pack(version: &str, from: &str) -> Value {
        json!({
            "version": version,
            "indexFile": format!("launcher/game/G153/50004/{version}/abc/resource/indexFile.json"),
            "baseUrl": format!("launcher/game/G153/50004/{version}/abc/zip/"),
            "patchConfig": [{
                "version": from,
                "indexFile": format!("launcher/game/G153/50004/{version}/abc/patch/{from}/indexFile.json"),
                "baseUrl": format!("launcher/game/G153/50004/{version}/abc/patch/{from}/resource/"),
                "size": 9,
                "ext": { "requiredDiskSpace": 12 }
            }]
        })
    }

    fn live_quality_config() -> Value {
        json!({
            "cdnList": [{ "url": "https://cdn.example.com/" }],
            "resourcePacks": {
                "uhd": quality_pack("3.7.0", "3.6.0"),
                "hd": quality_pack("3.7.0", "3.6.0"),
                "sd": quality_pack("3.7.0", "3.6.0")
            }
        })
    }

    #[test]
    fn todays_quality_packs_offer_no_pre_download() {
        assert!(super::quality_preload(&live_quality_config(), "uhd").is_none());
        assert!(super::quality_preload(&bundle_config(), "hd").is_none());
        let mut empty = live_quality_config();
        empty["predownload"] = json!({});
        assert!(super::quality_preload(&empty, "uhd").is_none(), "Twintail's empty preload is none");
    }

    fn wuwa_china_pack(pack: &str, version: &str) -> Value {
        let root = format!("launcher/game/G152/10003/{version}/10e39e1c915543e7bf1119671de8f0de");
        json!({
            "version": version,
            "indexFile": format!("{root}/{pack}/indexFile.json"),
            "indexFileMd5": "0ae9c6a6943bdeabaea987e994549a62",
            "baseUrl": format!("{root}/zip/"),
            "size": 45786001512u64,
            "unCompressSize": 45786001512u64,
            "patchType": "patch",
            "patchConfig": [{
                "version": "3.7.0",
                "indexFile": format!("{root}/{pack}/3.7.0/indexFile.json"),
                "indexFileMd5": "1b8e18cbf84aca2be957ebb66214529c",
                "baseUrl": format!("{root}/{pack}/3.7.0/resources"),
                "size": 3873682283u64,
                "unCompressSize": 45786001512u64,
                "ext": { "requiredDiskSpace": 20074365215u64, "deltaSize": 889170519, "maxFileSize": 955865890 }
            }]
        })
    }

    fn wuwa_china_feed() -> Value {
        json!({
            "cdnList": [
                { "P": 8714, "url": "https://pcdownload-aliyun.aki-game.com/", "K1": 1, "K2": 1 },
                { "P": 7031, "url": "https://pcdownload-qcloud.aki-game.com/", "K1": 1, "K2": 1 },
                { "P": 1677, "url": "https://pcdownload-huoshan.aki-game.com/", "K1": 1, "K2": 1 }
            ],
            "resourcePacks": { "common": wuwa_china_pack("common", "3.8.0"), "hd": wuwa_china_pack("hd", "3.8.0") },
            "bundles": { "HD": { "resourcePacks": ["common", "hd"] }, "SD": { "resourcePacks": ["common", "sd"] } },
            "config": { "keyFileCheckSwitch": 1, "predownloadSwitch": 1, "commandSwitch": 1, "RHIOptionSwitch": 1 },
            "resourcesGray": null,
            "predownload": null
        })
    }

    #[test]
    fn the_china_feeds_empty_pre_download_block_offers_nothing_until_kuro_fills_it() {
        let live = wuwa_china_feed();
        assert!(super::quality_preload(&live, "hd").is_none(), "a null block with the switch on is no pre-download");

        let mut open = live.clone();
        open["predownload"] = json!({
            "cdnList": [{ "url": "https://pcdownload-aliyun.aki-game.com/" }],
            "resourcePacks": { "common": wuwa_china_pack("common", "3.9.0"), "hd": wuwa_china_pack("hd", "3.9.0") },
            "bundles": { "HD": { "resourcePacks": ["common", "hd"] } }
        });
        let preload = super::quality_preload(&open, "hd").unwrap();
        let names: Vec<&str> = preload.packs.iter().map(|pack| pack.name.as_str()).collect();
        assert_eq!(names, ["common", "hd"]);
        assert!(preload.packs.iter().all(|pack| pack.version == "3.9.0"));
        assert_eq!(preload.cdns, ["https://pcdownload-aliyun.aki-game.com/"]);
        assert!(matches!(super::offer(preload.packs[1].config, "3.7.0"), super::Offer::Patches(_)));

        open["config"]["predownloadSwitch"] = json!(0);
        assert!(super::quality_preload(&open, "hd").is_none(), "a switch set to zero turns it off");
    }

    #[test]
    fn a_pre_download_with_its_own_packs_is_read_for_the_installed_quality() {
        let mut config = live_quality_config();
        config["predownload"] = json!({
            "cdnList": [{ "url": "https://pre.example.com/" }],
            "resourcePacks": { "uhd": quality_pack("3.8.0", "3.7.0"), "hd": quality_pack("3.8.0", "3.7.0") }
        });
        let preload = super::quality_preload(&config, "hd").unwrap();
        assert_eq!(preload.cdns, ["https://pre.example.com/"]);
        assert_eq!(preload.packs.len(), 1);
        assert_eq!((preload.packs[0].name.as_str(), preload.packs[0].version.as_str()), ("hd", "3.8.0"));
        assert!(matches!(super::offer(preload.packs[0].config, "3.7.0"), super::Offer::Patches(_)));
        assert!(super::quality_preload(&config, "sd").is_none(), "no pre-download for a quality it does not list");

        let mut bundled = bundle_config();
        bundled["predownload"] = json!({ "resourcePacks": {
            "common": quality_pack("3.8.0", "3.7.0"), "uhd": quality_pack("3.8.0", "3.7.0")
        }});
        let preload = super::quality_preload(&bundled, "uhd").unwrap();
        assert_eq!(preload.cdns, ["https://cdn.example.com/"], "the config's own CDNs when it names none");
        let names: Vec<&str> = preload.packs.iter().map(|pack| pack.name.as_str()).collect();
        assert_eq!(names, ["common", "uhd"]);
    }

    #[test]
    fn a_pre_download_that_is_one_config_is_read_whole() {
        let mut config = live_quality_config();
        config["predownload"] = json!({ "version": "3.8.0", "config": quality_pack("", "3.7.0") });
        config["predownload"]["config"]["indexFile"] = json!("launcher/3.8.0/indexFile.json");
        let preload = super::quality_preload(&config, "uhd").unwrap();
        assert_eq!(preload.packs.len(), 1);
        assert_eq!(preload.packs[0].version, "3.8.0", "the version beside the config");
        assert!(matches!(super::offer(preload.packs[0].config, "3.7.0"), super::Offer::Patches(_)));

        let mut flat = live_quality_config();
        flat["predownload"] = quality_pack("3.8.0", "3.7.0");
        let preload = super::quality_preload(&flat, "sd").unwrap();
        assert_eq!(preload.packs[0].version, "3.8.0");
        assert!(matches!(super::offer(preload.packs[0].config, "3.6.0"), super::Offer::Nothing));
    }

    #[test]
    fn a_pre_download_inside_each_pack_is_read_for_the_installed_quality() {
        let mut config = live_quality_config();
        config["resourcePacks"]["uhd"]["predownload"] = quality_pack("3.8.0", "3.7.0");
        let preload = super::quality_preload(&config, "uhd").unwrap();
        assert_eq!(preload.packs[0].name, "uhd");
        assert_eq!(preload.packs[0].version, "3.8.0");
        assert!(super::quality_preload(&config, "hd").is_none());
        let mut unversioned = config.clone();
        unversioned["resourcePacks"]["uhd"]["predownload"]["version"] = Value::Null;
        assert!(super::quality_preload(&unversioned, "uhd").is_none());
    }

    #[test]
    fn every_kuro_cdn_is_kept_in_order_without_repeats() {
        let channel = json!({ "cdnList": [
            { "url": "https://a.example.com/" },
            { "url": "" },
            { "url": "https://b.example.com/" },
            { "url": "https://a.example.com/" },
            { "K": 1 },
        ]});
        assert_eq!(
            cdn_urls(&channel),
            vec!["https://a.example.com/".to_string(), "https://b.example.com/".to_string()]
        );
        assert!(cdn_urls(&json!({})).is_empty());
    }

    // ------------ Archive Install ------------
    // Which archives a fresh install takes, the files each supplies, and when the folder suits them.

    const ZIP_MD5: &str = "33333333333333333333333333333333";

    fn per_file_list() -> Vec<Entry> {
        let entry = |path: &str, size: u64, md5: &str| {
            Entry::from_json(&json!({ "dest": path, "size": size, "md5": md5 }), "https://cdn.example/zip/")
        };
        let (a, b, c) = (entry("Res/a@2x.png", 3, MD5_A), entry("b.txt", 4, MD5_B), entry("c.txt", 2, MD5_C));
        vec![entry("big.pak", 9, MD5_A), a, b, c]
    }

    fn zip_index() -> Value {
        let file = |dest: &str, size: u64, md5: &str| json!({ "dest": dest, "size": size, "md5": md5 });
        let archive = |dest: &str| json!({ "dest": dest, "size": 50, "md5": ZIP_MD5, "chunkInfos": [] });
        let mut large = file("big.pak", 9, MD5_A);
        large["fromFolder"] = json!("launcher/zip/");
        json!({
            "resource": [large, archive("0.krzip"), archive("1.krzip"), archive("2.krzip"), archive("sub/3.krzip")],
            "zipInfos": [
                { "dest": "0.krzip", "entries": [file("Res\\a@2x.png", 3, MD5_A), file("c.txt", 2, MD5_A)] },
                { "dest": "1.krzip", "entries": [file("b.txt", 4, MD5_B), file("Res/a@2x.png", 3, MD5_A)] },
                { "dest": "2.krzip", "entries": [file("gone.txt", 1, MD5_A)] },
                { "dest": "sub/3.krzip", "entries": [file("c.txt", 2, MD5_C)] },
                { "dest": "9.krzip", "entries": [file("c.txt", 2, MD5_C)] }
            ]
        })
    }

    #[test]
    fn a_fresh_install_takes_from_the_archives_only_files_the_file_list_names_alike() {
        let archives = archives_for(&zip_index(), "https://cdn.example/res/", &per_file_list()).unwrap();
        let names = |files: &[Entry]| files.iter().map(|f| f.path.to_string()).collect::<Vec<_>>();
        assert_eq!(names(&archives.parts), ["0.krzip", "1.krzip"], "an archive that supplies nothing is not fetched");
        assert_eq!(archives.parts[0].url(), "https://cdn.example/res/0.krzip");
        assert_eq!((archives.parts[0].size, archives.parts[0].hash), (50, Hash::parse(ZIP_MD5)));
        assert!(archives.parts[0].live);
        assert_eq!(names(&archives.held["0.krzip"]), ["Res/a@2x.png"]);
        assert_eq!(names(&archives.held["1.krzip"]), ["b.txt"], "a file comes out of one archive only");
        assert_eq!(archives.held["0.krzip"][0].url(), "https://cdn.example/zip/Res/a%402x.png");
        assert_eq!(names(&archives.rest), ["big.pak", "c.txt"], "a file listed with another MD5 downloads by itself");

        let unrelated = json!({ "resource": zip_index()["resource"], "zipInfos": [zip_index()["zipInfos"][2]] });
        assert!(archives_for(&unrelated, "https://cdn.example/res/", &per_file_list()).is_none());
        assert!(archives_for(&json!({}), "https://cdn.example/res/", &per_file_list()).is_none());
    }

    #[test]
    fn only_a_zip_config_of_the_channels_own_version_offers_archives() {
        let channel = |zip: Value| json!({ "version": "4.9.0", "config": { "version": "4.9.0", "zipConfig": zip } });
        let zip = |version: &str| json!({ "version": version, "indexFile": "r/4.9.0/indexFile.json", "baseUrl": "r/" });
        assert!(zip_config(&channel(zip("4.9.0"))).is_some());
        assert!(zip_config(&channel(zip("4.8.0"))).is_none(), "archives of another build");
        assert!(zip_config(&channel(json!({ "version": "4.9.0", "indexFile": " " }))).is_none());
        assert!(zip_config(&json!({ "version": "4.9.0", "config": { "indexFile": "a.json" } })).is_none());
        assert!(zip_config(live_channel(&bundle_config()).unwrap_or(&Value::Null)).is_none());
    }

    #[test]
    fn archives_suit_a_folder_that_holds_at_most_half_their_files_or_one_of_them_already() {
        let dir = TempDir::new("kuro-archives");
        let archives = archives_for(&zip_index(), "https://cdn.example/res/", &per_file_list()).unwrap();
        assert!(suits_archives(&dir.0, &archives), "an empty folder");
        dir.write("b.txt", b"bbbb");
        assert!(suits_archives(&dir.0, &archives), "half the archived files");
        dir.write("Res/a@2x.png", b"aaa");
        assert!(!suits_archives(&dir.0, &archives), "a copy that already holds them downloads what it lacks by file");
        dir.write("1.krzip.part", b"half");
        assert!(suits_archives(&dir.0, &archives), "an archive download already begun carries on");
    }

    #[test]
    fn archives_of_other_builds_go_and_the_current_ones_stay() {
        let dir = TempDir::new("kuro-old-archives");
        let kept = [dir.write("0.krzip", b"0"), dir.write("1.krzip", b"1"), dir.write("notes.txt", b"n")];
        let old = [dir.write("5.krzip", b"5"), dir.write("5.krzip.part", b"5")];
        let unpack = KrZips { held: HashMap::new(), bytes: 0, done: Arc::default(), report: Mutex::default() };
        assert!(unpack.is_package("0.KRZIP") && !unpack.is_package("a.zip"));
        let part = |name: &str| Entry::new(name, 1, Hash::None, "");
        let parts = vec![part("0.krzip"), part("1.krzip")];
        let container = Container { parts, unpack: Some(Arc::new(unpack)), room: 0 };
        crate::backend::downloads::extract::remove_other_packages(&dir.0, &container);
        assert!(kept.iter().all(|path| path.exists()) && old.iter().all(|path| !path.exists()));
    }

    // ------------ Patch Updates ------------
    // Which patchConfig entry a pack patches from, how a patch index becomes deltas, the patch's own file lists, and
    // the files an update names as left behind.

    const MD5_A: &str = "0123456789abcdef0123456789abcdef";
    const MD5_B: &str = "11111111111111111111111111111111";
    const MD5_C: &str = "22222222222222222222222222222222";
    const MD5_D: &str = "33333333333333333333333333333333";
    const MD5_P: &str = "44444444444444444444444444444444";

    #[test]
    fn a_pack_patches_only_from_its_own_version_with_real_patches() {
        let config = json!({ "patchConfig": [
            { "version": "3.7.0", "indexFile": "uhd/3.7.0/indexFile.json", "baseUrl": "zip/", "ext": {} },
            { "version": "3.7.2", "indexFile": "uhd/3.7.2/indexFile.json", "baseUrl": "uhd/3.7.2/resources",
              "ext": { "requiredDiskSpace": 30906574943u64, "deltaSize": 1 } },
            { "version": "3.7.1", "indexFile": " ", "ext": { "requiredDiskSpace": 1 } }
        ]});
        let listed = config["patchConfig"].as_array().unwrap();
        assert_eq!(offer(&config, "3.7.2"), Offer::Patches(&listed[1]));
        assert_eq!(
            offer(&config, " 3.7.0 "),
            Offer::Files(&listed[0]),
            "an entry with no disk space lists whole files"
        );
        assert_eq!(offer(&config, "3.7.1"), Offer::Nothing, "an entry with no index is no offer");
        assert_eq!(offer(&config, "3.6.0"), Offer::Nothing);
        assert_eq!(offer(&config, ""), Offer::Nothing);
        assert_eq!(offer(&json!({}), "3.7.2"), Offer::Nothing);

        let pgr = json!({ "patchConfig": [{ "version": "4.8.0.0", "indexFile": "4.8.0/indexFile.json", "ext": { "maxFileSize": 981592563 } }] });
        assert_eq!(
            offer(&pgr, "4.8.0"),
            Offer::Files(&pgr["patchConfig"][0]),
            "Punishing: Gray Raven offers only whole files"
        );
        assert!(same_version("4.8.0.0", "4.8") && !same_version("4.8.1", "4.8") && !same_version("", ""));
    }

    #[test]
    fn the_version_a_pack_patches_from_is_its_own_record() {
        let dir = TempDir::new("pack-version");
        assert_eq!(pack_version(dir.path(), "common"), None);
        write_pack_records(dir.path(), &["common".into(), "uhd".into()], "3.7.2").unwrap();
        assert_eq!(pack_version(dir.path(), "uhd").as_deref(), Some("3.7.2"));
        assert_eq!(pack_version(dir.path(), "hd"), None, "a quality being switched to has no old files");
        std::fs::write(dir.path().join(PACK_RECORD_DIR).join("sd.json"), r#"{"packName":"hd","version":"3.7.2"}"#)
            .unwrap();
        assert_eq!(pack_version(dir.path(), "sd"), None);

        let config = bundle_config();
        let uhd = Bundle {
            name: "UHD".into(),
            packs: vec!["common".into(), "uhd".into()],
            cdns: vec!["https://cdn.example.com/".into()],
            ..Bundle::default()
        };
        let (cdns, packs) = super::packs(&config, Some(&uhd), dir.path(), Some("3.8.0"));
        assert_eq!(cdns, uhd.cdns);
        let versions: Vec<_> = packs.iter().map(|p| (p.name.as_str(), p.installed.as_deref())).collect();
        assert_eq!(versions, [("common", Some("3.7.2")), ("uhd", Some("3.7.2"))], "not the game's version");

        let pgr =
            json!({ "default": { "cdnList": [{ "url": "https://p.example.com/" }], "config": { "patchConfig": [] } } });
        let (cdns, packs) = super::packs(&pgr, None, dir.path(), Some("4.8.0"));
        assert_eq!(cdns, ["https://p.example.com/"]);
        assert_eq!(packs[0].installed.as_deref(), Some("4.8.0"));
        assert!(packs[0].config["patchConfig"].is_array());
    }

    fn full_list() -> Vec<Entry> {
        index_entries(
            &json!({ "resource": [
                { "dest": "Client/Content/UHD/a.pak", "size": 100, "md5": MD5_A },
                { "dest": "Client/Content/UHD/a.sig", "size": 10, "md5": MD5_B },
                { "dest": "Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak", "size": 50, "md5": MD5_C },
                { "dest": "Client/Content/UHD/c.pak", "size": 70, "md5": MD5_D },
                { "dest": "Client/Content/UHD/new.pak", "size": 5, "md5": MD5_D }
            ]}),
            "https://cdn.example.com/zip/",
        )
    }

    fn patch_index() -> Value {
        let file = |dest: &str, size: u64, md5: &str| json!({ "dest": dest, "size": size, "md5": md5 });
        json!({
            "resource": [
                { "dest": "g0.krpdiff", "size": 9, "md5": MD5_P },
                { "dest": "g1.krpdiff", "size": "4", "md5": MD5_P },
                { "dest": "g2.krpdiff", "size": 3, "md5": MD5_P },
                { "dest": "g3.krpdiff", "size": 3, "md5": MD5_P },
                { "dest": "Client/Content/UHD/new.pak", "size": 5, "md5": MD5_D, "fromFolder": "launcher/zip/" }
            ],
            "groupInfos": [
                { "dest": "g0.krpdiff",
                  "srcFiles": [file("Client/Content/UHD/a.pak", 90, MD5_C), file("Client/Content/UHD/a.sig", 10, MD5_D)],
                  "dstFiles": [file("Client/Content/UHD/a.pak", 100, MD5_A), file("Client/Content/UHD/a.sig", 10, MD5_B)] },
                { "dest": "g1.krpdiff",
                  "srcFiles": [file("Client/Content/UHD/m.pak", 50, MD5_A)],
                  "dstFiles": [file("Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak", 50, MD5_C)] },
                { "dest": "g2.krpdiff",
                  "srcFiles": [file("Client/Content/UHD/c.pak", 70, MD5_A)],
                  "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_B)] },
                { "dest": "g3.krpdiff",
                  "srcFiles": [file("Client/Content/UHD/a.sig", 10, MD5_B)],
                  "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_D)] },
                { "dest": "absent.krpdiff",
                  "srcFiles": [file("Client/Content/UHD/c.pak", 70, MD5_A)],
                  "dstFiles": [file("Client/Content/UHD/c.pak", 70, MD5_D)] }
            ],
            "deleteFiles": ["Client/Content/UHD/m.pak", "Client/Content/UHD/gone.pak", "client/content/uhd/M.pak", ""]
        })
    }

    #[test]
    fn each_group_the_full_list_agrees_with_becomes_one_delta() {
        let (deltas, refused) =
            group_deltas(&patch_index(), "https://cdn.example.com/uhd/3.7.2/resources", &full_list());
        assert_eq!(deltas.len(), 2);
        assert_eq!(
            refused, 3,
            "a checksum the full list disagrees with, a base another patch writes, and a missing patch"
        );

        let several = &deltas[0];
        assert_eq!(
            several.patch,
            Patch::whole("https://cdn.example.com/uhd/3.7.2/resources/g0.krpdiff", 9, Hash::parse(MD5_P))
        );
        assert_eq!(
            several.bases,
            [
                Base::new("Client/Content/UHD/a.pak", 90, Hash::parse(MD5_C)),
                Base::new("Client/Content/UHD/a.sig", 10, Hash::parse(MD5_D))
            ]
        );
        assert_eq!(&*several.outputs, [Box::from("Client/Content/UHD/a.pak"), Box::from("Client/Content/UHD/a.sig")]);

        let moved = &deltas[1];
        assert_eq!(moved.patch.size, 4);
        assert_eq!(moved.bases, [Base::new("Client/Content/UHD/m.pak", 50, Hash::parse(MD5_A))]);
        assert_eq!(
            &*moved.outputs,
            [Box::from("Client/Saved/Resources/3.8.0/Option_Pack_X/Base/m.pak")],
            "an output may move"
        );

        assert!(group_deltas(&json!({ "resource": [] }), "", &full_list()).0.is_empty());
        let (none, _) = group_deltas(&patch_index(), "https://cdn.example.com/", &[]);
        assert!(none.is_empty(), "a file the full list does not have gets no patch");
    }

    #[test]
    fn an_update_names_the_paths_its_patches_moved_away_from() {
        assert_eq!(
            delete_leftovers(&patch_index()),
            [Leftover::sized("Client/Content/UHD/m.pak", 50), Leftover::new("Client/Content/UHD/gone.pak")],
            "sized from the old file the patch read, once each"
        );
        assert!(delete_leftovers(&json!({})).is_empty());
    }

    #[test]
    fn a_file_list_is_refused_when_its_checksum_is_not_the_published_one() {
        let text = r#"{"resource":[]}"#;
        let md5 = crate::backend::system::fs_util::md5_hex(text.as_bytes());
        assert!(read_index(text, Some(&md5.to_uppercase()), "u").is_ok());
        assert!(read_index(text, None, "u").is_ok());
        assert!(read_index(text, Some(MD5_A), "u").unwrap_err().contains("MD5"));
    }

    fn kr(path: &str, size: u64) -> KrFile {
        KrFile { path: path.into(), size }
    }

    fn job_file(rel: &str, size: u64) -> PatchFile {
        PatchFile { rel: rel.into(), path: PathBuf::from(format!("X:/game/{rel}")), size, hash: Hash::None }
    }

    #[test]
    fn a_patch_is_applied_in_its_own_order_and_refused_when_its_files_differ() {
        let info = Info {
            old: vec![kr("Client/a.pak", 90), kr("Client/a.sig", 10)],
            new: vec![kr("Client/a.sig", 10), kr("Client/a.pak", 100)],
            new_dirs: Vec::new(),
            old_size: 100,
            new_size: 110,
            covers: 0,
        };
        let bases = [job_file("Client/a.pak", 90), job_file("client\\A.sig", 10)];
        let outputs = [job_file("Client/a.pak", 100), job_file("Client/a.sig", 10)];
        let arranged = arrange(&info, &bases, &outputs).unwrap();
        assert_eq!(arranged.bases, [bases[0].path.clone(), bases[1].path.clone()]);
        assert_eq!(arranged.outputs, [outputs[1].path.clone(), outputs[0].path.clone()]);
        assert_eq!(
            arranged.hashes(&[MD5_B.to_string(), MD5_A.to_string()]),
            [Some(Hash::parse(MD5_A)), Some(Hash::parse(MD5_B))],
            "each written checksum goes back to its own file"
        );

        let renamed = [job_file("Client/a.pak", 90), job_file("Client/b.sig", 10)];
        assert!(arrange(&info, &renamed, &outputs).unwrap_err().contains("not in the file list"));
        assert!(arrange(&info, &bases[..1], &outputs).unwrap_err().contains("names 1"));
        let resized = [job_file("Client/a.pak", 100), job_file("Client/a.sig", 11)];
        assert!(arrange(&info, &bases, &resized).unwrap_err().contains("bytes"));
        let twice = [job_file("Client/a.pak", 90), job_file("Client/A.pak", 90)];
        assert!(arrange(&info, &twice, &outputs).unwrap_err().contains("twice"));
    }

    #[tokio::test]
    async fn a_pack_that_patches_only_from_other_versions_is_too_old_to_patch() {
        let offered = json!({ "patchConfig": [{ "version": "3.5.0", "indexFile": "3.5.0/index.json", "ext": { "requiredDiskSpace": 5 } }] });
        let bare = json!({ "patchConfig": [] });
        let manifest = Manifest { version: "3.7.0".to_string(), ..Manifest::default() };
        let pack =
            |config| super::PackOffer { name: "default".to_string(), config, installed: Some("3.4.0".to_string()) };
        assert!(super::plan("Game", &[], &[pack(&offered)], &manifest).await.unpatched);
        assert!(
            !super::plan("Game", &[], &[pack(&bare)], &manifest).await.unpatched,
            "a pack that never patches is not too old"
        );
    }
}
