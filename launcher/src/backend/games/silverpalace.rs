// ------------ Silver Palace ------------
// Silver Palace on Happy Elements' CDN: the launch server, behind its Lys envelope, names the build and its file list,
// an AES-wrapped JSON of every file with its MD5 and CDN path. Also the installed version and the publisher.

use std::path::{Path, PathBuf};

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use base64::Engine;
use futures::future::BoxFuture;
use ring::rand::SecureRandom;
use ring::{aead, agreement, digest, hmac, rand};
use serde_json::{json, Value};

use crate::backend::downloads::install::{resource_list_preview, Preview};
use crate::backend::downloads::manifest::{json_u64, Cx, Entry, Hash, Manifest, Policy, Publisher};
use crate::backend::library::game_profiles::{self, required_str};
use crate::backend::library::launch::local_game_version_at;
use crate::backend::library::news::{article, as_i64, as_str, envelope, local_month_day, slide, MAX_ITEMS, MAX_SLIDES};
use crate::backend::system::fs_util::{self, md5_hex};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

pub const VERSION_FILE: [&str; 3] = ["SDKGamedata", "Version", "game.conf.dat"];
const GAME_DATA_PATH: &str = "/api/v2/launch/getGameDataV7";
const LAUNCH_SERVICE: &str = "launch-server";
const LIST_KEY: &[u8; 24] = b"vs0U9Jo1Iz3TpEfnTORHm7Eh";
const LIST_IV: &[u8; 16] = b"1aORFg5tC2AT5MBM";
const GAME_DATA_TTL: std::time::Duration = std::time::Duration::from_secs(300);

type Aes192CbcDec = cbc::Decryptor<aes::Aes192>;
type Aes192CbcEnc = cbc::Encryptor<aes::Aes192>;

static GAME_DATA_CACHE: http::TtlCache<Value> = http::TtlCache::new(GAME_DATA_TTL, 2);

// ------------ Launch Server ------------
// getGameDataV7 names the current build, the file list's path and MD5, and the CDN hosts that serve it. Every call
// to the launch server travels inside the publisher's Lys envelope (below).

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    pub version: String,
    pub list_path: String,
    pub list_md5: String,
    pub cdns: Vec<String>,
}

// Returns the launch server's addresses, the main one first, keeping https ones.
fn api_urls(profile: &Value) -> Vec<String> {
    game_profiles::endpoint_list(profile, "spApiUrls")
        .into_iter()
        .map(|url| url.trim_end_matches('/').to_string())
        .filter(|url| url.starts_with("https://"))
        .collect()
}

// Asks the launch server for the current build, trying each address in turn, from a five-minute cache unless fresh.
async fn game_data(profile: &Value, fresh: bool) -> Result<Value, String> {
    let id = game_profiles::profile_id(profile);
    if !fresh {
        if let Some(data) = GAME_DATA_CACHE.get(id) {
            return Ok(data);
        }
    }
    let body = json!({
        "appId": required_str(profile, "spAppId")?,
        "baseVersion": "",
        "clientIp": "",
        "env": "",
        "launchPlatform": required_str(profile, "spPlatform")?,
        "region": "",
    });
    let urls = api_urls(profile);
    if urls.is_empty() {
        return Err(format!("{} has no launch server configured.", game_profiles::display_name(profile)));
    }
    let mut last = String::new();
    for api in &urls {
        match lys_post(api, GAME_DATA_PATH, LAUNCH_SERVICE, &body).await {
            Ok(data) => {
                GAME_DATA_CACHE.set(id, data.clone());
                return Ok(data);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

// Reads a CDN path the feed gives, refusing an absolute address or one that climbs out of the host.
fn cdn_path(raw: &str) -> Option<&str> {
    let path = raw.trim();
    let plain = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains("://")
        && !path.contains('\\')
        && !path.split('/').any(|part| part.is_empty() || part == "." || part == "..");
    plain.then_some(path)
}

// Returns the text when it is an MD5 of 32 hex characters, in lower case.
fn md5_text(raw: Option<&Value>) -> Option<String> {
    let text = raw?.as_str()?.trim();
    (text.len() == 32 && text.chars().all(|c| c.is_ascii_hexdigit())).then(|| text.to_ascii_lowercase())
}

// Reads the build, its file list and CDN hosts from a getGameDataV7 reply, refusing one that lacks any of them.
pub fn build_from(data: &Value) -> Result<Build, String> {
    let version = data
        .pointer("/version/current")
        .and_then(fs_util::json_version)
        .ok_or("the launch server named no current version")?;
    let list = data.get("fileListManifest").ok_or("the launch server named no file list")?;
    let list_path = list
        .get("manifestFileUrl")
        .and_then(Value::as_str)
        .and_then(cdn_path)
        .ok_or("the launch server's file list has no usable path")?
        .to_string();
    let list_md5 = md5_text(list.get("manifestFileMd5")).ok_or("the launch server's file list has no usable MD5")?;
    let cdns: Vec<String> = data
        .get("mainPackageCdnNodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|cdn| cdn.trim().trim_end_matches('/').to_string())
        .filter(|cdn| cdn.starts_with("https://") && cdn.len() > "https://".len())
        .collect();
    if cdns.is_empty() {
        return Err("the launch server named no https download host".to_string());
    }
    Ok(Build { version, list_path, list_md5, cdns })
}

// Fetches and reads the current build from the launch server.
pub async fn fetch_build(profile: &Value, fresh: bool) -> Result<Build, String> {
    build_from(&game_data(profile, fresh).await?)
}

// ------------ Lys Envelope ------------
// Every /api/v2 call travels in the launch server's envelope: a fresh P-256 key agreed with the server's key, SHA-256
// of the shared secret as an AES-256-GCM key for the body and the reply, and an HMAC-SHA256 signature over the request.

const LAUNCH_SERVER_KEY: &str = concat!(
    "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEQ8VBykKJbU402qE1GM6+3Z7D4P+PDhuzi9ibuJzpNXCtsThy+I4c5DQh",
    "zA9OkjWq3QU+4TFoXU3f4lluzsACPg==",
);
const LYS_SIGN_KEY: &[u8] = b"dnMwVTlKbzFJejNUcEVmblRPUkhtN0Vo";
const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const GCM_NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;

struct LysSession {
    key: [u8; 32],
    client_pub: String,
}

// Posts a JSON body to a Lys-protected endpoint of the launch server and returns the reply's decrypted data.
async fn lys_post(base: &str, path: &str, service: &str, body: &Value) -> Result<Value, String> {
    let session = open_session(server_key(service)?)?;
    let plain = serde_json::to_vec(body).map_err(|e| format!("Could not encode the Lys request: {e}"))?;
    let sealed = seal(&session.key, random_nonce()?, &plain)?;
    let timestamp = unix_secs().to_string();
    let nonce = uuid::Uuid::new_v4().to_string();
    let signature = lys_sign(service, &timestamp, &nonce, &sealed);
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let response = http::client()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Lys-Service", service)
        .header("Lys-Client-Pub", session.client_pub.as_str())
        .header("Lys-Timestamp", timestamp.as_str())
        .header("Lys-Nonce", nonce.as_str())
        .header("Lys-Sign", signature)
        .header("lys-request-base64encoded", "true")
        .body(base64::engine::general_purpose::STANDARD.encode(&sealed))
        .send()
        .await
        .map_err(|e| format!("Request error: {}", http::describe(&e)))?;
    let status = response.status().as_u16();
    let bytes = http::read_capped(response, &url).await?;
    let reply: Value = serde_json::from_slice(&bytes)
        .map_err(|_| format!("HTTP {status} for {url}: {}", String::from_utf8_lossy(&bytes[..bytes.len().min(300)])))?;
    open_reply(&session.key, &reply).map_err(|e| format!("HTTP {status} for {url}: {e}"))
}

// Returns the server key that belongs to a Lys service name.
fn server_key(service: &str) -> Result<&'static str, String> {
    match service {
        LAUNCH_SERVICE => Ok(LAUNCH_SERVER_KEY),
        _ => Err(format!("No Lys server key is known for the service \"{service}\".")),
    }
}

// Starts a session: a fresh P-256 key agreed with the server's key, giving the AES key and the client key header.
fn open_session(server_spki_b64: &str) -> Result<LysSession, String> {
    let server_spki = base64::engine::general_purpose::STANDARD
        .decode(server_spki_b64)
        .map_err(|_| "The Lys server key is not base64.".to_string())?;
    let server_point = spki_point(&server_spki)?;
    let rng = rand::SystemRandom::new();
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| "Could not make a P-256 key.".to_string())?;
    let public = private.compute_public_key().map_err(|_| "Could not read the P-256 public key.".to_string())?;
    let client_pub = base64::engine::general_purpose::STANDARD.encode(spki(public.as_ref()));
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, server_point);
    let key = agreement::agree_ephemeral(private, &peer, session_key)
        .map_err(|_| "The Lys key agreement failed.".to_string())?;
    Ok(LysSession { key, client_pub })
}

// Derives the AES-256 key from an ECDH shared secret, which is its SHA-256.
fn session_key(shared: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    key.copy_from_slice(digest::digest(&digest::SHA256, shared).as_ref());
    key
}

// Wraps an uncompressed P-256 point in the SubjectPublicKeyInfo the server reads.
fn spki(point: &[u8]) -> Vec<u8> {
    let mut der = SPKI_PREFIX.to_vec();
    der.extend_from_slice(point);
    der
}

// Returns the uncompressed point inside a P-256 SubjectPublicKeyInfo.
fn spki_point(der: &[u8]) -> Result<&[u8], String> {
    match der.strip_prefix(&SPKI_PREFIX[..]) {
        Some(point) if point.len() == 65 && point[0] == 4 => Ok(point),
        _ => Err("The Lys server key is not an uncompressed P-256 key.".to_string()),
    }
}

// Returns twelve random bytes for an AES-GCM nonce.
fn random_nonce() -> Result<[u8; GCM_NONCE_LEN], String> {
    let mut nonce = [0u8; GCM_NONCE_LEN];
    rand::SystemRandom::new().fill(&mut nonce).map_err(|_| "Could not draw a random nonce.".to_string())?;
    Ok(nonce)
}

// Encrypts bytes under the session key, laid out as nonce, ciphertext and tag.
fn seal(key: &[u8; 32], nonce: [u8; GCM_NONCE_LEN], plain: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = gcm_key(key)?;
    let mut sealed = Vec::with_capacity(GCM_NONCE_LEN + plain.len() + GCM_TAG_LEN);
    sealed.extend_from_slice(&nonce);
    let mut text = plain.to_vec();
    cipher
        .seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::empty(), &mut text)
        .map_err(|_| "Could not encrypt the Lys request.".to_string())?;
    sealed.extend_from_slice(&text);
    Ok(sealed)
}

// Decrypts a base64 payload laid out as nonce, ciphertext and tag.
fn open(key: &[u8; 32], payload_b64: &str) -> Result<Vec<u8>, String> {
    let mut sealed = base64::engine::general_purpose::STANDARD
        .decode(payload_b64.trim())
        .map_err(|_| "The Lys reply payload is not base64.".to_string())?;
    if sealed.len() < GCM_NONCE_LEN + GCM_TAG_LEN {
        return Err("The Lys reply payload is too short.".to_string());
    }
    let mut nonce = [0u8; GCM_NONCE_LEN];
    nonce.copy_from_slice(&sealed[..GCM_NONCE_LEN]);
    let plain = gcm_key(key)?
        .open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::empty(), &mut sealed[GCM_NONCE_LEN..])
        .map_err(|_| "The Lys reply did not decrypt.".to_string())?;
    Ok(plain.to_vec())
}

// Returns the AES-256-GCM key for a session key.
fn gcm_key(key: &[u8; 32]) -> Result<aead::LessSafeKey, String> {
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| "Bad Lys session key.".to_string())?;
    Ok(aead::LessSafeKey::new(unbound))
}

// Returns the Lys-Sign value: hex HMAC-SHA256 of service, time, nonce and the hex SHA-256 of the sealed body.
fn lys_sign(service: &str, timestamp: &str, nonce: &str, sealed: &[u8]) -> String {
    let body_hash = hex::encode(digest::digest(&digest::SHA256, sealed).as_ref());
    let message = format!("{service}\n{timestamp}\n{nonce}\n{body_hash}");
    hex::encode(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, LYS_SIGN_KEY), message.as_bytes()).as_ref())
}

// Returns the seconds since the Unix epoch.
fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// Checks a reply's code and decrypts its payload from the ret or data field.
fn open_reply(key: &[u8; 32], reply: &Value) -> Result<Value, String> {
    let code = reply["code"].as_i64();
    let payload = [&reply["ret"], &reply["data"]].into_iter().filter_map(Value::as_str).find(|s| !s.is_empty());
    let payload = match (code, payload) {
        (Some(0), Some(payload)) => payload,
        _ => return Err(format!("the server refused the request: {}", snippet(reply))),
    };
    let plain = open(key, payload)?;
    serde_json::from_slice(&plain).map_err(|e| format!("the Lys reply is not JSON: {e}"))
}

// Returns the first 300 characters of a reply, for error messages.
fn snippet(reply: &Value) -> String {
    reply.to_string().chars().take(300).collect()
}

// ------------ File List ------------
// The file list is {"encryptData": base64} under AES-192-CBC with a fixed key, and holds {version, files: [{file_path,
// size, full_md5, url}]}; each url is already percent-encoded and relative to any of the build's CDN hosts.

// Decrypts the file list's text into its JSON.
pub fn decrypt_list(raw: &[u8]) -> Result<Value, String> {
    let wrapper: Value =
        serde_json::from_slice(raw).map_err(|e| format!("the file list is not the JSON wrapper it should be: {e}"))?;
    let data = wrapper.get("encryptData").and_then(Value::as_str).ok_or("the file list has no encryptData")?;
    let mut buffer = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|e| format!("the file list's encryptData is not base64: {e}"))?;
    if buffer.is_empty() || !buffer.len().is_multiple_of(16) {
        return Err("the file list's encryptData is not block aligned".to_string());
    }
    let plain = Aes192CbcDec::new(LIST_KEY.into(), LIST_IV.into())
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .map_err(|_| "the file list failed to decrypt".to_string())?;
    serde_json::from_slice(plain).map_err(|e| format!("the decrypted file list is not JSON: {e}"))
}

// Normalises a listed path to forward slashes, rejecting empty, dot or parent parts.
fn listed_path(raw: &str) -> Option<String> {
    let path = raw.trim().trim_start_matches(['/', '\\']).replace('\\', "/");
    (!path.is_empty() && !path.split('/').any(|part| part.is_empty() || part == "." || part == "..")).then_some(path)
}

// Turns the decrypted file list into entries on the first CDN host, failing when an item is malformed or none is left.
pub fn entries_from(list: &Value, cdn: &str) -> Result<Vec<Entry>, String> {
    let files = list.get("files").and_then(Value::as_array).ok_or("the file list has no files")?;
    let mut entries = Vec::with_capacity(files.len());
    for file in files {
        let raw_path = file.get("file_path").and_then(Value::as_str).unwrap_or("");
        let path = listed_path(raw_path).ok_or_else(|| format!("the file list names an unsafe path ({raw_path:?})"))?;
        let md5 = md5_text(file.get("full_md5")).ok_or_else(|| format!("the file list has no MD5 for {path}"))?;
        let size = json_u64(file.get("size")).ok_or_else(|| format!("the file list has no size for {path}"))?;
        let url = file
            .get("url")
            .and_then(Value::as_str)
            .and_then(cdn_path)
            .ok_or_else(|| format!("the file list has no usable address for {path}"))?;
        entries.push(Entry::new(path, size, Hash::parse(&md5), format!("{cdn}/{url}")));
    }
    if entries.is_empty() {
        return Err("the file list is empty".to_string());
    }
    Ok(entries)
}

// Fetches the build's file list from the first CDN host that serves it whole, and decrypts it.
async fn fetch_list(build: &Build) -> Result<Value, String> {
    let mut last = String::new();
    for cdn in &build.cdns {
        let url = format!("{cdn}/{}", build.list_path);
        match http::get_bytes(&url).await {
            Ok(raw) if md5_hex(&raw) == build.list_md5 => {
                return host::spawn_blocking(move || decrypt_list(&raw))
                    .await
                    .map_err(|e| format!("file list task panicked: {e}"))?;
            }
            Ok(_) => last = format!("{url} does not match the MD5 the launch server gave"),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// Builds the manifest of every file of the current build, with each CDN host as a mirror.
async fn resolve(profile: &Value) -> Result<Manifest, String> {
    let name = game_profiles::display_name(profile);
    let build = fetch_build(profile, false).await?;
    let list = fetch_list(&build).await.map_err(|e| format!("Could not load the {name} file list: {e}"))?;
    if let Some(listed) = list.get("version").and_then(fs_util::json_version).filter(|v| *v != build.version) {
        log::warn!("{name}: the file list says version {listed} but the launch server says {}.", build.version);
    }
    let entries = entries_from(&list, &build.cdns[0])?;
    log::info!("{name} {} resolved with {} files.", build.version, entries.len());
    Ok(Manifest { version: build.version, entries, mirrors: build.cdns, ..Default::default() })
}

// ------------ Installed Version ------------
// Peebify records the version it installed; the official launcher keeps its own in SDKGamedata\Version\game.conf.dat,
// a JSON array of one-key objects followed by a checksum line. The newer of the two is the installed version.

// Reads gamePackageVersion out of game.conf.dat's text, or nothing when it is not there.
fn official_version_in(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    let list: Value = serde_json::from_str(&text[..=text.rfind(']')?]).ok()?;
    list.as_array()?.iter().find_map(|item| item.get("gamePackageVersion")).and_then(fs_util::json_version)
}

// Returns the path of the official launcher's version file in an install.
fn official_version_file(dir: &Path) -> PathBuf {
    VERSION_FILE.iter().fold(dir.to_path_buf(), |path, part| path.join(part))
}

// Reads the version the official launcher recorded, or nothing when its file is absent or unreadable.
pub fn official_version(dir: &Path) -> Option<String> {
    official_version_in(&std::fs::read_to_string(official_version_file(dir)).ok()?)
}

// Returns the newer of two optional versions, or whichever one there is.
fn newer(ours: Option<String>, theirs: Option<String>) -> Option<String> {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) if fs_util::is_version_newer(&theirs, &ours) => Some(theirs),
        (Some(ours), _) => Some(ours),
        (None, theirs) => theirs,
    }
}

// ------------ Publisher ------------
// A plain per-file install: every file is fetched straight from the CDN and checked by MD5. An update reconciles the
// install against the new file list, so only files whose MD5 changed are fetched. There is no pre-download.
pub(in crate::backend) struct SilverPalace;

impl Publisher for SilverPalace {
    // Builds the manifest of every file of the current build.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(resolve(cx.profile))
    }

    // Returns the current version the launch server names.
    fn latest<'a>(&'a self, profile: &'a Value, fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": fetch_build(profile, fresh).await?.version })) })
    }

    // Sizes the download and install from the file list.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(async move { Ok(resource_list_preview(resolve(profile).await?)) })
    }

    // Returns the newer of Peebify's recorded version and the official launcher's.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        newer(local_game_version_at(dir), official_version(dir))
    }

    // Asks the engine to check checksums and keep install records.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { checksums: true, records: true, ..Policy::default() }
    }

    // Leaves a fresh launch ticket for the game and returns the arguments that point it there.
    fn launch_args(&self, app: &App, _profile: &Value, root: &Path) -> Vec<String> {
        let user_data = app.backend().user_data.clone();
        match hand_off(root, &user_data) {
            Ok(args) => args,
            Err(e) => {
                log::error!("silverpalace: the launch ticket could not be left for the game ({e})");
                Vec::new()
            }
        }
    }
}

// ------------ Launch Handoff ------------
// The official launcher starts the root SilverPalaceClient.exe with `-Key=<sealed name> -ClickId=` and leaves a sealed
// JSON ticket in a 2048-byte file mapping of that name; started without one, the game closes a few seconds in.

const TICKET_SIZE: usize = 2048;
const TICKET_ENV: &str = "official_global_release";
const OFFICIAL_LAUNCHER_KEY: &str = r"SOFTWARE\Happyelements\SilverPalaceLauncherGlobal";
const DEVICE_ID_FILE: &str = "silverpalace-device-id.txt";
const DEVICE_ID_LEN: usize = 36;

static TICKET: std::sync::Mutex<Option<TicketMapping>> = std::sync::Mutex::new(None);

// Keeps the ticket's file mapping open for the game, closing it once a newer ticket replaces it.
struct TicketMapping {
    mapping: windows_sys::Win32::Foundation::HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for TicketMapping {}

impl TicketMapping {
    // Creates the named mapping and writes the sealed ticket at its start, the rest left as zeros.
    fn create(name: &str, payload: &[u8]) -> Result<TicketMapping, String> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_WRITE, PAGE_READWRITE};
        if payload.len() >= TICKET_SIZE {
            return Err(format!("the ticket is {} bytes, over the {TICKET_SIZE}-byte mapping", payload.len()));
        }
        let wide = peebify_helpers::common::wide(name);
        let size = TICKET_SIZE as u32;
        let mapping = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size, wide.as_ptr())
        };
        if mapping.is_null() {
            return Err(format!("CreateFileMapping failed ({})", unsafe { GetLastError() }));
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, TICKET_SIZE) };
        if view.Value.is_null() {
            let error = unsafe { GetLastError() };
            unsafe { CloseHandle(mapping) };
            return Err(format!("MapViewOfFile failed ({error})"));
        }
        unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), view.Value.cast::<u8>(), payload.len()) };
        Ok(TicketMapping { mapping, view })
    }
}

impl Drop for TicketMapping {
    // Unmaps the view and closes the mapping.
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.mapping);
        }
    }
}

// Seals text as the official launcher does: AES-192-CBC under the file list's key and IV, in base64.
fn seal_ticket(plain: &[u8]) -> String {
    let mut buffer = plain.to_vec();
    buffer.resize(plain.len() + 16, 0);
    let sealed = Aes192CbcEnc::new(LIST_KEY.into(), LIST_IV.into())
        .encrypt_padded::<Pkcs7>(&mut buffer, plain.len())
        .expect("the buffer has room for a full padding block");
    base64::engine::general_purpose::STANDARD.encode(sealed)
}

// Returns random lowercase hex digits from the given number of random bytes.
fn random_hex(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    let _ = rand::SystemRandom::new().fill(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

// Builds the ticket's JSON with its keys in the order the official launcher writes them.
fn ticket_json(
    device_id: &str,
    root: &Path,
    pipe: &str,
    adapter: &str,
    now: chrono::DateTime<chrono::Local>,
) -> String {
    let secret = std::str::from_utf8(LYS_SIGN_KEY).unwrap_or_default();
    json!({
        "DeviceUDID": device_id,
        "InstallDir": root.join("SDKGamedata").join("Paks").to_string_lossy(),
        "IpcPipeName": pipe,
        "SubPlatform": "",
        "Ticket": format!("||{adapter}|{}|{secret}", now.format("%Y-%m-%d %H:%M:%S%.3f")),
        "Timestamp": now.timestamp(),
        "TrackId": "",
        "account": "",
        "env": TICKET_ENV,
    })
    .to_string()
}

// Leaves a new ticket in a fresh mapping, replacing the last one, and returns the game's arguments for it.
fn hand_off(root: &Path, user_data: &Path) -> Result<Vec<String>, String> {
    let name = format!("SilverPalace_{}", random_hex(16));
    let pipe = format!(r"\\.\pipe\SPLauncher_{}", random_hex(16));
    let ticket = ticket_json(&device_id(user_data), root, &pipe, &adapter_address(), chrono::Local::now());
    let mapping = TicketMapping::create(&name, seal_ticket(ticket.as_bytes()).as_bytes())?;
    *TICKET.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(mapping);
    Ok(vec![format!("-Key={}", seal_ticket(name.as_bytes())), "-ClickId=".to_string()])
}

// Tells whether text has the shape of a launcher device id: 36 hex digits.
fn is_device_id(text: &str) -> bool {
    text.len() == DEVICE_ID_LEN && text.chars().all(|c| c.is_ascii_hexdigit())
}

// Returns the official launcher's device id when it is installed, else Peebify's own, made once and kept.
fn device_id(user_data: &Path) -> String {
    if let Some(official) = official_device_id().filter(|id| is_device_id(id)) {
        return official;
    }
    let path = user_data.join(DEVICE_ID_FILE);
    if let Ok(saved) = std::fs::read_to_string(&path) {
        if is_device_id(saved.trim()) {
            return saved.trim().to_string();
        }
    }
    let made = random_hex(DEVICE_ID_LEN / 2);
    if let Err(e) = std::fs::write(&path, &made) {
        log::warn!("silverpalace: could not keep the device id at {} ({e})", path.display());
    }
    made
}

// Reads the device id the official launcher keeps in the 64-bit registry view, if it is installed.
fn official_device_id() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY,
    };
    let (sub, value) =
        (peebify_helpers::common::wide(OFFICIAL_LAUNCHER_KEY), peebify_helpers::common::wide("DeviceUDID"));
    let mut data = [0u16; 128];
    let mut size = std::mem::size_of_val(&data) as u32;
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY;
    let (key, sub, value) = (HKEY_LOCAL_MACHINE, sub.as_ptr(), value.as_ptr());
    let read =
        unsafe { RegGetValueW(key, sub, value, flags, std::ptr::null_mut(), data.as_mut_ptr().cast(), &mut size) };
    if read != 0 {
        return None;
    }
    let chars = (size as usize / 2).min(data.len());
    let text = String::from_utf16_lossy(&data[..chars]);
    Some(text.trim_end_matches('\0').trim().to_string())
}

// Returns a working wired or Wi-Fi adapter's hardware address as the ticket writes it, AA:BB:..., or nothing.
fn adapter_address() -> String {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GAA_FLAG_SKIP_UNICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;
    let flags = GAA_FLAG_SKIP_UNICAST | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size: u32 = 16 * 1024;
    let mut buffer: Vec<u64> = Vec::new();
    for _ in 0..3 {
        buffer = vec![0u64; size as usize / 8 + 1];
        let list = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        match unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), list, &mut size) } {
            0 => break,
            ERROR_BUFFER_OVERFLOW => continue,
            _ => return String::new(),
        }
    }
    let mut node = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !node.is_null() {
        let adapter = unsafe { &*node };
        let physical = matches!(adapter.IfType, IF_TYPE_ETHERNET_CSMACD | IF_TYPE_IEEE80211);
        if physical && adapter.OperStatus == IfOperStatusUp && adapter.PhysicalAddressLength == 6 {
            return adapter.PhysicalAddress[..6].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        }
        node = adapter.Next;
    }
    String::new()
}

// ------------ News ------------
// The official site's news list, open without sign-in: announcements become notices, news and events the news list,
// and the newest covers the slideshow. Each post opens on the site's own article page.

const NEWS_LANGUAGE: &str = "en-us";

// Builds the home screen's notices, news and slides from the site's news list, newest first.
fn news_from(body: &Value, site: &str) -> Result<Value, String> {
    if as_i64(body.get("code")) != 0 {
        return Err(format!("the news list answered code {}", as_i64(body.get("code"))));
    }
    let site = site.trim_end_matches('/');
    let mut posts: Vec<&Value> = body
        .pointer("/data/list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|post| {
            let id = as_str(post.get("id"));
            !as_str(post.get("title")).trim().is_empty() && !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())
        })
        .collect();
    posts.sort_by_key(|post| std::cmp::Reverse(as_i64(post.get("show_time"))));
    let link = |post: &Value| format!("{site}/{NEWS_LANGUAGE}/newsDetail?id={}", as_str(post.get("id")));
    let item = |post: &&Value| {
        article(as_str(post.get("title")).trim(), link(post), local_month_day(as_i64(post.get("show_time"))))
    };
    let notices = posts.iter().filter(|p| as_str(p.get("category")) == "announcements").map(item);
    let news = posts.iter().filter(|p| as_str(p.get("category")) != "announcements").map(item);
    let slides = posts
        .iter()
        .filter(|post| as_str(post.get("banner_img")).starts_with("https://"))
        .map(|post| slide(as_str(post.get("banner_img")), &link(post)))
        .take(MAX_SLIDES)
        .collect();
    Ok(envelope(notices.take(MAX_ITEMS).collect(), news.take(MAX_ITEMS).collect(), slides))
}

// Fetches the official site's English news list and shapes it for the home screen.
pub(crate) async fn get_news(profile: &Value) -> Result<Value, String> {
    let site = required_str(profile, "spSiteUrl")?;
    if !site.starts_with("https://") {
        return Err("the news site address is not https".to_string());
    }
    let url = format!(
        "{}/server/index.php/home/news_list?lang={NEWS_LANGUAGE}&page=1&size={}",
        site.trim_end_matches('/'),
        MAX_ITEMS * 2
    );
    news_from(&http::get_json(&url).await?, site)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use aes::cipher::block_padding::NoPadding;

    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Silver Palace Tests ------------
    // The Lys envelope against a captured exchange, the file list cipher against the published list, entries, the
    // feed reply, the official launcher's version file and the launch ticket.

    // The first three and the last four cipher blocks of the 1.0.0.0 file list (zip_manifest_55_encrypt.json).
    const PUBLISHED_HEAD: &str = "Y43QFaiV6ZxsTbQxSt9JXlq1CnsD0yiUDhmAFePeOKzVpc/7lKKS2HUVsOsFOTfB";
    const PUBLISHED_TAIL: &str =
        "PIPSKKxYAmCL0IkeE08+ShTuSIw6Mq2+dkljn9RTYGm8i/rcLDmqTp7cJgqrr2Z4oNG/REXBfwZPXwZQAZNnnA==";

    fn b64(text: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(text).unwrap()
    }

    fn wrapped(plain: &str) -> Vec<u8> {
        let mut buffer = plain.as_bytes().to_vec();
        buffer.resize(plain.len() + 16, 0);
        let encrypt = Aes192CbcEnc::new(LIST_KEY.into(), LIST_IV.into());
        let cipher = encrypt.encrypt_padded::<Pkcs7>(&mut buffer, plain.len()).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(cipher);
        serde_json::to_vec(&json!({ "encryptData": data })).unwrap()
    }

    #[test]
    fn the_published_file_list_decrypts_with_the_built_in_key() {
        let mut head = b64(PUBLISHED_HEAD);
        let plain = Aes192CbcDec::new(LIST_KEY.into(), LIST_IV.into()).decrypt_padded::<NoPadding>(&mut head).unwrap();
        assert_eq!(plain, br#"{"version":"1.0.0.0","files":[{"file_path":"Engi"#);

        let tail = b64(PUBLISHED_TAIL);
        let (iv, rest) = tail.split_at(16);
        let mut rest = rest.to_vec();
        let iv: &[u8; 16] = iv.try_into().unwrap();
        let plain = Aes192CbcDec::new(LIST_KEY.into(), iv.into()).decrypt_padded::<Pkcs7>(&mut rest).unwrap();
        assert_eq!(plain, br#"bdd6864b9055/base/SilverPalaceClient.exe"}]}"#);
    }

    #[test]
    fn a_wrapped_list_becomes_entries_on_the_first_host() {
        let list = r#"{"version":"1.0.0.0","files":[
            {"file_path":"SilverPalaceClient.exe","size":318264,"full_md5":"5cd1e137e1fe0a722bd9bdd6864b9055",
             "url":"cli/app/2026_Uy/5cd1e137e1fe0a722bd9bdd6864b9055/base/SilverPalaceClient.exe"},
            {"file_path":"Engine/CEF3/128.4.13+ge76af7e/af.pak","size":"538998",
             "full_md5":"87DF432F593DB6DAE10BAD6AC458F25D",
             "url":"cli/app/b/87df432f593db6dae10bad6ac458f25d/base/Engine/CEF3/128.4.13%2Bge76af7e/af.pak"}
        ]}"#;
        let decrypted = decrypt_list(&wrapped(list)).unwrap();
        let entries = entries_from(&decrypted, "https://sppkgprod.silverpalacegame.com").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!((&*entries[0].path, entries[0].size), ("SilverPalaceClient.exe", 318264));
        assert_eq!(entries[0].hash.expected(), "5cd1e137e1fe0a722bd9bdd6864b9055");
        let first = "https://sppkgprod.silverpalacegame.com/cli/app/2026_Uy/5cd1e137e1fe0a722bd9bdd6864b9055/base/";
        assert_eq!(entries[0].url(), format!("{first}SilverPalaceClient.exe"));
        assert_eq!(entries[1].size, 538998, "a size sent as text is read too");
        assert_eq!(entries[1].hash.expected(), "87df432f593db6dae10bad6ac458f25d");
        assert!(entries[1].url().ends_with("/128.4.13%2Bge76af7e/af.pak"), "the encoded address is used as it is");
    }

    #[test]
    fn a_damaged_or_unsafe_list_is_refused() {
        assert!(decrypt_list(b"{}").is_err());
        assert!(decrypt_list(br#"{"encryptData":"AAAA"}"#).is_err(), "not block aligned");
        assert!(decrypt_list(&wrapped("not json")).is_err());
        let one = |path: &str, url: &str| {
            let md5 = "5cd1e137e1fe0a722bd9bdd6864b9055";
            json!({ "files": [{ "file_path": path, "size": 1, "full_md5": md5, "url": url }] })
        };
        let cdn = "https://cdn.example";
        assert!(entries_from(&one("a/b.pak", "cli/a/b.pak"), cdn).is_ok());
        assert!(entries_from(&one("../b.pak", "cli/a/b.pak"), cdn).is_err());
        assert!(entries_from(&one("a/b.pak", "https://evil.example/b.pak"), cdn).is_err());
        assert!(entries_from(&one("a/b.pak", "/cli/b.pak"), cdn).is_err());
        assert!(entries_from(&one("a/b.pak", "cli/../b.pak"), cdn).is_err());
        assert!(entries_from(&json!({ "files": [] }), cdn).is_err());
        let no_md5 = json!({ "files": [{ "file_path": "a", "size": 1, "full_md5": "", "url": "a" }] });
        assert!(entries_from(&no_md5, cdn).is_err());
    }

    #[test]
    fn the_feed_reply_gives_the_build_its_list_and_its_hosts() {
        let reply = json!({
            "appId": "silver", "region": "glb_release",
            "version": { "current": "1.0.0.0", "client": null, "baseChain": "1", "needUpdateMainPackage": true },
            "fileListManifest": {
                "manifestFileMd5": "4FA484DC29DC9818A4B32F653D7C2C1E",
                "manifestFileUrl": "glb_release/Win64/Release/1.0.0.0/20261209-101558-603/files/zip_manifest_55.json"
            },
            "diffManifest": null,
            "mainPackageCdnNodes": [
                "https://sppkgprod.silverpalacegame.com/", "http://plain.example/", "https://sppkgob.elementagames.com/"
            ]
        });
        let build = build_from(&reply).unwrap();
        assert_eq!(build.version, "1.0.0.0");
        assert_eq!(build.list_md5, "4fa484dc29dc9818a4b32f653d7c2c1e");
        assert!(build.list_path.ends_with("/files/zip_manifest_55.json"));
        assert_eq!(build.cdns, ["https://sppkgprod.silverpalacegame.com", "https://sppkgob.elementagames.com"]);

        let mut no_hosts = reply.clone();
        no_hosts["mainPackageCdnNodes"] = json!(["http://plain.example/"]);
        assert!(build_from(&no_hosts).is_err());
        let mut climbing = reply.clone();
        climbing["fileListManifest"]["manifestFileUrl"] = json!("../secret.json");
        assert!(build_from(&climbing).is_err());
        assert!(build_from(&json!({ "version": { "current": "" } })).is_err());
    }

    #[test]
    fn the_official_launchers_version_file_is_read_and_the_newer_version_wins() {
        let text = concat!(
            r#"[{"gamePackageEnv":"Release"},{"gamePackageVersion":"1.0.0.0"},{"pakRV":""},"#,
            r#"{"gamePackageRegion":"glb_release"},{"SilverPalacerPath":"D:\\Games\\Silver Palace"}]"#,
            "\nf030d7f4b9df0f1a0ccfc38c2a891abab0cc676c5aa8aebd8077ab099e1baf75\n"
        );
        assert_eq!(official_version_in(text).as_deref(), Some("1.0.0.0"));
        assert_eq!(official_version_in(r#"[{"pakRV":""}]"#), None);
        assert_eq!(official_version_in("not a list"), None);

        let dir = TempDir::new("silverpalace-version");
        assert_eq!(official_version(dir.path()), None);
        let file = official_version_file(dir.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        assert_eq!(official_version(dir.path()).as_deref(), Some("1.0.0.0"));
        assert_eq!(SilverPalace.installed_version(dir.path()).as_deref(), Some("1.0.0.0"));

        let v = |s: &str| Some(s.to_string());
        assert_eq!(newer(v("1.0.1.0"), v("1.0.0.0")), v("1.0.1.0"), "Peebify updated an official install");
        assert_eq!(newer(v("1.0.0.0"), v("1.0.2.0")), v("1.0.2.0"), "the official launcher updated it since");
        assert_eq!(newer(None, v("1.0.0.0")), v("1.0.0.0"));
        assert_eq!(newer(v("1.0.0.0"), None), v("1.0.0.0"));
    }

    // One real exchange with the launch server on 2026-12-10, made by this module with its own fresh key.
    const CAPTURED_KEY: &str = "ba0588928550229ec7ebc8b98eee8135022531d8b15ca863eca254f17b8f9940";
    const CAPTURED_TIMESTAMP: &str = "1796955286";
    const CAPTURED_NONCE: &str = "09bf3c16-958c-4351-b5d1-0cc2c78387b5";
    const CAPTURED_SIGN: &str = "8580fca543471197640202fbd7fd79fdee04195b7bbe194b2fee7d95859b7d31";
    const CAPTURED_BODY: &str = concat!(
        "XlAC1vYtf4ew/S4CHD8GDcoVXL3FCpqOeTawSaqZXmgwjGkDVlCA2uwEhcpeViomXWXgkZM/wxtrhaCFobHmQBaDIsV6xUiLkerB",
        "pKk3QeGLwJ2+VrL3qguF8M9t+4Kbj7kmASoab0ebMsB18t8Pe2a9nGWS9cItOIyD79vK",
    );
    const CAPTURED_DATA: &str = concat!(
        "/GjQjkMtUAapkdezrO6I+iD682MADgBIuL5SwboTeGL+jq+NnfQrPj37S7WFKXPIjwFc/SLoJvwH1nre6fvEzKA2DYnmkmbD1T8Y",
        "ZUUGlFs1nyyHAl/TFFTY9aYiwJbGwkbTIiej/+KK4pshc8qfHv8f+RHgTpsorjumaekPcJ3yyEEcJMwcympxCHnhw+IiIK0Wq55r",
        "aLwBdBYdnaZxxX+SvLc4UnRAT/e2MNETGwAYS147uz4w0nlMsHRLZHyTksSX7B0cuiBjFSoYVEvoTGkBFzYOZUo0RbJCtDl6itbB",
        "Nr1xgey2Be+aMFo0eU6/KN625VkO1nTd+eG73P3erJ0ep0tmb8CHiM6C+d5oDdgcDOaMZcm4KE5oX6qMWdOnYOTap6/ZovIQEYmv",
        "m5Ko5naYKGTHxhrx6OF/PUuf8X8Fj4QAODfLGifI1g5iUEg1vfemvIbyhRwa14h8UguyF9LMghfweqEoCmSyrA3AXl1z7ylgYNnq",
        "SGIV/1RvFBX2NC3wMjdDuNvF+A9UeVPIbZERi12H9b2ZBRfYce4WyAZ51VdbBjFx2L7syWcIAsWKgvVWFW1yupNRlh47NGUorZ1d",
        "LAMF5pNQT8Yod2X/hrBgVK1RpyTbZZoVVjmFjGZyflxi9E0Mw7EyEDORYiwVE1I5j8I91v3sUfqJBOYIAzoWYMI0QdfDNXtqoSwi",
        "6NjH8fctXDk53N2i9bfAyGzIJ72tR0FrUT8wYyzen6/Ec78WJ1KaubHvQjSZOLbdvq1sbn3qouvhKOmGNcZmDx6IYNt3FwkAtIeo",
        "FlhdZeqg8moaoITR9v8gdse8JDB0rB6Iyui6+aRuLzhYqKH/MO8GOf/lVxHs18FMmTT+Dqs9z5s2S8QXzOrpb5fr21x9IqUVOjy4",
        "ZY6rvLJmnnHIjpPqYsThf5aMELIkYahYU5a25iahg0zdgGlBw20ed/fEICsx7ZNs82ppXxz3zZHzGor09e8w+uYNz2Yrf/Jbwbh4",
        "mhFFos7napUNzHCu+fc3VCKYU/dAuH/t654EYcZsVjXuV15uLS2e2X3s/GJOQKqR/jW49uIyQIZrgEDaZ7Kdcc1I6ZkFnBk4dPim",
        "qdhuFPCkEpOKC+0Ct+jAV+fve+9spLVkEbrlFaMs2iM87pZWoW+uMaqavFVp2Q9OAoAH9DnShVZtXwLx797ou9sMy6fTaSlS6Bk8",
        "Nk5ccmCXjxGaRWBcYs87vaB4enSmbQc/1aFtdtz9TS9a9XjrrXqeVEfxjmaqTaJZ0tcqpbu/uxDVRCw0FDj2MkftWecP+g3bsoGo",
        "NJYVreQ80fNfxqsggJQheNKdhT6mJT8AC4ICvKrv7JlPiqWI6jVSI4trHl+rxMWodX5NSFYy7sr/V6+AqGceSbK4xZh5rntpFLdg",
        "NtBID6z7RsP1pykLjQFEdGxpxSpTujibA0Q7rTQqE0zfg8E4A2l/m4t6nOYmECVpiuwZk1RE2yRwW7i8GVKy8d6z1xLPicqnHmnK",
        "Xw+B82V+gbgyB7Rpilve5grwyTXfdccCOojsDzHl+5EZOWz6EQCVLNXs+/ADrBT7IH2jj6GznED6PF8DJhEeIjpKIEUU8YFwra7/",
        "66lC0AqIMuXgAVW0LX+FNlnqYROtcIuIpMcvKdHfRLzHPMFchcy4SEWd9jPloafbaLOCiJ1vF/VUfvsERWD9qGkwibzMhYep/3v1",
        "piyTJWLlsH1FDpOSYjYYotlrW5V7FwfvwDDhurIeyf4oDI+KsnHE+/sFwTbG/4/HOb+lXz39G+upx6DkaaKrVq+9EYWUJosaIwEE",
        "16Xdcvq1",
    );
    const REQUEST: &str =
        r#"{"appId":"silver","baseVersion":"","clientIp":"","env":"","launchPlatform":"official","region":""}"#;

    fn captured_key() -> [u8; 32] {
        hex::decode(CAPTURED_KEY).unwrap().try_into().unwrap()
    }

    #[test]
    fn a_captured_reply_decrypts_to_the_game_data() {
        let plain = open(&captured_key(), CAPTURED_DATA).unwrap();
        let reply: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(reply["version"]["current"], "1.0.0.0");
        let url = reply["fileListManifest"]["manifestFileUrl"].as_str().unwrap();
        assert!(url.ends_with("/files/zip_manifest_55_encrypt.json"));
    }

    #[test]
    fn a_captured_envelope_opens_through_the_reply_check() {
        let reply = json!({ "code": 0, "message": null, "data": CAPTURED_DATA });
        let data = open_reply(&captured_key(), &reply).unwrap();
        assert_eq!(data["appId"], "silver");
        let moved = json!({ "code": 0, "ret": CAPTURED_DATA });
        assert_eq!(open_reply(&captured_key(), &moved).unwrap()["region"], "glb_release");
    }

    #[test]
    fn the_request_seals_to_the_captured_body() {
        let body = b64(CAPTURED_BODY);
        let mut nonce = [0u8; GCM_NONCE_LEN];
        nonce.copy_from_slice(&body[..GCM_NONCE_LEN]);
        let value: Value = serde_json::from_str(REQUEST).unwrap();
        let plain = serde_json::to_vec(&value).unwrap();
        assert_eq!(seal(&captured_key(), nonce, &plain).unwrap(), body);
    }

    #[test]
    fn the_signature_matches_the_captured_request() {
        let body = b64(CAPTURED_BODY);
        assert_eq!(lys_sign(LAUNCH_SERVICE, CAPTURED_TIMESTAMP, CAPTURED_NONCE, &body), CAPTURED_SIGN);
    }

    #[test]
    fn both_sides_derive_the_same_session_key() {
        let rng = rand::SystemRandom::new();
        let server = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let server_pub = server.compute_public_key().unwrap();
        let server_spki = base64::engine::general_purpose::STANDARD.encode(spki(server_pub.as_ref()));
        let session = open_session(&server_spki).unwrap();
        let client_spki = b64(&session.client_pub);
        assert_eq!(client_spki.len(), 91);
        let client_point = spki_point(&client_spki).unwrap();
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, client_point);
        let server_key = agreement::agree_ephemeral(server, &peer, session_key).unwrap();
        assert_eq!(server_key, session.key);
        let sealed = seal(&session.key, random_nonce().unwrap(), b"{}").unwrap();
        let text = base64::engine::general_purpose::STANDARD.encode(sealed);
        assert_eq!(open(&server_key, &text).unwrap(), b"{}");
    }

    #[test]
    fn a_refusal_or_a_tampered_reply_is_an_error() {
        let refused = json!({ "code": 6, "message": "AES-GCM decryption failed" });
        assert!(open_reply(&captured_key(), &refused).unwrap_err().contains("AES-GCM decryption failed"));
        let mut sealed = b64(CAPTURED_DATA);
        sealed[20] ^= 1;
        let tampered = base64::engine::general_purpose::STANDARD.encode(sealed);
        assert!(open(&captured_key(), &tampered).is_err());
        assert!(open(&captured_key(), "AAAA").is_err());
    }

    #[test]
    fn the_built_in_server_key_is_a_p256_point() {
        let der = b64(server_key(LAUNCH_SERVICE).unwrap());
        assert_eq!(spki_point(&der).unwrap().len(), 65);
        assert!(server_key("other").is_err());
    }

    #[test]
    fn the_news_list_splits_announcements_from_news_newest_first() {
        let body = json!({ "code": 0, "desc": "ok", "data": { "list": [
            { "id": "228", "title": "Launch preview", "category": "news", "show_time": 1796472600,
              "banner_img": "https://s.elementagames.com/a.png" },
            { "id": "280", "title": " Warrant details ", "category": "events", "show_time": 1796961600,
              "banner_img": "https://s.elementagames.com/b.jpg" },
            { "id": "244", "title": "Launch FAQs", "category": "announcements", "show_time": 1796954400,
              "banner_img": "http://insecure/c.jpg" },
            { "id": "x9", "title": "Bad id", "category": "news", "show_time": 1 },
            { "id": "300", "title": "", "category": "news", "show_time": 2 }
        ] } });
        let out = news_from(&body, "https://silverpalace.elementagames.com/").unwrap();
        let notices = out.pointer("/guidance/notice/contents").unwrap().as_array().unwrap();
        let news = out.pointer("/guidance/news/contents").unwrap().as_array().unwrap();
        let slides = out["slideshow"].as_array().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["content"], "Launch FAQs");
        assert_eq!(
            news.iter().map(|n| n["content"].as_str().unwrap()).collect::<Vec<_>>(),
            ["Warrant details", "Launch preview"]
        );
        assert_eq!(news[0]["jumpUrl"], "https://silverpalace.elementagames.com/en-us/newsDetail?id=280");
        assert_eq!(slides.len(), 2);
        assert_eq!(slides[0]["url"], "https://s.elementagames.com/b.jpg");
        assert!(news_from(&json!({ "code": 1001 }), "https://x").is_err());
    }

    #[test]
    fn the_mapping_name_is_sealed_as_the_official_launcher_sealed_it() {
        // The -Key the official launcher 1.2.8.2345 passed on 2026-12-10, from its own log.
        assert_eq!(
            seal_ticket(b"SilverPalace_72bb35647d2e4769b4f9e3cebded4e68"),
            "XXM5wl1en0B/CPqdNgWsVvA2H3NS5UD35lBn2VxCuAFHSJFAkQJP31/63kxOVajN"
        );
    }

    #[test]
    fn the_ticket_opens_to_the_official_fields_in_their_order() {
        use chrono::TimeZone;
        let now = chrono::Local.with_ymd_and_hms(2026, 12, 10, 20, 31, 49).unwrap();
        let root = Path::new(r"C:\Games\Silver Palace");
        let json = ticket_json(
            "c11ea8bea6ead2dcb8e670bc862f8cd01b10",
            root,
            r"\\.\pipe\SPLauncher_ab",
            "34:5A:60:6F:0F:FC",
            now,
        );
        let mut sealed = b64(&seal_ticket(json.as_bytes()));
        let plain = Aes192CbcDec::new(LIST_KEY.into(), LIST_IV.into()).decrypt_padded::<Pkcs7>(&mut sealed).unwrap();
        assert_eq!(plain, json.as_bytes());
        let keys: Vec<String> =
            serde_json::from_str::<Value>(&json).unwrap().as_object().unwrap().keys().cloned().collect();
        let official = [
            "DeviceUDID",
            "InstallDir",
            "IpcPipeName",
            "SubPlatform",
            "Ticket",
            "Timestamp",
            "TrackId",
            "account",
            "env",
        ];
        assert_eq!(keys, official);
        assert!(json.contains(r#""InstallDir":"C:\\Games\\Silver Palace\\SDKGamedata\\Paks""#));
        assert!(json.contains(r#""IpcPipeName":"\\\\.\\pipe\\SPLauncher_ab""#));
        assert!(
            json.contains(r#""Ticket":"||34:5A:60:6F:0F:FC|2026-12-10 20:31:49.000|dnMwVTlKbzFJejNUcEVmblRPUkhtN0Vo""#)
        );
        assert!(json.contains(&format!(r#""Timestamp":{}"#, now.timestamp())));
        assert!(json.ends_with(r#""env":"official_global_release"}"#));
    }

    #[test]
    fn a_device_id_is_kept_once_made_and_bad_files_are_replaced() {
        assert!(is_device_id("c11ea8bea6ead2dcb8e670bc862f8cd01b10"));
        assert!(!is_device_id("c11ea8bea6ead2dcb8e670bc862f8cd01b1"));
        assert!(!is_device_id("z11ea8bea6ead2dcb8e670bc862f8cd01b10"));
        let dir = TempDir::new("sp-device-id");
        std::fs::write(dir.path().join(DEVICE_ID_FILE), "not an id").unwrap();
        let saved = |dir: &TempDir| std::fs::read_to_string(dir.path().join(DEVICE_ID_FILE)).unwrap();
        if official_device_id().filter(|id| is_device_id(id)).is_none() {
            let made = device_id(dir.path());
            assert!(is_device_id(&made));
            assert_eq!(saved(&dir), made);
            assert_eq!(device_id(dir.path()), made);
        }
        assert_eq!(random_hex(16).len(), 32);
    }
}
