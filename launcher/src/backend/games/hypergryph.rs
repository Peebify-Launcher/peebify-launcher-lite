// ------------ Hypergryph ------------
// Arknights: Endfield, and the China builds of it and Arknights, from the Gryphline and Hypergryph launcher APIs: their
// version, split zip packs, news and install preview. Installs unpack the packs; updates and repairs read single files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{archive_space, JobKind};
use crate::backend::downloads::install::Preview;
use crate::backend::downloads::manifest::{
    origin_of, Before, Container, Cx, Entry, Hash, Leftover, Leftovers, Manifest, Pack, Policy, Publisher,
};
use crate::backend::downloads::members;
use crate::backend::downloads::validator::{self, Record, RecordEntry, Triage};
use crate::backend::library::game_profiles::{self, required_endpoint, required_str};
use crate::backend::library::launch::local_game_version_at;
use crate::backend::library::news;
use crate::backend::system::fs_util::{manifest_key, safe_join, same_version};
use crate::backend::system::{host, http};

// ------------ Endfield Feed ------------
// Finds the latest Endfield version and its download packs, and pulls the launcher news. The packs it returns are
// the split zip files the manifest below is built from.

struct HgApiConfig {
    api_url: String,
    web_api_url: String,
    appcode: String,
    channel: String,
    sub_channel: String,
    seq: String,
    language: String,
}

// Reads the Gryphline API settings from the profile, failing on the first one missing.
fn api_config(profile: &Value) -> Result<HgApiConfig, String> {
    let field = |key: &str| required_str(profile, key).map(str::to_string);
    Ok(HgApiConfig {
        api_url: required_endpoint(profile, "hgApiUrl")?,
        web_api_url: required_endpoint(profile, "hgWebApiUrl")?,
        appcode: field("hgAppCode")?,
        channel: field("hgChannel")?,
        sub_channel: field("hgSubChannel")?,
        seq: field("hgSeq")?,
        language: field("hgLanguage")?,
    })
}

// Posts one batch proxy request and parses its JSON, failing on any status but 200.
async fn post_batch_proxy_once(url: &str, body: &Value) -> Result<Value, String> {
    let response = http::client()
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} for {url}"));
    }
    let bytes = http::read_capped(response, url).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JSON from {url}: {e}"))
}

// Posts a batch proxy request with up to three tries a second apart.
async fn post_batch_proxy(url: &str, body: &Value) -> Result<Value, String> {
    http::with_retry(
        || post_batch_proxy_once(url, body),
        3,
        1000,
        "Gryphline batch_proxy",
    )
    .await
}

// Finds the proxy response of the given kind in a batch reply.
fn find_rsp<'a>(response: &'a Value, kind: &str) -> Option<&'a Value> {
    response["proxy_rsps"]
        .as_array()?
        .iter()
        .find(|r| r["kind"].as_str() == Some(kind))
}

// Returns the first 300 characters of a response, for error messages.
fn response_snippet(response: &Value) -> String {
    response.to_string().chars().take(300).collect()
}

// Returns a pack's size whether it comes as a number or a string, or zero.
fn pack_size(pack: &Value) -> u64 {
    match pack.get("package_size") {
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

// Returns a string field of a pack, or an empty string when missing.
fn pack_str<'a>(pack: &'a Value, key: &str) -> &'a str {
    pack.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

// Checks every pack has a URL, an MD5 and a size, naming the first one that does not.
fn validate_packs(packs: &[Value]) -> Result<(), String> {
    for (index, pack) in packs.iter().enumerate() {
        if pack_str(pack, "url").trim().is_empty() {
            return Err(format!("get_latest_game_rsp pack {index} has no url"));
        }
        if pack_str(pack, "md5").trim().is_empty() {
            return Err(format!("get_latest_game_rsp pack {index} has no md5"));
        }
        if pack_size(pack) == 0 {
            return Err(format!(
                "get_latest_game_rsp pack {index} has no valid package_size"
            ));
        }
    }
    Ok(())
}

// Reads the latest version and its validated packs out of a batch reply.
fn latest_game_from_response(response: &Value) -> Result<Value, String> {
    let rsp = find_rsp(response, "get_latest_game")
        .and_then(|r| r.get("get_latest_game_rsp"))
        .ok_or_else(|| {
            format!(
                "batch_proxy response has no get_latest_game_rsp (response: {})",
                response_snippet(response)
            )
        })?;

    let version = rsp
        .get("version")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "get_latest_game_rsp has no version (response: {})",
                response_snippet(response)
            )
        })?;
    let packs = rsp["pkg"]["packs"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            format!(
                "get_latest_game_rsp has no pkg.packs (response: {})",
                response_snippet(response)
            )
        })?;
    validate_packs(packs)?;

    Ok(json!({ "version": version, "packs": packs }))
}

// Asks the Gryphline API for the latest game version and its download packs.
pub async fn get_latest_game(profile: &Value) -> Result<Value, String> {
    let cfg = api_config(profile)?;
    let body = json!({
        "seq": cfg.seq,
        "proxy_reqs": [{
            "kind": "get_latest_game",
            "get_latest_game_req": {
                "appcode": cfg.appcode,
                "launcher_appcode": cfg.appcode,
                "channel": cfg.channel,
                "sub_channel": cfg.sub_channel,
                "version": "",
            },
        }],
    });
    let response = post_batch_proxy(&cfg.api_url, &body).await?;
    latest_game_from_response(&response)
}

// Turns the API's packs into download entries named after their URL file names, without any signed query.
pub fn packs_as_entries(packs: &Value) -> Vec<Entry> {
    let empty: Vec<Value> = Vec::new();
    packs
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|pack| {
            let url = pack_str(pack, "url");
            let dest = std::path::Path::new(url.split('?').next().unwrap_or(url))
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            Entry::new(dest, pack_size(pack), Hash::parse(pack_str(pack, "md5")), url)
        })
        .collect()
}

// Formats an announcement start time as month and day, or empty when it has none.
fn format_notice_date(start_ts: &Value) -> String {
    news::int_of(Some(start_ts)).map(news::local_month_day).unwrap_or_default()
}

// Builds the news panel from banners and announcement tabs, sorting news tabs from notices.
fn news_from_response(response: &Value) -> Value {
    let empty: Vec<Value> = Vec::new();
    let banner_rsp = find_rsp(response, "get_banner");
    let announcement_rsp = find_rsp(response, "get_announcement");
    if banner_rsp.is_none() || announcement_rsp.is_none() {
        log::warn!(
            "Gryphline news response is missing get_banner or get_announcement (response: {})",
            response_snippet(response)
        );
    }

    let slideshow: Vec<Value> = banner_rsp
        .and_then(|r| r["get_banner_rsp"]["banners"].as_array())
        .unwrap_or(&empty)
        .iter()
        .filter_map(|banner| {
            let url = pack_str(banner, "url");
            if url.is_empty() {
                return None;
            }
            Some(json!({
                "url": url,
                "jumpUrl": pack_str(banner, "jump_url"),
            }))
        })
        .take(news::MAX_SLIDES)
        .collect();

    let mut notice: Vec<Value> = Vec::new();
    let mut news_items: Vec<Value> = Vec::new();
    let tabs = announcement_rsp
        .and_then(|r| r["get_announcement_rsp"]["tabs"].as_array())
        .unwrap_or(&empty);
    for tab in tabs {
        let tab_name = pack_str(tab, "tabName").to_lowercase();
        let items = tab["announcements"].as_array().unwrap_or(&empty);
        let bucket = if tab_name.starts_with("news") {
            &mut news_items
        } else {
            &mut notice
        };
        for item in items {
            if bucket.len() >= news::MAX_ITEMS {
                break;
            }
            let title = pack_str(item, "content");
            if title.is_empty() {
                continue;
            }
            bucket.push(news::article(
                title,
                pack_str(item, "jump_url"),
                format_notice_date(&item["start_ts"]),
            ));
        }
    }

    news::envelope(notice, news_items, slideshow)
}

// Fetches banners and announcements in one batch and builds the news panel.
pub async fn get_news(profile: &Value) -> Result<Value, String> {
    let cfg = api_config(profile)?;
    let common = json!({
        "appcode": cfg.appcode,
        "language": cfg.language,
        "channel": cfg.channel,
        "sub_channel": cfg.sub_channel,
        "platform": "Windows",
        "source": "launcher",
    });
    let body = json!({
        "seq": cfg.seq,
        "proxy_reqs": [
            { "kind": "get_banner", "get_banner_req": common },
            { "kind": "get_announcement", "get_announcement_req": common },
        ],
    });
    let response = post_batch_proxy(&cfg.web_api_url, &body).await?;
    check_news_response(&response)?;
    Ok(news_from_response(&response))
}

// Fails when a news reply has neither banners nor announcements, such as an error envelope.
fn check_news_response(response: &Value) -> Result<(), String> {
    if find_rsp(response, "get_banner").is_none() && find_rsp(response, "get_announcement").is_none()
    {
        return Err(format!(
            "Gryphline news response has no banner or announcement data (response: {})",
            response_snippet(response)
        ));
    }
    Ok(())
}

// ------------ Endfield Manifest ------------
// An unrecorded install is read from the latest packs' index, a recorded one from its record.
// A recorded install uses the packs the record names, or the latest links when they are the same version.

// Returns the latest version and its packs, failing when the API names no version.
async fn latest_packs(profile: &Value) -> Result<(String, Vec<Entry>), String> {
    let latest = get_latest_game(profile).await?;
    match latest["version"].as_str().filter(|v| !v.is_empty()) {
        Some(version) => Ok((version.to_string(), packs_as_entries(&latest["packs"]))),
        None => Err(format!(
            "Failed to resolve {} package metadata from the Gryphline API.",
            game_profiles::display_name(profile)
        )),
    }
}

// Tells whether a pack link carries a signed key that runs out after a while.
fn signed(url: &str) -> bool {
    url.split_once('?').is_some_and(|(_, query)| query.contains("auth_key="))
}

// Tells whether the pack links run out, so a job asks the API for fresh ones when the server refuses them.
fn links_expire(parts: &[Entry]) -> bool {
    parts.iter().any(|part| signed(part.url()))
}

// Returns the packs as one archive in URL order.
fn archive_of(parts: &[Entry]) -> Arc<[Pack]> {
    let mut packs: Vec<Pack> = parts.iter().map(|p| Pack { url: p.url().into(), size: p.size }).collect();
    packs.sort_by(|a, b| a.url.cmp(&b.url));
    packs.into()
}

// Builds the manifest from the install record, using the latest packs only when the version matches.
fn from_record(record: &Record, latest: Option<(String, Vec<Entry>)>) -> Manifest {
    let packs = match latest {
        Some((version, parts)) if same_version(&version, &record.version) => archive_of(&parts),
        _ => record.packs.clone().into(),
    };
    Manifest {
        version: record.version.clone(),
        expiring: packs.iter().any(|pack| signed(&pack.url)),
        entries: record.entries().into_iter().map(|file| file.member_of(&packs)).collect(),
        mirrors: packs
            .first()
            .and_then(|p| crate::backend::downloads::engine::url_origin(&p.url))
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

pub(in crate::backend) struct Hypergryph;

impl Publisher for Hypergryph {
    // Builds the manifest from the record, the packs' index, or the whole packs when the index cannot be read.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let name = game_profiles::display_name(cx.profile);
            let record = validator::recorded(cx.dir).await;
            if cx.purpose != JobKind::Install && !record.is_empty() {
                return Ok(from_record(&record, latest_packs(cx.profile).await.ok()));
            }
            let (version, parts) = latest_packs(cx.profile).await.map_err(|e| match cx.purpose {
                JobKind::Install => e,
                _ => {
                    log::warn!("Could not fetch the latest {name} packages: {e}");
                    format!("No install manifest found for {name}, and the latest packages could not be fetched to check this install. Check your connection and try again.")
                }
            })?;
            log::info!(
                "{name} package {version} resolved with {} part(s), {:.2} GB.",
                parts.len(),
                parts.iter().map(|p| p.size).sum::<u64>() as f64 / 1_073_741_824.0
            );
            let (packs, mirrors, expiring) = (archive_of(&parts), origin_of(&parts), links_expire(&parts));
            if cx.purpose != JobKind::Install {
                let entries = members::listing(&packs, &cx.job).await?;
                return Ok(Manifest { version, entries, mirrors, expiring, ..Default::default() });
            }
            if !crate::backend::downloads::extract::needs_unpack(cx.dir, &version) {
                return Ok(Manifest { version, mirrors, ..Default::default() });
            }
            let updating = !record.is_empty() && !same_version(&record.version, &version);
            let listed = match (members::listing(&packs, &cx.job).await, updating) {
                (Ok(entries), true) => {
                    return Ok(Manifest { version, entries, mirrors, expiring, ..Default::default() });
                }
                (Ok(entries), false) => entries,
                (Err(e), true) if !members::is_structural_failure(&e) => return Err(e),
                (Err(e), _) => {
                    log::warn!("{name}: the packs cannot be read file by file ({e}), so they are downloaded whole.");
                    Vec::new()
                }
            };
            let containers = vec![Container { parts, ..Default::default() }];
            Ok(Manifest { version, containers, mirrors, listed, expiring, ..Default::default() })
        })
    }

    // Trusts the files the install record vouches for.
    fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        Triage { trusted: Record::load(dir).vouches(dir, files), ..Triage::default() }
    }

    // Returns the latest game version from the API.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": get_latest_game(profile).await?.get("version").cloned().unwrap_or(Value::Null) })) })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Returns the disk space an archive download and its unpacked files need.
    fn write_space(&self, download: u64, install: u64) -> (u64, f64) {
        archive_space(download, install)
    }

    // Returns the installed version from the game config, else from the install record.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        local_game_version_at(dir).or_else(|| Record::version_at(dir))
    }

    // Checks checksums, keeps records and nested files, and wants the latest when nothing is recorded.
    fn policy(&self, dir: &Path) -> Policy {
        Policy { latest: Record::load(dir).is_empty(), checksums: true, records: true, nested: true, ..Policy::default() }
    }

    // Names recorded files the whole downloaded packs no longer hold, or nothing if their index fails.
    fn leftovers<'a>(&'a self, cx: &'a Cx<'a>, manifest: &'a Manifest, before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(async move {
            let whole = !manifest.containers.is_empty() && manifest.entries.is_empty() && manifest.listed.is_empty();
            if !whole || before.record.is_empty() {
                return Leftovers::default();
            }
            let mut parts: Vec<Entry> = manifest.containers.iter().flat_map(|c| c.parts.iter().cloned()).collect();
            parts.sort_by(|a, b| a.url().cmp(b.url()));
            let (dir, recorded) = (cx.dir.to_path_buf(), before.record.files().to_vec());
            let name = game_profiles::display_name(cx.profile);
            let named = host::spawn_blocking(move || -> Result<Vec<Leftover>, String> {
                let listed = local_pack_names(&dir, &parts)?;
                Ok(dropped_from_record(&dir, &recorded, &listed))
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|named| named);
            match named {
                Ok(files) => {
                    log::info!("{name}: the new packs no longer hold {} recorded file(s).", files.len());
                    Leftovers { files, ..Leftovers::default() }
                }
                Err(e) => {
                    log::warn!("{name}: could not read the downloaded packs' index ({e}), so no dropped file is removed.");
                    Leftovers::default()
                }
            }
        })
    }
}

// ------------ Whole-Pack Clean-up ------------
// The packs downloaded whole are still on disk when the clean-up runs, so their own index is read as one zip across the
// split files. Recorded files the index no longer holds, still at their recorded size and time, are named as left over.

// Reads the file names in the downloaded packs as one split zip.
fn local_pack_names(dir: &Path, parts: &[Entry]) -> Result<Vec<String>, String> {
    let pieces = parts.iter().map(|part| Ok((safe_join(dir, &part.path)?, part.size))).collect::<Result<Vec<_>, String>>()?;
    members::local_listing(&pieces)
}

// Returns the untouched recorded files missing from the pack listing, or none for an empty listing.
fn dropped_from_record(dir: &Path, recorded: &[RecordEntry], listed: &[String]) -> Vec<Leftover> {
    let held: HashSet<String> = listed.iter().map(|path| manifest_key(path)).collect();
    if held.is_empty() {
        return Vec::new();
    }
    recorded
        .iter()
        .filter(|file| !held.contains(&manifest_key(&file.path)) && file.untouched(dir))
        .map(|file| Leftover::sized(file.path.as_str(), file.size))
        .collect()
}

// ------------ Install Preview ------------
// The packs to download and, when their index can be read, what they unpack to.

// Returns the download size and, when the index reads, the unpacked size and file count.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let (version, parts) = latest_packs(profile).await?;
    let (install_bytes, file_count, approximate) =
        match members::listing(&archive_of(&parts), &members::Detached::job()).await {
            Ok(files) if files.iter().any(|f| f.size > 0) => (files.iter().map(|f| f.size).sum(), files.len() as u64, false),
            Ok(_) => (0, 0, true),
            Err(e) => {
                log::warn!("Endfield preview: could not read the package index: {e}");
                (0, 0, true)
            }
        };
    Ok(Preview {
        version,
        download_bytes: parts.iter().map(|r| r.size).sum(),
        install_bytes,
        file_count,
        approximate,
        parts: Vec::new(),
    })
}

// ------------ Launch Parent ------------
// Endfield only starts as the child of GRYPHLINK's signed launcher exe. That one file is read out of the official
// launcher package the first time and kept in Peebify's data folder, one copy per entry; the shim starts it suspended.

const LAUNCH_PARENT_DIR: &str = "gryphlink";
const LAUNCH_PARENT_RECHECK: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

// Reads the GRYPHLINK launcher package URL and size from a batch reply.
fn launcher_package_from_response(response: &Value) -> Result<Pack, String> {
    let rsp = find_rsp(response, "get_latest_launcher")
        .and_then(|r| r.get("get_latest_launcher_rsp"))
        .ok_or_else(|| format!("batch_proxy response has no get_latest_launcher_rsp (response: {})", response_snippet(response)))?;
    let url = pack_str(rsp, "zip_package_url").trim();
    let size = pack_size(rsp);
    if url.is_empty() || size == 0 {
        return Err(format!("get_latest_launcher_rsp names no package (response: {})", response_snippet(response)));
    }
    Ok(Pack { url: url.into(), size })
}

// Asks the Gryphline API for the latest GRYPHLINK launcher package.
async fn latest_launcher_package(profile: &Value) -> Result<Pack, String> {
    let cfg = api_config(profile)?;
    let body = json!({
        "seq": cfg.seq,
        "proxy_reqs": [{
            "kind": "get_latest_launcher",
            "get_latest_launcher_req": {
                "appcode": required_str(profile, "hgLauncherAppCode")?,
                "channel": cfg.channel,
                "sub_channel": cfg.sub_channel,
                "version": "",
                "language": cfg.language,
                "platform": "Windows",
            },
        }],
    });
    let response = post_batch_proxy(&cfg.api_url, &body).await?;
    launcher_package_from_response(&response)
}

// Returns the folder an entry keeps its launch parent in, a regional entry's apart from its base game's.
fn launch_parent_dir(profile: &Value) -> String {
    match (game_profiles::profile_id(profile), game_profiles::base_id(profile)) {
        (id, base) if id != base => format!("{LAUNCH_PARENT_DIR}-{id}"),
        _ => LAUNCH_PARENT_DIR.to_string(),
    }
}

// Tells whether the launch parent's package was checked within the last week.
fn checked_recently(source: &Path) -> bool {
    std::fs::metadata(source)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < LAUNCH_PARENT_RECHECK)
}

// Returns the kept GRYPHLINK exe, fetching it when the package is new and keeping the old copy on failure.
pub(in crate::backend) async fn launch_parent(
    user_data: &Path,
    profile: &Value,
    name: &str,
) -> Result<PathBuf, String> {
    let dir = user_data.join(launch_parent_dir(profile));
    let path = dir.join(name);
    let source = dir.join(format!("{name}.source"));
    let kept = path.is_file();
    if kept && checked_recently(&source) {
        return Ok(path);
    }
    let pack = match latest_launcher_package(profile).await {
        Ok(pack) => pack,
        Err(e) if kept => {
            log::warn!("Could not check for a newer {name}, so the copy on disk is used: {e}");
            return Ok(path);
        }
        Err(e) => return Err(e),
    };
    let url = pack.url.to_string();
    if kept && std::fs::read_to_string(&source).is_ok_and(|known| known.trim() == url) {
        let _ = std::fs::write(&source, &url);
        return Ok(path);
    }
    let packs: Arc<[Pack]> = vec![pack].into();
    log::info!("Fetching {name} from the GRYPHLINK package {url}");
    let staging = dir.join(".download");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create {}: {e}", staging.display()))?;
    let wanted = Entry::new(name, 0, Hash::None, "").member_of(&packs);
    let fetched = members::fetch_members(&staging, &[wanted], members::Detached::job(), None)
        .await
        .and_then(|_| {
            std::fs::rename(staging.join(name), &path).map_err(|e| format!("Could not keep {name}: {e}"))
        });
    let _ = std::fs::remove_dir_all(&staging);
    match fetched {
        Ok(()) => {
            let _ = std::fs::write(&source, &url);
            Ok(path)
        }
        Err(e) if kept => {
            log::warn!("Could not refresh {name}, so the copy on disk is used: {e}");
            Ok(path)
        }
        Err(e) => Err(e),
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::Source;
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Hypergryph Tests ------------

    fn latest(packs: Value) -> Value {
        json!({
            "proxy_rsps": [{
                "kind": "get_latest_game",
                "get_latest_game_rsp": { "version": "1.2.3", "pkg": { "packs": packs } },
            }],
        })
    }

    fn pack(url: &str, md5: &str, size: Value) -> Value {
        json!({ "url": url, "md5": md5, "package_size": size })
    }

    #[test]
    fn valid_packs_resolve() {
        let response = latest(json!([
            pack("https://cdn.example/a.zip.001", "0123456789ABCDEF0123456789ABCDEF", json!("100")),
            pack("https://cdn.example/a.zip.002", "def", json!(50)),
        ]));
        let resolved = latest_game_from_response(&response).unwrap();
        assert_eq!(resolved["version"], "1.2.3");
        let parts = packs_as_entries(&resolved["packs"]);
        assert_eq!(parts.len(), 2);
        assert_eq!(&*parts[0].path, "a.zip.001");
        assert_eq!(parts[0].size, 100);
        assert_eq!(parts[0].hash.expected(), "0123456789abcdef0123456789abcdef");
        assert_eq!(parts[1].size, 50);
        assert!(!parts[0].live, "a pack is staged, not written into the game");
    }

    #[test]
    fn a_signed_pack_is_named_without_its_key_and_marks_the_links_as_expiring() {
        let url = "https://beyond.hycdn.cn/6LL0KJuqHBVz33WK/1.7/update/1/1/Windows/1.7.2_78WBZZcd67UWVkuT/packs/\
                   Beyond_Release_v1d7-Rel-cn-11793826-1_prod_obt_official.zip.001?auth_key=1795986598-10f3-0-af91";
        let parts = packs_as_entries(&json!([pack(url, "bac353198db654c9791254fcc9076c08", json!("1073741824"))]));
        assert_eq!(&*parts[0].path, "Beyond_Release_v1d7-Rel-cn-11793826-1_prod_obt_official.zip.001");
        assert_eq!(parts[0].url(), url, "the key stays on the link itself");
        assert!(links_expire(&parts));
        let plain = packs_as_entries(&json!([pack("https://ak.hycdn.cn/a.zip.001", "abc", json!(1))]));
        assert!(!links_expire(&plain));
    }

    #[test]
    fn a_regional_entry_keeps_its_own_launch_parent() {
        let profile = crate::backend::library::game_profiles::profile;
        assert_eq!(launch_parent_dir(profile("endfield")), "gryphlink");
        assert_eq!(launch_parent_dir(profile("endfield-cn")), "gryphlink-endfield-cn");
    }

    #[test]
    fn packs_missing_fields_are_rejected() {
        let cases = [
            (pack("", "abc", json!(1)), "no url"),
            (pack("https://cdn.example/a", "", json!(1)), "no md5"),
            (pack("https://cdn.example/a", "abc", json!("0")), "package_size"),
            (pack("https://cdn.example/a", "abc", json!("x")), "package_size"),
            (json!({ "url": "https://cdn.example/a", "md5": "abc" }), "package_size"),
        ];
        for (bad, needle) in cases {
            let err = latest_game_from_response(&latest(json!([bad]))).unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
    }

    #[test]
    fn missing_rsp_error_carries_a_bounded_snippet() {
        let long = "é".repeat(1000);
        let response = json!({ "code": 7, "msg": long });
        let err = latest_game_from_response(&response).unwrap_err();
        assert!(err.contains("\"code\":7"), "{err}");
        assert_eq!(response_snippet(&response).chars().count(), 300);
    }

    #[test]
    fn notice_dates_accept_seconds_and_millis() {
        let seconds = format_notice_date(&json!(1_758_196_800));
        let millis = format_notice_date(&json!("1758196800000"));
        assert_eq!(seconds, millis);
        assert_eq!(seconds.len(), 5);
        assert_eq!(&seconds[2..3], "-");
        assert_eq!(format_notice_date(&Value::Null), "");
    }

    #[test]
    fn an_error_envelope_is_a_failure_not_empty_news() {
        let err = check_news_response(&json!({ "code": 503, "msg": "maintenance" })).unwrap_err();
        assert!(err.contains("\"code\":503"), "{err}");
        let partial = json!({ "proxy_rsps": [{ "kind": "get_banner", "get_banner_rsp": {} }] });
        assert!(check_news_response(&partial).is_ok());
    }

    #[test]
    fn news_is_capped_and_skips_empty_banners() {
        let banners: Vec<Value> = (0..8)
            .map(|i| json!({ "url": if i == 0 { String::new() } else { format!("https://img/{i}") }, "jump_url": "" }))
            .collect();
        let announcements: Vec<Value> = (0..20)
            .map(|i| json!({ "content": format!("item {i}"), "jump_url": "https://j", "start_ts": "1758196800" }))
            .collect();
        let response = json!({
            "proxy_rsps": [
                { "kind": "get_banner", "get_banner_rsp": { "banners": banners } },
                { "kind": "get_announcement", "get_announcement_rsp": { "tabs": [
                    { "tabName": "News", "announcements": announcements },
                    { "tabName": "Notice", "announcements": announcements },
                ] } },
            ],
        });
        let out = news_from_response(&response);
        let slides = out["slideshow"].as_array().unwrap();
        assert_eq!(slides.len(), news::MAX_SLIDES);
        assert_eq!(slides[0]["url"], "https://img/1");
        assert_eq!(
            out["guidance"]["news"]["contents"].as_array().unwrap().len(),
            news::MAX_ITEMS
        );
        assert_eq!(
            out["guidance"]["notice"]["contents"].as_array().unwrap().len(),
            news::MAX_ITEMS
        );
        assert!(out.get("social_media_list").is_none());
    }

    fn member(path: &str, data: &[u8], packs: &Arc<[Pack]>) -> Entry {
        Entry::new(path, data.len() as u64, Hash::Crc32(crc32fast::hash(data)), "").member_of(packs)
    }

    fn urls(entry: &Entry) -> Vec<String> {
        match &entry.source {
            Source::Member { packs, .. } => packs.iter().map(|p| p.url.to_string()).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_recorded_install_is_read_from_its_recorded_packs_or_the_latest_links_of_the_same_version() {
        let dir = TempDir::new("recorded-endfield");
        dir.write("Data/a.bin", b"alpha");
        let recorded: Arc<[Pack]> = vec![Pack { url: "https://old.example/g.zip.001".into(), size: 9 }].into();
        Record::of(dir.path(), "1.0.0", &[member("Data/a.bin", b"alpha", &recorded)]).save(dir.path()).unwrap();
        let record = Record::load(dir.path());
        assert_eq!((record.packs.len(), record.is_empty()), (1, false), "the install record keeps the archive");

        let moved = packs_as_entries(&json!([
            pack("https://new.example/g.zip.002", "0123456789abcdef0123456789abcdef", json!(5)),
            pack("https://new.example/g.zip.001", "0123456789abcdef0123456789abcdef", json!(4)),
        ]));
        let same = from_record(&record, Some(("1.0.0".to_string(), moved.clone())));
        assert_eq!(urls(&same.entries[0]), ["https://new.example/g.zip.001", "https://new.example/g.zip.002"]);
        assert_eq!(same.mirrors, ["https://new.example"]);
        for other in [from_record(&record, Some(("1.1.0".to_string(), moved))), from_record(&record, None)] {
            assert_eq!(urls(&other.entries[0]), ["https://old.example/g.zip.001"], "an older install keeps its own packs");
            assert_eq!(other.version, "1.0.0");
        }
        let file = &same.entries[0];
        assert_eq!((&*file.path, file.size, file.hash), ("Data/a.bin", 5, Hash::Crc32(crc32fast::hash(b"alpha"))));
        assert!(matches!(file.source, Source::Member { at: None, .. }), "a record does not know where a member sits");
    }

    #[test]
    fn recorded_files_the_new_packs_no_longer_hold_are_named_when_untouched() {
        let dir = TempDir::new("endfield-record-minus-listing");
        dir.write("Endfield.exe", b"exe");
        dir.write("Endfield_Data/VFS/old.chk", b"old");
        dir.write("Endfield_Data/VFS/edited.chk", b"mine");
        dir.write("Endfield_Data/VFS/kept.chk", b"kept");
        let packs: Arc<[Pack]> = vec![Pack { url: "https://old.example/g.zip.001".into(), size: 9 }].into();
        let files = [
            member("Endfield.exe", b"exe", &packs),
            member("Endfield_Data/VFS/old.chk", b"old", &packs),
            member("Endfield_Data/VFS/edited.chk", b"mine", &packs),
            member("Endfield_Data/VFS/kept.chk", b"kept", &packs),
            member("Endfield_Data/VFS/missing.chk", b"gone", &packs),
        ];
        Record::of(dir.path(), "1.6.3", &files).save(dir.path()).unwrap();
        let record = Record::load(dir.path());
        std::thread::sleep(std::time::Duration::from_millis(20));
        dir.write("Endfield_Data/VFS/edited.chk", b"MINE");

        let listed = ["endfield.exe".to_string(), "Endfield_Data\\VFS\\kept.chk".to_string()];
        let named = dropped_from_record(dir.path(), record.files(), &listed);
        assert_eq!(named, [Leftover::sized("Endfield_Data/VFS/old.chk", 3)]);
        assert!(dropped_from_record(dir.path(), record.files(), &[]).is_empty(), "an empty index names nothing");
    }

    #[test]
    fn the_launcher_package_is_read_from_get_latest_launcher() {
        let url = "https://launcher.hg-cdn.com/TiaytKBUIEdoEwRT/launcher/6/6/official/GRYPHLINK_v1.6.0.zip";
        let response = json!({ "proxy_rsps": [{ "kind": "get_latest_launcher", "get_latest_launcher_rsp": {
            "action": 1, "version": "1.6.0", "zip_package_url": url, "package_size": "117679901"
        } }] });
        assert_eq!(launcher_package_from_response(&response).unwrap(), Pack { url: url.into(), size: 117_679_901 });

        let unchanged = json!({ "proxy_rsps": [{ "kind": "get_latest_launcher", "get_latest_launcher_rsp": {
            "action": 0, "version": "1.6.0", "zip_package_url": "", "package_size": "0"
        } }] });
        assert!(launcher_package_from_response(&unchanged).is_err());
        assert!(launcher_package_from_response(&json!({ "proxy_rsps": [] })).is_err());
    }
}
