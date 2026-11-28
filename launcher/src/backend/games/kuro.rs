// ------------ Kuro Games ------------
// Wuthering Waves and Punishing: Gray Raven. Reads Kuro's launcher config (one live channel, or a set of
// resource-quality bundles), fetches the file lists from its CDNs, and tracks which quality is on disk.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::net::url_host;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{combine_url, resource_list_preview, JobCore, JobKind, Preview};
use crate::backend::downloads::manifest::{
    json_u64, Before, Cx, Entry, Leftover, Leftovers, Manifest, Policy, Publisher,
};
use crate::backend::downloads::validator::{write_game_config, GAME_CONFIG_FILE};
use crate::backend::system::fs_util::{manifest_key, md5_hex};
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, library::game_profiles, ok_with, system::http};

mod patch;
#[cfg(test)]
mod tests;

use patch::Cleanup;

const LIVE_CHANNEL: &str = "default";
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
                let (cdns, packs) = patch::packs(&game_config, bundle.as_ref(), cx.dir, installed.as_deref());
                let name = game_profiles::display_name(cx.profile);
                let planned = patch::plan(name, &cdns, &packs, &manifest).await;
                manifest.deltas = planned.deltas;
                cleanup = Cleanup { others: cleanup.others, ..planned.cleanup };
                note_quality_switch(cx.app, cx.profile, cx.dir);
            }
            *self.bundle.lock() = bundle;
            *self.cleanup.lock() = cleanup;
            Ok(manifest)
        })
    }

    // Fetches Kuro's game config, which carries the latest version.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            let url = profile.get("gameConfigUrl").and_then(Value::as_str).ok_or("no gameConfigUrl for profile")?;
            log::debug!("Fetching game config from: {url}");
            http::get_json(url).await
        })
    }

    // Returns the install preview for the chosen quality.
    fn preview<'a>(&'a self, profile: &'a Value, quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile, quality))
    }

    // Checks checksums and keeps records only for an install with no version file yet, such as a Steam copy.
    fn policy(&self, dir: &Path) -> Policy {
        let unrecorded = crate::backend::library::game_manager::local_game_version_at(dir).is_none();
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
            write_config(sealed, dir, &manifest.version, app_id(job.profile()), bundle.as_ref())?;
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
                files.extend(patch::later_deletes(name, &cleanup.cdns, &cleanup.later).await);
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

    // Tells the engine to keep the local index of installed files for Arknights.
    fn keeps_local_index(&self) -> bool {
        true
    }
}

// ------------ Download Manifest ------------
// The file list, CDN mirrors and version of the live channel or of a quality's packs.

// Fetches the game config and builds the manifest of the live channel or of a quality's packs.
pub(super) async fn resolve(
    profile: &Value,
    quality: Option<&str>,
) -> Result<(Manifest, Option<Bundle>, Value), String> {
    let config_url = profile
        .get("gameConfigUrl")
        .and_then(|v| v.as_str())
        .ok_or("no gameConfigUrl for profile")?;
    let name = game_profiles::display_name(profile);
    let game_config =
        http::with_retry(|| http::get_json(config_url), 3, 1000, "Kuro game config").await?;
    if is_bundle_config(&game_config) {
        let quality = quality
            .or_else(|| game_profiles::resource_quality_default(profile))
            .ok_or_else(|| format!("{name}: no resource quality is set for this game."))?;
        let (manifest, bundle) = resolve_bundle(name, &game_config, &bundle_name(quality)).await?;
        return Ok((manifest, bundle, game_config));
    }
    let channel = live_channel(&game_config)?;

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
    let entries = listed_entries(name, LIVE_CHANNEL, &index, &combine_url(&cdns[primary], base_rel))?;
    let version = channel_version(channel);
    Ok((Manifest { version, entries, mirrors: mirrors_from(&cdns, primary), ..Default::default() }, None, game_config))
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
    let config_url = profile
        .get("gameConfigUrl")
        .and_then(|v| v.as_str())
        .ok_or("no gameConfigUrl for profile")?;
    let game_config = http::get_json(config_url).await?;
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
pub(super) fn app_id(profile: &Value) -> Option<&str> {
    let url = profile.get("gameConfigUrl")?.as_str()?;
    url.split('/').find_map(|segment| {
        let (id, key) = segment.split_once('_')?;
        (!id.is_empty() && !key.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then_some(id)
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

    let config_url = profile["gameConfigUrl"].as_str().unwrap_or_default();
    let sizes = match http::get_json(config_url).await {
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
    let config_url = profile["gameConfigUrl"].as_str().unwrap_or_default();
    let game_config = match http::with_retry(|| http::get_json(config_url), 3, 1000, "Kuro game config").await {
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

