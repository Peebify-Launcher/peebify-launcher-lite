// ------------ Neverness to Everness ------------
// Neverness to Everness: an encrypted resource list whose files come from md5-and-size URLs, whole or in blocks.
// Turns it and the launcher runtime feed into the manifest, and answers the install preview and voice pack list.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use futures::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::{json, Value};

use peebify_transfer::Sealed;

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::install::{merge_parts, offline_or, Preview};
use crate::backend::downloads::manifest::{
    Base, Cx, Delta, Entry, Hash, Manifest, Patch, Policy, Publisher, Segment, Source,
};
use crate::backend::downloads::validator::{self, Record, RecordEntry, Triage};
use crate::backend::downloads::{extract, members};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{manifest_key, md5_hex};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;
use crate::backend::{err_response, ok_with};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

const CONTAINER_MAGIC: &[u8] = b"PatcherXML0\0";
const CONTAINER_HEADER_LEN: usize = 16;
const CRYPTO_IV: &[u8; 16] = b"PatcherSDK000000";
const BASE_TAG: &str = "baseTag";
const LAUNCHER_DIR: &str = "NTEGlobal";
const PATCHER_RECORD: &str = "UserData/Patcher/PatcherSDK";
const MAX_LIST_BYTES: u64 = 64 * 1024 * 1024;

const MAX_BRANCH_HOPS: usize = 3;

pub struct Config {
    pub res_version: String,
    pub list_hash: String,
    pub diff_hash: Option<String>,
    pub bases: Vec<String>,
}

// Returns the language a voice pack tag carries, or None for other tags.
pub fn tag_language(tag: &str) -> Option<&'static str> {
    match tag {
        "pakchunk101" => Some("Chinese"),
        "pakchunk102" => Some("English"),
        "pakchunk103" => Some("Japanese"),
        "pakchunk104" => Some("Korean"),
        _ => None,
    }
}

// Returns the profile's resource root URLs without trailing slashes.
fn res_roots(profile: &Value) -> Vec<String> {
    trimmed_urls(game_profiles::endpoint_list(profile, "nteResUrls"))
}

// Drops the trailing slashes of a list of feed URLs.
fn trimmed_urls(urls: Vec<String>) -> Vec<String> {
    urls.into_iter().map(|u| u.trim_end_matches('/').to_string()).collect()
}

// Returns each resource root joined with the branch folder.
fn bases_of(roots: &[String], branch: &str) -> Vec<String> {
    roots.iter().map(|root| format!("{root}/{branch}")).collect()
}

// Returns the profile's feed branch, defaulting to publish_PC.
fn branch(profile: &Value) -> String {
    game_profiles::endpoint(profile, "nteBranch").unwrap_or_else(|| "publish_PC".to_string())
}

// Returns the profile's app id, defaulting to the global one.
fn app_id(profile: &Value) -> String {
    game_profiles::endpoint(profile, "nteAppId").unwrap_or_else(|| "3000001".to_string())
}

// Derives the resource list's AES key from the app id.
fn crypto_key(profile: &Value) -> [u8; 16] {
    let mut key = [b'0'; 16];
    let source = format!("{}@Patcher0", app_id(profile));
    for (slot, byte) in key.iter_mut().zip(source.bytes()) {
        *slot = byte;
    }
    key
}

// Returns the content-addressed URL of a file by its md5 and size.
fn object_url(base: &str, md5: &str, size: u64) -> String {
    let shard = md5.chars().next().unwrap_or('0');
    format!("{base}/Res/{shard}/{md5}.{size}")
}

// Returns the trimmed text inside the first element with the given tag, or None.
fn xml_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

// Returns a quoted attribute value from a tag body, matching only whole attribute names.
fn attribute<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = raw;
    loop {
        let at = rest.find(name)?;
        let after = &rest[at + name.len()..];
        let before_ok = at == 0
            || rest[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        let trimmed = after.trim_start();
        if before_ok && trimmed.starts_with('=') {
            let quoted = trimmed[1..].trim_start();
            let quote = quoted.chars().next()?;
            if quote == '"' || quote == '\'' {
                let end = quoted[1..].find(quote)? + 1;
                return Some(&quoted[1..end]);
            }
        }
        rest = &rest[at + name.len()..];
    }
}

// Returns a required attribute, or an error naming what lacks it.
fn need<'a>(body: &'a str, name: &str, owner: &str) -> Result<&'a str, String> {
    attribute(body, name).ok_or_else(|| format!("{owner} without {name}"))
}

// Returns a required numeric attribute, or an error when missing or not a number.
fn need_number(body: &str, name: &str, owner: &str) -> Result<u64, String> {
    need(body, name, owner)?.trim().parse().map_err(|_| format!("{owner} with a bad {name}"))
}

// Decodes a hex md5 into bytes, or an error naming its owner.
fn md5_bytes(text: &str, owner: &str) -> Result<[u8; 16], String> {
    let mut md5 = [0u8; 16];
    hex::decode_to_slice(text.trim(), &mut md5).map_err(|_| format!("{owner} with a bad md5"))?;
    Ok(md5)
}

#[derive(Debug, PartialEq)]
struct Redirect {
    branch: String,
    roots: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Feed {
    res_version: Option<String>,
    list_hash: Option<String>,
    diff_hash: Option<String>,
    redirect: Option<Redirect>,
}

// Reads the version feed, following branch redirects up to three hops, into the list's config.
pub async fn fetch_config(profile: &Value) -> Result<Config, String> {
    let mut roots = res_roots(profile);
    if roots.is_empty() {
        return Err("no nteResUrls for profile".to_string());
    }
    let mut branch = branch(profile);
    let mut visited = vec![branch.clone()];
    for _ in 0..=MAX_BRANCH_HOPS {
        let bases = bases_of(&roots, &branch);
        let feed = read_feed(&bases).await?;
        match feed.redirect.filter(|r| !visited.contains(&r.branch)) {
            Some(next) => {
                log::info!("nte: the {branch} feed points at branch {}", next.branch);
                branch = next.branch;
                visited.push(branch.clone());
                if !next.roots.is_empty() {
                    roots = next.roots;
                }
            }
            None => {
                return Ok(Config {
                    res_version: feed.res_version.ok_or("NTE config.xml has no ResVersion")?,
                    list_hash: feed.list_hash.ok_or("NTE config.xml has no listHash")?,
                    diff_hash: feed.diff_hash,
                    bases,
                })
            }
        }
    }
    Err("The NTE version feed points from branch to branch without end".to_string())
}

// Reads config.xml from the first base that answers.
async fn read_feed(bases: &[String]) -> Result<Feed, String> {
    let mut last = String::new();
    for base in bases {
        let url = format!("{base}/Version/Windows/config.xml");
        match http::get_text(&url).await {
            Ok(xml) => return Ok(parse_config(&xml)),
            Err(e) => {
                log::warn!("nte: version feed {url} failed: {e}");
                last = e;
            }
        }
    }
    Err(format!("Could not read the NTE version feed: {last}"))
}

// Reads the version, list hash, diff hash and branch redirect out of config.xml.
fn parse_config(xml: &str) -> Feed {
    Feed {
        res_version: xml_value(xml, "ResVersion").filter(|v| !v.is_empty()).map(str::to_string),
        list_hash: xml_value(xml, "listHash").filter(|v| v.len() == 32).map(str::to_lowercase),
        diff_hash: xml_value(xml, "diffHash").filter(|v| v.len() == 32).map(str::to_lowercase),
        redirect: xml_value(xml, "ResConfig").and_then(parse_redirect),
    }
}

// Decodes the base64 ResConfig redirect, keeping a safe branch name and only https roots.
fn parse_redirect(encoded: &str) -> Option<Redirect> {
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    let config: Value = serde_json::from_slice(&raw).ok()?;
    let branch = config["branchName"]
        .as_str()
        .filter(|b| !b.is_empty() && b.len() <= 64 && b.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))?
        .to_string();
    let roots = config["gameResUrl"]
        .as_array()
        .map(|urls| {
            urls.iter()
                .filter_map(Value::as_str)
                .filter(|u| u.starts_with("https://"))
                .map(|u| u.trim_end_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    Some(Redirect { branch, roots })
}

// ------------ Resource List ------------
// Downloads and decrypts the resource list (an AES-wrapped container inside a zip) and parses it into file entries
// tagged with their content group, with the patch list the same zip carries. The last parsed list is cached by its hash.

// Decrypts and inflates a PatcherXML container, failing when its size does not match the header.
pub fn decode_container(raw: &[u8], key: &[u8; 16]) -> Result<Vec<u8>, String> {
    if raw.len() < CONTAINER_HEADER_LEN || !raw.starts_with(CONTAINER_MAGIC) {
        return Err("NTE resource list is not a PatcherXML container".to_string());
    }
    let declared = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]) as usize;

    let mut buffer = raw[CONTAINER_HEADER_LEN..].to_vec();
    if buffer.is_empty() || !buffer.len().is_multiple_of(16) {
        return Err("NTE resource list payload is not block aligned".to_string());
    }
    let plain = Aes128CbcDec::new(key.into(), CRYPTO_IV.into())
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .map_err(|_| "NTE resource list failed to decrypt".to_string())?;

    let mut xml = Vec::new();
    flate2::read::ZlibDecoder::new(plain)
        .take(MAX_LIST_BYTES)
        .read_to_end(&mut xml)
        .map_err(|e| format!("NTE resource list is not valid zlib: {e}"))?;

    if xml.len() != declared {
        return Err(format!(
            "NTE resource list expanded to {} bytes, expected {declared}",
            xml.len()
        ));
    }
    Ok(xml)
}

pub struct ResList {
    pub items: Vec<(String, Entry)>,
    sections: Vec<(String, String)>,
    diffs: Vec<Diff>,
}

impl ResList {
    // Totals bytes and file counts per content group, in list order.
    fn tag_totals(&self) -> Vec<(String, u64, u64)> {
        let mut totals: Vec<(String, u64, u64)> = Vec::new();
        for (tag, entry) in &self.items {
            match totals.iter_mut().find(|t| &t.0 == tag) {
                Some(total) => {
                    total.1 += entry.size;
                    total.2 += 1;
                }
                None => totals.push((tag.clone(), entry.size, 1)),
            }
        }
        totals
    }
}

static RESLIST_CACHE: Mutex<Option<(String, std::time::Instant, Arc<ResList>)>> = Mutex::new(None);
static RESLIST_FETCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const RESLIST_KEPT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

// Returns the cached resource list when it was parsed for the same hash and base.
fn cached_reslist(key: &str) -> Option<Arc<ResList>> {
    RESLIST_CACHE
        .lock()
        .as_ref()
        .filter(|(cached, _, _)| cached == key)
        .map(|(_, _, list)| Arc::clone(list))
}

// Caches the resource list and drops it after ten minutes unless replaced sooner.
fn keep_reslist(key: String, list: Arc<ResList>) {
    let at = std::time::Instant::now();
    *RESLIST_CACHE.lock() = Some((key, at, list));
    host::spawn(async move {
        tokio::time::sleep(RESLIST_KEPT).await;
        let mut cache = RESLIST_CACHE.lock();
        if cache.as_ref().is_some_and(|(_, kept, _)| *kept == at) {
            *cache = None;
        }
    });
}

// Returns the resource list from cache, else downloads it once even when several callers ask.
pub async fn fetch_reslist(profile: &Value, config: &Config) -> Result<Arc<ResList>, String> {
    let bases = &config.bases;
    let first = bases.first().ok_or("no nteResUrls for profile")?;
    let key = format!("{}@{first}", config.list_hash);
    if let Some(list) = cached_reslist(&key) {
        return Ok(list);
    }
    let _flight = RESLIST_FETCH.lock().await;
    if let Some(list) = cached_reslist(&key) {
        return Ok(list);
    }
    let list = Arc::new(download_reslist(profile, config, bases).await?);
    keep_reslist(key, Arc::clone(&list));
    Ok(list)
}

// Downloads and parses the resource list from the first base that serves a valid one.
async fn download_reslist(profile: &Value, config: &Config, bases: &[String]) -> Result<ResList, String> {
    let key = crypto_key(profile);
    let mut last = String::new();

    for base in bases {
        let url = format!(
            "{base}/Version/Windows/version/{}/ResList.bin.zip",
            config.res_version
        );
        let (xml, diffs) = match fetch_reslist_xml(&url, &key, config).await {
            Ok(fetched) => fetched,
            Err(e) => {
                log::warn!("nte: resource list {url} failed: {e}");
                last = e;
                continue;
            }
        };
        let text = String::from_utf8(xml)
            .map_err(|e| format!("NTE resource list is not valid UTF-8: {e}"))?;
        let mut list = parse_reslist(&text, &bases[0])?;
        list.diffs = diffs;
        return Ok(list);
    }

    Err(format!("Could not read the NTE resource list: {last}"))
}

// Fetches the list zip, decodes its list, checks it against the feed's hash and reads its patch list.
async fn fetch_reslist_xml(url: &str, key: &[u8; 16], config: &Config) -> Result<(Vec<u8>, Vec<Diff>), String> {
    let archive = http::get_bytes(url).await?;
    let container = members::read_member(archive.to_vec(), "ResList.bin", MAX_LIST_BYTES)?;
    let xml = decode_container(&container, key)?;
    let got = md5_hex(&xml);
    if got != config.list_hash {
        return Err(format!(
            "NTE resource list digest {got} does not match the {} advertised by config.xml",
            config.list_hash
        ));
    }
    Ok((xml, read_lastdiff(archive.to_vec(), key, config.diff_hash.as_deref())))
}

struct Open {
    tag: String,
    path: String,
    size: u64,
    md5: String,
    blocks: Vec<Segment>,
}

impl Open {
    // Turns a parsed Res into an entry, fetched in blocks when they cover the file, else whole.
    fn finish(mut self, base: &str) -> Result<(String, Entry), String> {
        let md5 = md5_bytes(&self.md5, "NTE resource list has a Res")?;
        let object = object_url(base, &self.md5, self.size).into_boxed_str();
        self.blocks.sort_by_key(|b| b.dst);
        let mut end = 0;
        let covers = self.blocks.iter().all(|b| {
            let contiguous = b.dst == end;
            end += b.size;
            contiguous
        }) && end == self.size;
        let source = match (self.size, covers) {
            (0, _) => Source::Segments { object, parts: Arc::from([]) },
            (_, true) => Source::Segments { object, parts: self.blocks.into() },
            (_, false) => Source::Url(object),
        };
        let entry = Entry { path: self.path.into(), size: self.size, hash: Hash::Md5(md5), source, live: true };
        Ok((self.tag, entry))
    }
}

// Parses the resource list into entries tagged with their group, plus its versioned sections.
pub fn parse_reslist(xml: &str, base: &str) -> Result<ResList, String> {
    let mut tag_stack: Vec<String> = vec![BASE_TAG.to_string()];
    let mut items: Vec<(String, Entry)> = Vec::new();
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut open: Option<Open> = None;
    let mut pak: Option<(String, u64)> = None;

    for (name, body, self_closing, closing) in tags(xml) {
        match (name, closing) {
            ("BaseVersion", false) => {
                let tag = attribute(body, "tag")
                    .map(str::to_string)
                    .unwrap_or_else(|| current_tag(&tag_stack));
                if let Some(version) = attribute(body, "version") {
                    sections.push((version.to_string(), tag.clone()));
                }
                tag_stack.push(tag);
            }
            ("BaseVersion", true) if tag_stack.len() > 1 => {
                tag_stack.pop();
            }
            ("Res", false) => {
                let owner = "NTE resource list has a Res";
                let res = Open {
                    tag: current_tag(&tag_stack),
                    path: normalise(need(body, "filename", owner)?),
                    size: need_number(body, "filesize", owner)?,
                    md5: need(body, "md5", owner)?.to_lowercase(),
                    blocks: Vec::new(),
                };
                if self_closing {
                    items.push(res.finish(base)?);
                } else {
                    open = Some(res);
                }
            }
            ("Block", false) => {
                if let Some(res) = open.as_mut() {
                    let owner = "NTE resource list has a Block";
                    let start = need_number(body, "start", owner)?;
                    res.blocks.push(Segment {
                        src: start,
                        dst: start,
                        size: need_number(body, "size", owner)?,
                        md5: md5_bytes(need(body, "md5", owner)?, owner)?,
                    });
                }
            }
            ("Res", true) => {
                if let Some(res) = open.take() {
                    items.push(res.finish(base)?);
                }
            }
            ("Pak", false) => {
                let owner = "NTE resource list has a Pak";
                pak = Some((need(body, "md5", owner)?.to_lowercase(), need_number(body, "filesize", owner)?));
            }
            ("Pak", true) => pak = None,
            ("Entry", false) => {
                let owner = "NTE resource list has an Entry";
                let (pak_md5, pak_size) = pak.clone().ok_or("NTE resource list has an Entry outside a Pak")?;
                let size = need_number(body, "size", owner)?;
                let md5 = md5_bytes(need(body, "md5", owner)?, owner)?;
                let part = Segment { src: need_number(body, "offset", owner)?, dst: 0, size, md5 };
                let entry = Entry {
                    path: normalise(need(body, "name", owner)?).into(),
                    size,
                    hash: Hash::Md5(md5),
                    source: Source::Segments { object: object_url(base, &pak_md5, pak_size).into(), parts: Arc::from([part]) },
                    live: true,
                };
                items.push((current_tag(&tag_stack), entry));
            }
            _ => {}
        }
    }

    if items.is_empty() {
        return Err("NTE resource list contained no files".to_string());
    }
    Ok(ResList { items, sections, diffs: Vec::new() })
}

// Returns the innermost group tag, or the base tag.
fn current_tag(stack: &[String]) -> String {
    stack
        .last()
        .cloned()
        .unwrap_or_else(|| BASE_TAG.to_string())
}

// Turns a listed path into a relative path with forward slashes.
fn normalise(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches('/').to_string()
}

// Splits XML into tags with their bodies, giving self-closing tags a matching close.
fn tags(xml: &str) -> Vec<(&str, &str, bool, bool)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(open) = xml[at..].find('<') {
        let start = at + open + 1;
        let Some(close) = xml[start..].find('>') else {
            break;
        };
        let end = start + close;
        let raw = &xml[start..end];
        at = end + 1;
        if raw.starts_with('?') || raw.starts_with('!') {
            continue;
        }
        let closing = raw.starts_with('/');
        let self_closing = raw.ends_with('/');
        let inner = raw.trim_start_matches('/').trim_end_matches('/');
        let name_end = inner
            .find(|c: char| c.is_whitespace())
            .unwrap_or(inner.len());
        let name = &inner[..name_end];
        if name.is_empty() {
            continue;
        }
        out.push((name, &inner[name_end..], self_closing, closing));
        if self_closing && !closing {
            out.push((name, "", false, true));
        }
    }
    out
}

// ------------ Launcher Runtime Files ------------
// The global game also needs a few launcher runtime files published on a separate feed (Version.ini plus a manifest).
// Each is a zip of one file, installed with the game; an entry that names no such feed installs the game alone.

// Returns the profile's launcher feed URLs without trailing slashes.
fn launcher_bases(profile: &Value) -> Vec<String> {
    trimmed_urls(game_profiles::endpoint_list(profile, "nteLauncherUrls"))
}

// Parses the launcher manifest into entries, each fetched from a zip of one file.
pub fn parse_launcher_manifest(xml: &str) -> Result<Vec<Entry>, String> {
    let mut base = String::new();
    let mut version = String::new();
    let mut files = Vec::new();

    for (name, body, _, closing) in tags(xml) {
        if closing {
            continue;
        }
        match name {
            "Url" => {
                if let Some(v) = attribute(body, "BaseUrl") {
                    base = v.trim_end_matches('/').to_string();
                }
            }
            "ProductVersion" => {
                if let Some(v) = attribute(body, "Version") {
                    version = v.to_string();
                }
            }
            "File" => {
                let owner = "NTE launcher manifest has a File";
                files.push((
                    normalise(need(body, "Path", owner)?),
                    need_number(body, "Size", owner)?,
                    md5_bytes(need(body, "Checksum", owner)?, owner)?,
                    need_number(body, "ZipSize", owner)?,
                    md5_bytes(need(body, "ZipChecksum", owner)?, owner)?,
                ));
            }
            _ => {}
        }
    }

    if base.is_empty() || version.is_empty() {
        return Err("NTE launcher manifest has no BaseUrl or ProductVersion".to_string());
    }
    if files.is_empty() {
        return Err("NTE launcher manifest listed no files".to_string());
    }
    Ok(files
        .into_iter()
        .map(|(path, size, md5, zip_size, zip_md5)| Entry {
            path: format!("{LAUNCHER_DIR}/{path}").into(),
            size,
            hash: if size == 0 { Hash::None } else { Hash::Md5(md5) },
            source: Source::Zip { url: format!("{base}/{version}/{path}.zip").into(), size: zip_size, hash: Hash::Md5(zip_md5) },
            live: true,
        })
        .collect())
}

// Reads Version.ini and the launcher manifest it names from the first feed that answers, or nothing without a feed.
pub async fn fetch_launcher(profile: &Value) -> Result<Vec<Entry>, String> {
    let bases = launcher_bases(profile);
    if bases.is_empty() {
        log::info!("nte: {} has no launcher feed, so only the game is installed.", game_profiles::profile_id(profile));
        return Ok(Vec::new());
    }

    let mut last = String::new();
    for base in &bases {
        let ini_url = format!("{base}/Version.ini");
        let ini = match http::get_text(&ini_url).await {
            Ok(text) => text,
            Err(e) => {
                log::warn!("nte: launcher feed {ini_url} failed: {e}");
                last = e;
                continue;
            }
        };
        let list_url = crate::backend::system::fs_util::ini_entries(&ini)
            .find(|(_, key, _)| key.eq_ignore_ascii_case("FileListURL"))
            .map(|(_, _, value)| value.to_string())
            .filter(|url| !url.is_empty());
        let Some(list_url) = list_url else {
            log::warn!("nte: launcher feed {ini_url} has no FileListURL");
            last = "NTE launcher Version.ini has no FileListURL".to_string();
            continue;
        };
        match http::get_text(&list_url).await {
            Ok(xml) => return parse_launcher_manifest(&xml),
            Err(e) => {
                log::warn!("nte: launcher manifest {list_url} failed: {e}");
                last = e;
            }
        }
    }
    Err(format!("Could not read the NTE launcher manifest: {last}"))
}

// ------------ Manifest ------------
// The base game, the voice packs picked (all when none are set) and the launcher runtime make up the files.
// An install uses the packs picked now, and repair and clean-up check the groups the install holds.

// Tells whether a group is kept: always the base game, and voice packs when picked.
fn keeps(picked: Option<&[String]>, tag: &str) -> bool {
    tag == BASE_TAG || picked.is_none_or(|list| list.iter().any(|t| t == tag))
}

// Builds the manifest from the kept groups' files plus the launcher runtime, listing the groups.
fn manifest_of(version: String, mirrors: Vec<String>, list: &ResList, launcher: Vec<Entry>, picked: Option<&[String]>) -> Manifest {
    let mut manifest = Manifest { version, mirrors, ..Manifest::default() };
    for (tag, entry) in list.items.iter().filter(|(tag, _)| keeps(picked, tag)) {
        if !manifest.groups.contains(tag) {
            manifest.groups.push(tag.clone());
        }
        manifest.entries.push(entry.clone());
    }
    manifest.entries.extend(launcher);
    manifest
}

// Picks patches that turn recorded files of the kept groups into their new versions.
fn update_patches(list: &ResList, manifest: &Manifest, record: &Record, base: &str) -> Vec<Delta> {
    let files = list.items.iter().filter(|(tag, _)| manifest.groups.contains(tag)).map(|(tag, entry)| (tag.as_str(), entry));
    let chosen = select(&list.diffs, &list.sections, files, record.files(), &record.groups, base);
    if !chosen.deltas.is_empty() || chosen.too_big > 0 {
        log::info!(
            "nte: {} file(s) can be patched with {:.2} GB of patches; {} patch(es) are too large next to their file and are skipped",
            chosen.deltas.len(),
            peebify_transfer::progress::gib(chosen.deltas.iter().map(|d| d.patch.size).sum::<u64>() as f64),
            chosen.too_big
        );
    }
    chosen.deltas
}

// Returns the content groups the install record holds, or None when it holds none.
async fn installed_groups(dir: &Path) -> Option<Vec<String>> {
    let dir = dir.to_path_buf();
    let groups = host::spawn_blocking(move || Record::load(&dir).groups).await.ok()?;
    (!groups.is_empty()).then_some(groups)
}

// Deletes the official launcher's own record of the installed files, returning how many were found.
fn forget_patcher_record(dir: &Path) -> usize {
    let Ok(children) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut forgotten = 0;
    for child in children.flatten() {
        let record = child.path().join(PATCHER_RECORD);
        if !record.is_dir() {
            continue;
        }
        forgotten += 1;
        match std::fs::remove_dir_all(&record) {
            Ok(()) => log::info!("nte: removed {} so the official launcher checks the files again", record.display()),
            Err(e) => log::warn!("nte: could not remove {} ({e}); the official launcher may delete files", record.display()),
        }
    }
    forgotten
}

// Returns the resource version the official launcher's file record names, if it has one.
fn patcher_record_version(dir: &Path) -> Option<String> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|child| {
        let config = std::fs::read_to_string(child.path().join(PATCHER_RECORD).join("config.xml")).ok()?;
        let start = config.find("<ResVersion>")? + "<ResVersion>".len();
        let end = start + config[start..].find("</ResVersion>")?;
        Some(config[start..end].trim().to_string())
    })
}

pub struct Nte;

impl Publisher for Nte {
    // Builds the manifest for the picked or installed groups, with patches for an update.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let config = fetch_config(cx.profile).await?;
            let (list, launcher) = tokio::join!(fetch_reslist(cx.profile, &config), fetch_launcher(cx.profile));
            let (list, launcher) = (list?, launcher?);
            let selected = game_profiles::content_tags(game_profiles::profile_id(cx.profile));
            let picked = match cx.purpose {
                JobKind::Install => selected,
                JobKind::Repair | JobKind::Cleanup => installed_groups(cx.dir).await.or(selected),
            };
            let base = config.bases.first().cloned().unwrap_or_default();
            let mut manifest = manifest_of(config.res_version, config.bases, &list, launcher, picked.as_deref());
            if cx.purpose == JobKind::Install && !list.diffs.is_empty() {
                manifest.deltas = update_patches(&list, &manifest, &validator::recorded(cx.dir).await, &base);
            }
            Ok(manifest)
        })
    }

    // Trusts the files the install record vouches for.
    fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        Triage { trusted: Record::load(dir).triage(dir, files).trusted, ..Triage::default() }
    }

    // Returns the latest resource version from the version feed.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": fetch_config(profile).await?.res_version })) })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Always wants the latest version and keeps install records.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { latest: true, records: true, ..Policy::default() }
    }

    // Writes the version file, then drops the official launcher's file record so it checks the new files itself.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            validator::update_game_config_file(sealed, dir, &manifest.version)?;
            // NetEase's patcher deletes, unread, any file whose recorded version differs from the feed.
            let dir = dir.to_path_buf();
            let _ = host::spawn_blocking(move || forget_patcher_record(&dir)).await;
            Ok(true)
        })
    }

    // Drops the official launcher's file record when it names another version than the one installed.
    fn before_launch(&self, _profile: &Value, root: &Path) {
        let (Some(recorded), Some(installed)) = (patcher_record_version(root), self.installed_version(root)) else {
            return;
        };
        if recorded != installed {
            log::info!("nte: the official launcher's record says {recorded} but {installed} is installed");
            forget_patcher_record(root);
        }
    }
}

// ------------ Install Preview ------------
// The download and install size of the selected voice packs, and the packs on offer.

// Returns the download and install size per picked group and the launcher runtime.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let (config_list, launcher) = tokio::join!(
        async {
            let config = fetch_config(profile).await?;
            let list = fetch_reslist(profile, &config).await?;
            Ok::<_, String>((config, list))
        },
        fetch_launcher(profile),
    );
    let (config, list) = config_list?;
    let launcher = launcher?;

    let wanted = game_profiles::content_tags(game_profiles::profile_id(profile));
    let mut entries: Vec<(String, String, u64, u64)> = list
        .tag_totals()
        .into_iter()
        .filter(|(tag, _, _)| keeps(wanted.as_deref(), tag))
        .map(|(tag, bytes, files)| {
            let label = if tag == BASE_TAG {
                "game files".to_string()
            } else {
                match tag_language(&tag) {
                    Some(language) => format!("{language} voice"),
                    None => "voice pack".to_string(),
                }
            };
            (tag, label, bytes, files)
        })
        .collect();
    let packed: u64 = launcher.iter().map(Entry::fetch_size).sum();
    if !launcher.is_empty() {
        entries.push(("launcher".to_string(), "launcher runtime".to_string(), packed, launcher.len() as u64));
    }

    let chosen = list.items.iter().filter(|(tag, _)| keeps(wanted.as_deref(), tag));
    let game_bytes: u64 = chosen.clone().map(|(_, e)| e.size).sum();
    Ok(Preview {
        version: config.res_version,
        download_bytes: game_bytes + packed,
        install_bytes: game_bytes + launcher.iter().map(|e| e.size).sum::<u64>(),
        file_count: (chosen.count() + launcher.len()) as u64,
        approximate: false,
        parts: merge_parts(&entries),
    })
}

// Returns the voice packs on offer with sizes and whether each is picked.
pub(in crate::backend) async fn get_content_packs(app: &App, args: &[Value]) -> Result<Value, String> {
    let requested = args
        .first()
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if let Some(refusal) = crate::backend::unknown_game_refusal(requested) {
        return Ok(refusal);
    }
    let game_id = match requested {
        Some(id) => id.to_string(),
        None => app.backend().config.active_game_id(),
    };
    let profile = game_profiles::profile(&game_id);
    let profile_id = game_profiles::profile_id(profile).to_string();

    if game_profiles::install_mode(profile) != Some("netease") {
        return Ok(ok_with(
            json!({ "gameId": profile_id, "packs": [], "supported": false }),
        ));
    }
    let config = match fetch_config(profile).await {
        Ok(config) => config,
        Err(e) => return Ok(err_response(offline_or(e).await)),
    };
    let list = match fetch_reslist(profile, &config).await {
        Ok(list) => list,
        Err(e) => return Ok(err_response(offline_or(e).await)),
    };

    let selected = game_profiles::content_tags(&profile_id);
    let packs: Vec<Value> = list
        .tag_totals()
        .into_iter()
        .filter(|(tag, _, _)| tag != BASE_TAG)
        .map(|(tag, bytes, files)| {
            let on = match selected.as_deref() {
                None => true,
                Some(list) => list.contains(&tag),
            };
            json!({
                "tag": tag,
                "language": tag_language(&tag),
                "bytes": bytes,
                "files": files,
                "selected": on
            })
        })
        .collect();

    Ok(ok_with(
        json!({ "gameId": profile_id, "packs": packs, "supported": true }),
    ))
}

// ------------ Patch Updates ------------
// The binary patches published beside the resource list (`lastdiff.bin`), and the deltas an update takes from them: a
// patch is used when the installed file is the recorded old object and the patch is small next to the new file.

const LASTDIFF_MEMBER: &str = "lastdiff.bin";
const MAX_PATCH_SHARE: (u64, u64) = (3, 5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Object {
    md5: [u8; 16],
    size: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Diff {
    old: Object,
    new: Object,
    patch: Object,
    section: Option<String>,
}

// Reads an md5-dot-size object name, or None when either half is malformed.
fn object(text: &str) -> Option<Object> {
    let (md5, size) = text.trim().rsplit_once('.')?;
    let mut bytes = [0u8; 16];
    hex::decode_to_slice(md5, &mut bytes).ok()?;
    Some(Object { md5: bytes, size: size.parse().ok()? })
}

// Parses the patch list into diffs with their voice section, skipping unreadable patches.
fn parse_lastdiff(xml: &str) -> Vec<Diff> {
    let mut section: Option<String> = None;
    let mut diffs = Vec::new();
    let mut bad = 0usize;
    for (name, body, _, closing) in tags(xml) {
        match (name, closing) {
            ("Section", false) => section = Some(attribute(body, "resversion").unwrap_or_default().to_string()),
            ("Section", true) => section = None,
            ("Patch", false) => {
                let read = |name| attribute(body, name).and_then(object);
                match (read("oldfile"), read("newfile"), read("patch")) {
                    (Some(old), Some(new), Some(patch)) if patch.size > 0 => {
                        diffs.push(Diff { old, new, patch, section: section.clone() })
                    }
                    _ => bad += 1,
                }
            }
            _ => {}
        }
    }
    if bad > 0 {
        log::warn!("nte: {bad} patch(es) in lastdiff.bin could not be read and are not used");
    }
    diffs
}

// Decodes and checks the patch list from the list zip, giving no patches on any failure.
fn read_lastdiff(archive: Vec<u8>, key: &[u8; 16], expected: Option<&str>) -> Vec<Diff> {
    let decoded = members::read_member(archive, LASTDIFF_MEMBER, MAX_LIST_BYTES).and_then(|raw| decode_container(&raw, key));
    let xml = match decoded {
        Ok(xml) => xml,
        Err(e) => {
            log::warn!("nte: no patch list, updates download whole files: {e}");
            return Vec::new();
        }
    };
    if let Some(expected) = expected {
        let got = md5_hex(&xml);
        if got != expected {
            log::warn!("nte: the patch list digest {got} does not match the {expected} config.xml gives; patches are not used");
            return Vec::new();
        }
    }
    match String::from_utf8(xml) {
        Ok(text) => parse_lastdiff(&text),
        Err(e) => {
            log::warn!("nte: the patch list is not valid UTF-8 ({e}); patches are not used");
            Vec::new()
        }
    }
}

// Tells whether a patch is at most three fifths of the new file's size.
fn worth_it(patch: u64, size: u64) -> bool {
    patch.saturating_mul(MAX_PATCH_SHARE.1) <= size.saturating_mul(MAX_PATCH_SHARE.0)
}

struct Selection {
    deltas: Vec<Delta>,
    too_big: usize,
}

// Picks a patch for each file whose recorded copy is its old object and whose pack is installed.
fn select<'a>(
    diffs: &[Diff],
    sections: &[(String, String)],
    files: impl IntoIterator<Item = (&'a str, &'a Entry)>,
    recorded: &[RecordEntry],
    installed: &[String],
    base: &str,
) -> Selection {
    let mut selection = Selection { deltas: Vec::new(), too_big: 0 };
    if diffs.is_empty() || recorded.is_empty() {
        return selection;
    }
    let old: HashMap<String, &RecordEntry> = recorded.iter().map(|file| (manifest_key(&file.path), file)).collect();
    let voices: HashMap<&str, &str> = sections.iter().map(|(version, tag)| (version.as_str(), tag.as_str())).collect();
    let mut by_new: HashMap<Object, Vec<&Diff>> = HashMap::new();
    for diff in diffs {
        by_new.entry(diff.new).or_default().push(diff);
    }
    let applies = |diff: &Diff, tag: &str| match diff.section.as_deref() {
        None => true,
        Some(version) => voices.get(version) == Some(&tag) && (installed.is_empty() || installed.iter().any(|t| t == tag)),
    };
    for (tag, entry) in files {
        let Hash::Md5(md5) = entry.hash else {
            continue;
        };
        let Some(was) = old.get(&manifest_key(&entry.path)) else {
            continue;
        };
        let Hash::Md5(was_md5) = Hash::parse(&was.hash) else {
            continue;
        };
        let (new, from) = (Object { md5, size: entry.size }, Object { md5: was_md5, size: was.size });
        if new == from {
            continue;
        }
        let Some(diff) = by_new.get(&new).and_then(|found| found.iter().find(|d| d.old == from && applies(d, tag))) else {
            continue;
        };
        if !worth_it(diff.patch.size, entry.size) {
            selection.too_big += 1;
            continue;
        }
        let patch = &diff.patch;
        selection.deltas.push(Delta::single(
            Patch::whole(object_url(base, &hex::encode(patch.md5), patch.size), patch.size, Hash::Md5(patch.md5)),
            Base::new(entry.path.clone(), from.size, Hash::Md5(from.md5)),
            entry.path.clone(),
            extract::hpatchz_patcher(),
        ));
    }
    selection
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::Source;

    use super::*;

    // ------------ Patch Updates Tests ------------

    const BASE: &str = "https://cdn.example/PC_150";
    const OLD: &str = "d51e240ea0935ae807a6e2bda01705c5";
    const NEW: &str = "2fe7737c5ee0cb465dd214a07d59f372";
    const PATCH: &str = "4b722df4bf5fd4f63b7407734dcabaa1";
    const VOICE_OLD: &str = "e0320e641218a9ecc0fe33a9a0eecae2";
    const VOICE_NEW: &str = "510045ff1a80daf344298da7c3ad2803";
    const VOICE_PATCH: &str = "5566025e41106fc1c36557acf7145fde";

    fn md5(text: &str) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        hex::decode_to_slice(text, &mut bytes).unwrap();
        bytes
    }

    fn entry(path: &str, md5_text: &str, size: u64) -> Entry {
        Entry { path: path.into(), size, hash: Hash::Md5(md5(md5_text)), source: Source::Url("".into()), live: true }
    }

    fn recorded(path: &str, md5_text: &str, size: u64) -> RecordEntry {
        RecordEntry { path: path.to_string(), size, hash: md5_text.to_string(), mtime: Some(1) }
    }

    fn sample() -> String {
        format!(
            r#"<?xml version="1.0" ?>
<PatchList>
	<Patch oldfile="{OLD}.1000" newfile="{NEW}.1100" patch="{PATCH}.100" v="caede9"/>
	<Patch oldfile="{NEW}.1100" newfile="{OLD}.1000" patch="{PATCH}.900" v="caede9">
		<Block index="0" start="0" size="900" md5="{PATCH}"/>
	</Patch>
	<Patch oldfile="broken" newfile="{NEW}.1100" patch="{PATCH}.1" v="x"/>
	<Section resversion="0.104.4">
		<Patch oldfile="{VOICE_OLD}.500" newfile="{VOICE_NEW}.600" patch="{VOICE_PATCH}.50" v="a19166"/>
	</Section>
	<Section resversion="0.103.4"/>
</PatchList>"#
        )
    }

    fn sections() -> Vec<(String, String)> {
        vec![("0.104.4".into(), "pakchunk104".into()), ("0.103.4".into(), "pakchunk103".into())]
    }

    #[test]
    fn the_patch_list_reads_patches_blocks_and_voice_sections() {
        let diffs = parse_lastdiff(&sample());
        assert_eq!(diffs.len(), 3, "the unreadable patch is dropped");
        assert_eq!(diffs[0].old, Object { md5: md5(OLD), size: 1000 });
        assert_eq!(diffs[0].new, Object { md5: md5(NEW), size: 1100 });
        assert_eq!(diffs[0].patch, Object { md5: md5(PATCH), size: 100 });
        assert_eq!(diffs[0].section, None);
        assert_eq!(diffs[1].patch.size, 900);
        assert_eq!(diffs[1].section, None, "blocks inside a patch do not open a section");
        assert_eq!(diffs[2].section.as_deref(), Some("0.104.4"));
        assert!(parse_lastdiff("not xml").is_empty());
    }

    #[test]
    fn a_patch_is_used_when_the_recorded_file_is_its_old_object() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("Paks/a.pak", NEW, 1100), entry("Paks/b.pak", NEW, 1100), entry("Paks/c.pak", NEW, 1100)];
        let record = [recorded("paks/A.pak", OLD, 1000), recorded("Paks/b.pak", OLD, 999), recorded("Paks/c.pak", NEW, 1100)];
        let listed = files.iter().map(|e| ("baseTag", e));
        let chosen = select(&diffs, &sections(), listed, &record, &[], BASE);
        assert_eq!(chosen.deltas.len(), 1, "only the file whose recorded md5 and size match the old object");
        let delta = &chosen.deltas[0];
        assert_eq!(delta.outputs, vec![Box::<str>::from("Paks/a.pak")]);
        assert_eq!(delta.bases, vec![Base::new("Paks/a.pak", 1000, Hash::Md5(md5(OLD)))]);
        assert_eq!(delta.patch, Patch::whole(format!("{BASE}/Res/4/{PATCH}.100"), 100, Hash::Md5(md5(PATCH))));
    }

    #[test]
    fn a_patch_over_sixty_percent_of_the_new_file_is_not_used() {
        assert!(worth_it(60, 100));
        assert!(!worth_it(61, 100));
        assert!(worth_it(0, 0));
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", OLD, 1000)];
        let chosen = select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", NEW, 1100)], &[], BASE);
        assert!(chosen.deltas.is_empty());
        assert_eq!(chosen.too_big, 1);
    }

    #[test]
    fn no_record_or_no_patch_list_gives_no_delta() {
        let diffs = parse_lastdiff(&sample());
        let files = [entry("a.pak", NEW, 1100)];
        assert!(select(&diffs, &[], files.iter().map(|e| ("baseTag", e)), &[], &[], BASE).deltas.is_empty());
        assert!(select(&[], &[], files.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", OLD, 1000)], &[], BASE).deltas.is_empty());
        let unhashed = [Entry { hash: Hash::None, ..entry("a.pak", NEW, 1100) }];
        assert!(select(&diffs, &[], unhashed.iter().map(|e| ("baseTag", e)), &[recorded("a.pak", OLD, 1000)], &[], BASE).deltas.is_empty());
    }

    #[test]
    fn voice_section_patches_apply_only_to_their_installed_voice_pack() {
        let diffs = parse_lastdiff(&sample());
        let voice = entry("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_NEW, 600);
        let record = [recorded("TagPatchPaks/pakchunk104-Windows_0_P.pak", VOICE_OLD, 500)];
        let run = |tag: &'static str, installed: &[String]| select(&diffs, &sections(), [(tag, &voice)], &record, installed, BASE).deltas.len();
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk104".into()]), 1);
        assert_eq!(run("pakchunk104", &[]), 1, "a record without groups still matches by tag");
        assert_eq!(run("pakchunk104", &["baseTag".into(), "pakchunk103".into()]), 0, "the pack is not installed");
        assert_eq!(run("pakchunk103", &[]), 0, "the section belongs to another pack");
        assert_eq!(run("baseTag", &[]), 0);
        assert_eq!(select(&diffs, &[], [("pakchunk104", &voice)], &record, &[], BASE).deltas.len(), 0, "an unknown section is never used");
    }

    #[test]
    fn a_patch_object_sits_beside_the_game_files() {
        assert_eq!(object_url(BASE, PATCH, 67985333), format!("{BASE}/Res/4/{PATCH}.67985333"));
        assert_eq!(object(&format!("{PATCH}.67985333")), Some(Object { md5: md5(PATCH), size: 67985333 }));
        assert_eq!(object("nodot"), None);
        assert_eq!(object(&format!("{PATCH}.x")), None);
    }
}

#[cfg(test)]
mod nte_tests {
    use super::*;

    // ------------ Neverness to Everness Tests ------------
    // The resource list read into whole files, blocks written in place and pak ranges, update patches, the launcher
    // feed, and branch redirects.

    const BASE: &str = "https://cdn.example/publish_PC";
    const MD5_A: &str = "0cc175b9c0f1b6a831c399e269772661";
    const MD5_B: &str = "92eb5ffee6ae2fec3ad71c777531578f";

    fn parsed(xml: &str) -> Vec<(String, Entry)> {
        parse_reslist(xml, BASE).unwrap().items
    }

    #[test]
    fn files_belong_to_the_group_they_are_listed_in_not_the_one_they_are_nested_in() {
        let xml = format!(
            r#"<ResList version="7">
            <Res filename="Base/a.pak" filesize="1" md5="{MD5_A}"/>
            <BaseVersion>
                <Res filename="Base/b.pak" filesize="2" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="baseTag">
                <Res filename="Base/c.pak" filesize="3" md5="{MD5_A}"/>
            </BaseVersion>
            <BaseVersion tag="pakchunk102">
                <Res filename="Voice/en.pak" filesize="4" md5="{MD5_A}"/>
                <BaseVersion>
                    <Res filename="Voice/en2.pak" filesize="5" md5="{MD5_A}"/>
                </BaseVersion>
            </BaseVersion>
        </ResList>"#
        );
        let list = parse_reslist(&xml, BASE).unwrap();
        let tagged: Vec<(&str, &str)> = list.items.iter().map(|(tag, e)| (&*e.path, tag.as_str())).collect();
        assert_eq!(
            tagged,
            vec![
                ("Base/a.pak", BASE_TAG),
                ("Base/b.pak", BASE_TAG),
                ("Base/c.pak", BASE_TAG),
                ("Voice/en.pak", "pakchunk102"),
                ("Voice/en2.pak", "pakchunk102"),
            ]
        );
        assert_eq!(list.tag_totals(), vec![(BASE_TAG.to_string(), 6, 3), ("pakchunk102".to_string(), 9, 2)]);

        let picks = |picked: Option<&[String]>| manifest_of("7".into(), vec![], &list, vec![], picked);
        let all = picks(None);
        assert_eq!(
            (all.entries.len(), all.groups.as_slice()),
            (5, &[BASE_TAG.to_string(), "pakchunk102".to_string()][..])
        );
        let base_only = picks(Some(&[]));
        assert_eq!((base_only.entries.len(), base_only.groups.as_slice()), (3, &[BASE_TAG.to_string()][..]));
    }

    #[test]
    fn an_update_patches_recorded_files_of_the_packs_it_keeps() {
        let xml = format!(
            r#"<ResList version="2">
            <Res filename="a.pak" filesize="10" md5="{MD5_B}"/>
            <BaseVersion version="0.102.4" tag="pakchunk102">
                <Res filename="v.pak" filesize="10" md5="{MD5_B}"/>
            </BaseVersion>
        </ResList>"#
        );
        let mut list = parse_reslist(&xml, BASE).unwrap();
        assert_eq!(list.sections, vec![("0.102.4".to_string(), "pakchunk102".to_string())]);
        list.diffs = super::parse_lastdiff(&format!(
            r#"<PatchList><Patch oldfile="{MD5_A}.8" newfile="{MD5_B}.10" patch="{MD5_A}.2"/>
            <Section resversion="0.102.4"><Patch oldfile="{MD5_A}.9" newfile="{MD5_B}.10" patch="{MD5_B}.3"/></Section></PatchList>"#
        ));
        let record: Record = serde_json::from_value(json!({
            "format": "test", "version": "1", "groups": [BASE_TAG, "pakchunk102"],
            "files": [{ "path": "a.pak", "size": 8, "hash": MD5_A }, { "path": "v.pak", "size": 9, "hash": MD5_A }]
        }))
        .unwrap();
        let outputs = |picked: Option<&[String]>| {
            let manifest = manifest_of("2".into(), vec![], &list, vec![], picked);
            update_patches(&list, &manifest, &record, BASE).into_iter().flat_map(|d| d.outputs).collect::<Vec<_>>()
        };
        assert_eq!(outputs(None), vec![Box::<str>::from("a.pak"), "v.pak".into()]);
        assert_eq!(outputs(Some(&[])), vec![Box::<str>::from("a.pak")], "a pack the update drops gets no patch");
        assert!(update_patches(&list, &manifest_of("2".into(), vec![], &list, vec![], None), &Record::default(), BASE)
            .is_empty());
    }

    #[test]
    fn a_list_becomes_whole_files_blocks_written_in_place_and_ranges_of_a_pak() {
        let xml = format!(
            r#"<ResList version="1">
            <Res filename="whole.bin" filesize="10" md5="{MD5_A}"/>
            <Res filename="empty.bin" filesize="0" md5="{MD5_A}"/>
            <Res filename="blocks.pak" filesize="10" md5="{MD5_A}">
                <Block start="5" size="5" md5="{MD5_B}"/>
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Res filename="gap.pak" filesize="10" md5="{MD5_A}">
                <Block start="0" size="5" md5="{MD5_A}"/>
            </Res>
            <Pak md5="{MD5_B}" filesize="1000">
                <Entry name="\Content\x.uasset" offset="40" size="7" md5="{MD5_A}"/>
            </Pak>
        </ResList>"#
        );
        let sources: Vec<Source> = parsed(&xml).into_iter().map(|(_, e)| e.source).collect();
        let whole = format!("{BASE}/Res/0/{MD5_A}.10");
        assert_eq!(sources[0], Source::Url(whole.clone().into()));
        assert!(matches!(&sources[1], Source::Segments { parts, .. } if parts.is_empty()));
        match &sources[2] {
            Source::Segments { object, parts } => {
                assert_eq!(**object, *whole);
                assert_eq!(
                    parts.iter().map(|p| (p.src, p.dst, p.size)).collect::<Vec<_>>(),
                    vec![(0, 0, 5), (5, 5, 5)]
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(sources[3], Source::Url(whole.into()), "blocks that leave a gap fall back to the whole file");
        let Source::Segments { object, parts } = &sources[4] else { panic!() };
        assert_eq!(**object, *format!("{BASE}/Res/9/{MD5_B}.1000"));
        assert_eq!((parts[0].src, parts[0].dst, parts[0].size), (40, 0, 7));
        assert_eq!(&*parsed(&xml)[4].1.path, "Content/x.uasset");
    }

    #[test]
    fn the_launcher_feed_lists_one_zip_per_runtime_file() {
        let xml = format!(
            r#"<Manifest><Url BaseUrl="https://dl.example/launcher/"/><ProductVersion Version="2.1"/>
            <File Path="bin\cef.dll" Size="9" Checksum="{MD5_A}" ZipSize="4" ZipChecksum="{MD5_B}"/>
            <File Path="qml/Flat/plugins.qmltypes" Size="0" Checksum="{MD5_A}" ZipSize="158" ZipChecksum="{MD5_B}"/></Manifest>"#
        );
        let files = parse_launcher_manifest(&xml).unwrap();
        assert_eq!(&*files[0].path, "NTEGlobal/bin/cef.dll");
        assert_eq!(files[0].url(), "https://dl.example/launcher/2.1/bin/cef.dll.zip");
        assert_eq!((files[0].size, files[0].fetch_size()), (9, 4));
        assert_eq!(files[0].hash, Hash::Md5(md5_bytes(MD5_A, "test").unwrap()));
        assert_eq!(files[1].hash, Hash::None, "an empty runtime file is checked by size, its listed checksum is wrong");
        assert!(parse_launcher_manifest("<Manifest/>").is_err());
    }

    #[test]
    fn a_pinned_container_still_decodes() {
        let raw = hex::decode(
            "50617463686572584d4c300017000000f396f7631f828281094c269cf67fd3ee745c86fb8d0e846fcf1e681eca909320",
        )
        .unwrap();
        assert_eq!(decode_container(&raw, &[0x11; 16]).unwrap(), b"<ResourceList kat='1'/>".to_vec());
        assert!(decode_container(&raw, &[0x12; 16]).is_err());
    }

    fn encoded(json: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(json)
    }

    #[test]
    fn an_old_branch_points_at_the_one_now_published() {
        let config = encoded(
            r#"{"appVersion":"0.0","gameResUrl":["https://ntecdn1.perfectworld.com/clientRes","https://ntecdn2.perfectworld.com/clientRes/"],"branchName":"PC_140","appId":"3000001"}"#,
        );
        let xml = format!(
            "<config><ResVersion>1.3.10</ResVersion><ResConfig>{config}</ResConfig><Extra><listHash>{MD5_A}</listHash></Extra></config>"
        );
        let feed = parse_config(&xml);
        assert_eq!(feed.res_version.as_deref(), Some("1.3.10"));
        assert_eq!(feed.list_hash.as_deref(), Some(MD5_A));
        assert_eq!(
            feed.redirect,
            Some(Redirect {
                branch: "PC_140".into(),
                roots: vec![
                    "https://ntecdn1.perfectworld.com/clientRes".into(),
                    "https://ntecdn2.perfectworld.com/clientRes".into()
                ],
            })
        );
        assert_eq!(
            bases_of(&feed.redirect.unwrap().roots, "PC_140"),
            vec![
                "https://ntecdn1.perfectworld.com/clientRes/PC_140".to_string(),
                "https://ntecdn2.perfectworld.com/clientRes/PC_140".to_string()
            ]
        );
    }

    #[test]
    fn the_published_branch_has_no_redirect_and_bad_ones_are_ignored() {
        let feed = parse_config(&format!(
            "<config><ResVersion>1.4.5</ResVersion><listHash>{MD5_B}</listHash><diffHash>{MD5_A}</diffHash></config>"
        ));
        assert_eq!(
            feed,
            Feed {
                res_version: Some("1.4.5".into()),
                list_hash: Some(MD5_B.into()),
                diff_hash: Some(MD5_A.into()),
                redirect: None
            }
        );
        for json in [
            r#"{"branchName":"../../etc"}"#,
            r#"{"branchName":""}"#,
            r#"{"gameResUrl":["https://x.example"]}"#,
        ] {
            assert_eq!(parse_redirect(&encoded(json)), None, "{json}");
        }
        assert_eq!(parse_redirect("not base64!"), None);
        let insecure =
            parse_redirect(&encoded(r#"{"branchName":"PC_150","gameResUrl":["http://x.example/clientRes"]}"#)).unwrap();
        assert!(insecure.roots.is_empty(), "only https roots are taken");
        assert_eq!(
            parse_config("<config/>"),
            Feed { res_version: None, list_hash: None, diff_hash: None, redirect: None }
        );
    }

    #[tokio::test]
    async fn an_entry_without_a_launcher_feed_installs_the_game_alone() {
        let china = crate::backend::library::game_profiles::profile("nte-cn");
        assert_eq!(fetch_launcher(china).await, Ok(Vec::new()));
        assert_eq!(app_id(china), "1289");
        assert_eq!(&crypto_key(china)[..13], b"1289@Patcher0");
    }

    #[test]
    fn only_the_official_launchers_file_record_is_forgotten() {
        let dir = crate::backend::system::fs_util::TempDir::new("nte-patcher-record");
        dir.write("NTEGlobal/UserData/Patcher/PatcherSDK/config.xml", b"<config/>");
        dir.write("NTEGlobal/UserData/Patcher/PatcherSDK/tmp/client.xml", b"x");
        dir.write("NTEGlobal/UserData/Config/Config.ini", b"x");
        dir.write("NTEGlobal/UserData/Log/Patcher/log/PC_150.log", b"x");
        dir.write("Client/WindowsNoEditor/HT/Binaries/Win64/HTGame.exe", b"x");
        assert_eq!(forget_patcher_record(dir.path()), 1);
        let root = dir.path();
        assert!(!root.join("NTEGlobal/UserData/Patcher/PatcherSDK").exists());
        assert!(root.join("NTEGlobal/UserData/Patcher").is_dir());
        assert!(root.join("NTEGlobal/UserData/Config/Config.ini").is_file());
        assert!(root.join("NTEGlobal/UserData/Log/Patcher/log/PC_150.log").is_file());
        assert!(root.join("Client/WindowsNoEditor/HT/Binaries/Win64/HTGame.exe").is_file());
        assert_eq!(forget_patcher_record(dir.path()), 0);
        assert_eq!(forget_patcher_record(&root.join("missing")), 0);
    }

    #[test]
    fn a_launch_forgets_only_a_record_of_another_version() {
        let dir = crate::backend::system::fs_util::TempDir::new("nte-stale-record");
        let config = "NTEGlobal/UserData/Patcher/PatcherSDK/config.xml";
        dir.write("launcherDownloadConfig.json", br#"{ "version": "1.5.8" }"#);
        dir.write(config, b"<config>\n    <ResVersion>1.5.8</ResVersion>\n</config>");
        assert_eq!(patcher_record_version(dir.path()).as_deref(), Some("1.5.8"));
        Nte.before_launch(&Value::Null, dir.path());
        assert!(dir.path().join(config).is_file());

        dir.write(config, b"<config>\n    <ResVersion>1.5.5</ResVersion>\n</config>");
        Nte.before_launch(&Value::Null, dir.path());
        assert!(!dir.path().join("NTEGlobal/UserData/Patcher/PatcherSDK").exists());
        assert_eq!(patcher_record_version(dir.path()), None);
        Nte.before_launch(&Value::Null, dir.path());
    }
}
