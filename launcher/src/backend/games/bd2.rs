// ------------ Brown Dust II ------------
// Brown Dust II ships as one big .tied.dat package instead of a list of files. This file works out where to get it, which version it is, and how to unpack it.
// The files of an install come from the package as it unpacks, so the install record lists them for updates and repairs; it also holds the install preview and the check of an install Peebify did not make.
use std::collections::HashSet;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::fsx::ContentHasher;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{package_preview, JobCore, JobKind, Preview};
use crate::backend::downloads::extract::Extracted;
use crate::backend::downloads::manifest::{
    json_u64, origin_of, Container, Cx, Entry, Hash, Manifest, Policy, Publisher, Unpacked, Unpacker,
};
use crate::backend::library::game_manager::local_game_version_at;
use crate::backend::library::game_profiles::{self, profile_str, required_str};
use crate::backend::system::fs_util::{safe_join, CRC32_PREFIX};
use crate::backend::{downloads::validator, system::{host, http}};

pub const SETTINGS_FILE: &str = "launcher.settings";
pub const PACKAGE_SUFFIX: &str = ".tied.dat";

const LOCAL_FILE_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_SIG: u32 = 0x0201_4b50;
const MAX_EXTENDS: usize = 4;
const ZIP64_MARKER: u32 = 0xFFFF_FFFF;
const COPY_BUFFER: usize = 1 << 20;
const PROGRESS_STEP: u64 = 8 << 20;
const DAMAGED: &str = "The download is damaged. Peebify downloads it again when you retry.";

// Tells whether an error message says the package is damaged and should be downloaded again.
pub fn is_damaged_package_error(message: &str) -> bool {
    message.contains(DAMAGED)
}

// Reads a little-endian 16-bit number at the given offset.
fn le_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

// Reads a little-endian 32-bit number at the given offset.
fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

// Merges one JSON object into another, nested objects key by key, with the overlay winning.
fn merge_into(base: &mut Value, overlay: Value) {
    let Value::Object(overlay) = overlay else {
        return;
    };
    let Value::Object(target) = base else {
        return;
    };
    for (key, value) in overlay {
        match (target.get_mut(&key), value) {
            (Some(existing), value @ Value::Object(_)) if existing.is_object() => {
                merge_into(existing, value);
            }
            (_, value) => {
                target.insert(key, value);
            }
        }
    }
}

// ------------ Package Lookup ------------
// Asks Neowiz's starter config for this game's download manifest and turns it into the package URL, size and checksum to download.

// Fetches the game's download manifest from the starter config, following its extends chain.
pub async fn fetch_game_manifest(profile: &Value) -> Result<Value, String> {
    let starter = http::get_json(required_str(profile, "bdStarterConfigUrl")?).await?;
    let key = required_str(profile, "bdGameKey")?;

    let entry = starter
        .get("game_config_urls")
        .and_then(|map| map.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            starter
                .get("game_config_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|base| format!("{}/{key}.json", base.trim_end_matches('/')))
        })
        .ok_or_else(|| {
            format!("The Brown Dust II starter config lists no download manifest for game {key}.")
        })?;

    let mut chain: Vec<Value> = Vec::new();
    let mut next = Some(entry);
    while let Some(url) = next.take() {
        if chain.len() >= MAX_EXTENDS {
            return Err(format!(
                "The Brown Dust II manifest chains more than {MAX_EXTENDS} 'extends' documents; refusing to follow it further."
            ));
        }
        let doc = http::get_json(&url).await?;
        next = doc
            .get("extends")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        chain.push(doc);
    }

    let mut merged = json!({});
    for doc in chain.into_iter().rev() {
        merge_into(&mut merged, doc);
    }
    Ok(merged)
}

pub struct Package {
    pub version: String,
    pub url: String,
    pub file_name: String,
    pub download_bytes: u64,
    pub install_bytes: u64,
    pub tied_crc: u32,
    pub settings: Value,
}

// Works out the package to download: its URL, file name, version, sizes, checksum and settings.
pub async fn fetch_package(profile: &Value) -> Result<Package, String> {
    let manifest = fetch_game_manifest(profile).await?;

    let last = manifest
        .get("last_file")
        .filter(|v| v.is_object())
        .ok_or("The Brown Dust II manifest carries no 'last_file' package entry.")?;

    let relative = profile_str(last, "file");
    if relative.is_empty() {
        return Err("The Brown Dust II manifest's 'last_file' has no file name.".to_string());
    }
    let base = profile_str(&manifest, "download_url");
    if base.is_empty() {
        return Err("The Brown Dust II manifest has no 'download_url'.".to_string());
    }

    let url = format!(
        "{}/{}",
        base.trim_end_matches('/'),
        relative.trim_start_matches('/')
    );
    let file_name = package_file_name(relative)?;

    let version = manifest_version(&manifest)?;

    let tied_crc = u32::from_str_radix(profile_str(last, "tied_crc"), 16).map_err(|_| {
        format!(
            "The Brown Dust II manifest's tied_crc ('{}') is not a hex checksum.",
            profile_str(last, "tied_crc")
        )
    })?;

    let listed_bytes = json_u64(last.get("file_size")).unwrap_or(0);
    let download_bytes = match http::content_length(&url).await {
        Some(bytes) if bytes > 0 => bytes,
        _ => {
            let fallback = fallback_download_bytes(listed_bytes);
            log::warn!(
                "Brown Dust II: {url} reported no size, so the package is taken as the manifest's file_size ({listed_bytes}) plus the {ZIP_TRAILER_BYTES} byte zip trailer it leaves out ({fallback})."
            );
            fallback
        }
    };
    if download_bytes == 0 {
        return Err("Could not determine the size of the Brown Dust II package.".to_string());
    }

    Ok(Package {
        version,
        url,
        file_name,
        download_bytes,
        install_bytes: json_u64(last.get("unziped_size")).unwrap_or(0),
        tied_crc,
        settings: manifest.get("settings").cloned().unwrap_or(Value::Null),
    })
}

// Returns the package version the manifest names, preferring the one on its last file.
fn manifest_version(manifest: &Value) -> Result<String, String> {
    let from_file = manifest
        .get("last_file")
        .map(|last| profile_str(last, "version"))
        .unwrap_or_default();
    let version = if from_file.is_empty() {
        profile_str(manifest, "last_version")
    } else {
        from_file
    };
    if version.is_empty() {
        return Err("The Brown Dust II manifest carries no package version.".to_string());
    }
    Ok(version.to_string())
}

// Returns the package's file name, refusing anything that is not a plain file name.
fn package_file_name(relative: &str) -> Result<String, String> {
    let name = relative.rsplit('/').next().unwrap_or_default();
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if plain && name.starts_with(|c: char| c.is_ascii_alphanumeric()) && !name.ends_with('.') {
        return Ok(name.to_string());
    }
    Err(format!(
        "The Brown Dust II manifest's 'last_file' names '{relative}', which is not a plain file name."
    ))
}

const ZIP_TRAILER_BYTES: u64 = 84;

// Returns the listed package size plus the zip trailer the manifest leaves out, or zero.
fn fallback_download_bytes(listed_bytes: u64) -> u64 {
    if listed_bytes == 0 {
        0
    } else {
        listed_bytes + ZIP_TRAILER_BYTES
    }
}

// ------------ Installed Version ------------
// The install record names the version. An install the official starter made names it by the package it left behind.

// Returns the version in a package file name made of digits, or None for any other name.
fn package_version(name: &str) -> Option<&str> {
    name.strip_suffix(PACKAGE_SUFFIX)
        .filter(|version| !version.is_empty() && version.chars().all(|c| c.is_ascii_digit()))
}

// Returns a sort key that orders version numbers by value, ignoring leading zeros.
fn version_key(version: &str) -> (usize, &str) {
    let trimmed = version.trim_start_matches('0');
    (trimmed.len(), trimmed)
}

// Returns the installed version from the record, or from the newest package the starter left.
pub fn installed_version(install_path: &Path) -> Option<String> {
    if let Some(recorded) = validator::Record::version_at(install_path) {
        return Some(recorded);
    }
    if install_path.join(validator::INSTALL_MARKER_FILE).exists() {
        return None;
    }
    std::fs::read_dir(install_path)
        .ok()?
        .filter_map(|entry| package_version(&entry.ok()?.file_name().to_string_lossy()).map(str::to_string))
        .max_by(|a, b| version_key(a).cmp(&version_key(b)))
}

// Writes the settings file the game reads to know which service to sign in to.
pub fn write_launcher_settings(install_path: &Path, settings: &Value) -> Result<(), String> {
    if !settings.is_object() {
        return Err(format!(
            "The Brown Dust II manifest carries no 'settings' block, so {SETTINGS_FILE} cannot be written and the game would not know which service to sign in to."
        ));
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&install_path.join(SETTINGS_FILE), text.as_bytes())
}

// ------------ Package Extraction ------------
// Streams the package straight into the game folder while checking its CRC.
struct Counting<R: Read> {
    inner: R,
    hasher: ContentHasher,
    total: u64,
}

impl<R: Read> Read for Counting<R> {
    // Reads from the inner stream while counting the bytes and updating the running checksum.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 {
            self.hasher.update(&buf[..read]);
            self.total += read as u64;
        }
        Ok(read)
    }
}

// Returns the CRC32 a hasher computed, or zero when it cannot be read.
fn crc_of(hasher: ContentHasher) -> u32 {
    hasher.finish().strip_prefix(CRC32_PREFIX).and_then(|crc| crc.parse().ok()).unwrap_or_default()
}

// Opens the outer package and returns a stream of its single inner entry with that entry's name.
fn open_outer_stream(package: &Path) -> Result<(Box<dyn Read>, String), String> {
    let file = std::fs::File::open(package)
        .map_err(|e| format!("Could not open {}: {e}", package.display()))?;
    let mut reader = BufReader::with_capacity(COPY_BUFFER, file);

    let mut header = [0u8; 30];
    reader
        .read_exact(&mut header)
        .map_err(|e| {
            format!(
                "Could not read the package header of {} ({e}). {DAMAGED}",
                package.display()
            )
        })?;

    if le_u32(&header, 0) != LOCAL_FILE_SIG {
        return Err(format!(
            "{} does not start with a ZIP header, so it is not a Brown Dust II package. {DAMAGED}",
            package.display()
        ));
    }
    let flags = le_u16(&header, 6);
    if flags & 0x0008 != 0 {
        return Err(
            "The Brown Dust II package stores its size in a trailing data descriptor, which Peebify cannot stream. Report this: Neowiz changed their packer."
                .to_string(),
        );
    }
    let method = le_u16(&header, 8);
    let compressed = le_u32(&header, 18);
    if compressed == ZIP64_MARKER {
        return Err(
            "The Brown Dust II package uses ZIP64 sizes, which Peebify does not read yet. Report this: Neowiz changed their packer."
                .to_string(),
        );
    }
    let name_len = le_u16(&header, 26) as usize;
    let extra_len = le_u16(&header, 28) as usize;

    let mut name = vec![0u8; name_len];
    reader
        .read_exact(&mut name)
        .map_err(|e| format!("Could not read the package entry name ({e}). {DAMAGED}"))?;
    let name = String::from_utf8_lossy(&name).into_owned();
    if extra_len > 0 {
        std::io::copy(&mut reader.by_ref().take(extra_len as u64), &mut std::io::sink())
            .map_err(|e| format!("Could not skip the package extra field ({e}). {DAMAGED}"))?;
    }

    let limited = reader.take(compressed as u64);
    let stream: Box<dyn Read> = match method {
        0 => Box::new(limited),
        8 => Box::new(flate2::read::DeflateDecoder::new(limited)),
        other => {
            return Err(format!(
                "The Brown Dust II package uses compression method {other}, which Peebify does not read. Report this: Neowiz changed their packer."
            ))
        }
    };
    Ok((stream, name))
}

// Reads past what is left of an entry's data so the next header lines up.
fn skip_entry_data(entry: &mut impl Read, name: &str) -> Result<(), String> {
    std::io::copy(entry, &mut std::io::sink())
        .map(|_| ())
        .map_err(|e| format!("Could not read past {name} ({e}). {DAMAGED}"))
}

// Unpacks the package into the install folder while checking every CRC, and returns the files it held.
pub fn extract_package(
    package: &Path,
    install_path: &Path,
    wanted: Option<&HashSet<String>>,
    expect_crc: u32,
    expect_bytes: u64,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Vec<Entry>, String> {
    let (stream, inner_name) = open_outer_stream(package)?;
    log::info!(
        "Brown Dust II: unpacking {inner_name} out of {}",
        package.display()
    );

    let mut reader = BufReader::with_capacity(
        COPY_BUFFER,
        Counting {
            inner: stream,
            hasher: ContentHasher::for_expected(CRC32_PREFIX),
            total: 0,
        },
    );

    let mut files: Vec<Entry> = Vec::new();
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut written: u64 = 0;
    let mut next_tick: u64 = PROGRESS_STEP;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("Install cancelled by user.".to_string());
        }

        let mut signature = [0u8; 4];
        reader
            .read_exact(&mut signature)
            .map_err(|e| format!("The Brown Dust II package ended early ({e}). {DAMAGED}"))?;
        let signature = u32::from_le_bytes(signature);
        if signature == CENTRAL_DIR_SIG {
            break;
        }
        if signature != LOCAL_FILE_SIG {
            return Err(format!(
                "Unexpected record 0x{signature:08X} inside the Brown Dust II package after {} file(s). {DAMAGED}",
                files.len()
            ));
        }

        let mut header = [0u8; 26];
        reader
            .read_exact(&mut header)
            .map_err(|e| format!("Could not read a package file header ({e}). {DAMAGED}"))?;

        let flags = le_u16(&header, 2);
        let method = le_u16(&header, 4);
        let crc = le_u32(&header, 10);
        let compressed = le_u32(&header, 14);
        let uncompressed = le_u32(&header, 18);
        let name_len = le_u16(&header, 22) as usize;
        let extra_len = le_u16(&header, 24) as usize;

        if flags & 0x0008 != 0 {
            return Err(
                "A file inside the Brown Dust II package uses a trailing data descriptor, which Peebify cannot stream. Report this: Neowiz changed their packer."
                    .to_string(),
            );
        }
        if compressed == ZIP64_MARKER || uncompressed == ZIP64_MARKER {
            return Err(
                "A file inside the Brown Dust II package uses ZIP64 sizes, which Peebify does not read yet. Report this: Neowiz changed their packer."
                    .to_string(),
            );
        }

        let mut name = vec![0u8; name_len];
        reader
            .read_exact(&mut name)
            .map_err(|e| format!("Could not read a package file name ({e}). {DAMAGED}"))?;
        let name = String::from_utf8_lossy(&name).into_owned();
        if extra_len > 0 {
            std::io::copy(
                &mut reader.by_ref().take(extra_len as u64),
                &mut std::io::sink(),
            )
            .map_err(|e| format!("Could not skip a package extra field ({e}). {DAMAGED}"))?;
        }

        let keep = wanted.is_none_or(|set| set.contains(&name));

        if name.ends_with('/') || name.ends_with('\\') {
            if keep {
                let dir = safe_join(install_path, &name)?;
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
            }
            skip_entry_data(&mut reader.by_ref().take(compressed as u64), &name)?;
            continue;
        }

        let mut limited = reader.by_ref().take(compressed as u64);
        let mut entry: Box<dyn Read> = match method {
            0 => Box::new(&mut limited),
            8 => Box::new(flate2::read::DeflateDecoder::new(&mut limited)),
            other => {
                return Err(format!(
                    "{name} inside the Brown Dust II package uses compression method {other}, which Peebify does not read. Report this: Neowiz changed their packer."
                ))
            }
        };

        let mut sink: Box<dyn Write> = if keep {
            let dest = safe_join(install_path, &name)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
            }
            let handle = std::fs::File::create(&dest)
                .map_err(|e| format!("Could not create {}: {e}", dest.display()))?;
            Box::new(BufWriter::with_capacity(COPY_BUFFER, handle))
        } else {
            Box::new(std::io::sink())
        };

        let mut hasher = ContentHasher::for_expected(CRC32_PREFIX);
        let mut remaining = uncompressed as u64;
        while remaining > 0 {
            if cancel.load(Ordering::SeqCst) {
                return Err("Install cancelled by user.".to_string());
            }
            let want = remaining.min(buffer.len() as u64) as usize;
            entry
                .read_exact(&mut buffer[..want])
                .map_err(|e| format!("Could not unpack {name} ({e}). {DAMAGED}"))?;
            hasher.update(&buffer[..want]);
            sink.write_all(&buffer[..want])
                .map_err(|e| format!("Could not write {name}: {e}"))?;
            remaining -= want as u64;
            written += want as u64;
            if written >= next_tick {
                on_progress(written);
                next_tick = written + PROGRESS_STEP;
            }
        }
        drop(entry);
        skip_entry_data(&mut limited, &name)?;
        sink.flush()
            .map_err(|e| format!("Could not finish writing {name}: {e}"))?;

        let actual = crc_of(hasher);
        if actual != crc {
            return Err(format!(
                "{name} failed its checksum after unpacking (expected {crc:08X}, got {actual:08X}). {DAMAGED}"
            ));
        }

        files.push(Entry::new(name, uncompressed as u64, Hash::Crc32(crc), ""));
    }

    std::io::copy(&mut reader, &mut std::io::sink())
        .map_err(|e| {
            format!("Could not read the end of the Brown Dust II package ({e}). {DAMAGED}")
        })?;
    on_progress(written);

    let counting = reader.into_inner();
    let stream_bytes = counting.total;
    let stream_crc = crc_of(counting.hasher);

    if expect_bytes > 0 && stream_bytes != expect_bytes {
        return Err(format!(
            "The Brown Dust II package unpacked to {stream_bytes} bytes but the manifest promised {expect_bytes}. {DAMAGED}"
        ));
    }
    if stream_crc != expect_crc {
        return Err(format!(
            "The Brown Dust II package failed its checksum (expected {expect_crc:08X}, got {stream_crc:08X}). {DAMAGED}"
        ));
    }

    log::info!(
        "Brown Dust II: read {} file(s), {stream_bytes} bytes, checksum {stream_crc:08X} verified.",
        files.len()
    );
    Ok(files)
}

// ------------ Install Preview ------------
// The size of the game package.

// Returns the install preview with the package's version and sizes.
pub(super) async fn preview(profile: &Value) -> Result<Preview, String> {
    let package = fetch_package(profile).await?;
    Ok(package_preview(package.version.clone(), package.download_bytes, package.install_bytes, 1))
}

// ------------ Publisher ------------
// An install fetches the package and unpacks it, and a repair fetches it again for the files that fail CRC32.
// A repair of an install with no record, such as the official starter's, unpacks the whole package to make one.
#[derive(Default)]
pub(in crate::backend) struct Bd2 {
    settings: Mutex<Value>,
}

impl Publisher for Bd2 {
    // Builds the manifest of the single package to fetch, with the recorded files when repairing.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>> {
        Box::pin(async move {
            let record = validator::recorded(cx.dir).await;
            let package = fetch_package(cx.profile).await?;
            *self.settings.lock() = package.settings;
            let part = Entry::new(package.file_name.as_str(), package.download_bytes, Hash::None, package.url.as_str());
            let recorded = record.entries();
            let installed: u64 = recorded.iter().map(|f| f.size).sum();
            let container = Container {
                parts: vec![part],
                unpack: Some(Arc::new(Tied { crc: package.tied_crc, bytes: package.install_bytes })),
                room: package.install_bytes.saturating_sub(installed),
            };
            let entries = if cx.purpose == JobKind::Repair { recorded } else { Vec::new() };
            Ok(Manifest { version: package.version, entries, mirrors: origin_of(&container.parts), containers: vec![container], ..Default::default() })
        })
    }

    // Writes the game's settings file and version file once the install is sealed.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            let settings = self.settings.lock().clone();
            write_launcher_settings(dir, &settings)?;
            validator::update_game_config_file(sealed, dir, &manifest.version).map(|()| true)
        })
    }

    // Returns the latest version the download manifest names.
    fn latest<'a>(&'a self, profile: &'a Value, _fresh: bool) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { Ok(json!({ "version": manifest_version(&fetch_game_manifest(profile).await?)? })) })
    }

    // Sizes the Arknights download and install for the preview.
    fn preview<'a>(&'a self, profile: &'a Value, _quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>> {
        Box::pin(preview(profile))
    }

    // Counts the archive and the unpacked game as both on disk at once.
    fn write_space(&self, download: u64, install: u64) -> (u64, f64) {
        (download.saturating_add(install), 1.0)
    }

    // Returns the installed version from the game config, else the record or config.ini.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        local_game_version_at(dir).or_else(|| installed_version(dir))
    }

    // Asks the engine to check checksums and keep install records.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy { checksums: true, records: true, ..Policy::default() }
    }
}

struct Tied {
    crc: u32,
    bytes: u64,
}

impl Unpacker for Tied {
    // Tells whether a file name is one of this game's packages.
    fn is_package(&self, name: &str) -> bool {
        package_version(name).is_some()
    }

    // Unpacks the package with progress, removing it when damaged so the retry downloads it again.
    fn unpack<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        archive: &'a Path,
        wanted: Option<&'a HashSet<String>>,
    ) -> BoxFuture<'a, Result<Unpacked, String>> {
        Box::pin(async move {
            let name = game_profiles::display_name(job.profile());
            let report = job.unpacking(archive, self.bytes, wanted.map_or(1, HashSet::len), format!("Unpacking {name}..."));
            let (package, target, wanted, cancel) = (archive.to_path_buf(), dir.to_path_buf(), wanted.cloned(), Arc::clone(job.gate.flag()));
            let (crc, bytes) = (self.crc, self.bytes);
            let files = host::spawn_blocking(move || {
                extract_package(&package, &target, wanted.as_ref(), crc, bytes, &cancel, |done| {
                    report(if bytes > 0 { done as f64 / bytes as f64 * 100.0 } else { 0.0 });
                })
            })
            .await
            .map_err(|e| format!("{name} unpack task panicked: {e}"))?
            .inspect_err(|e| {
                if is_damaged_package_error(e) {
                    match std::fs::remove_file(archive) {
                        Ok(()) => log::warn!("{name}: removed the damaged package so the next attempt downloads it again."),
                        Err(err) => log::warn!("{name}: could not remove the damaged package ({err})."),
                    }
                }
            })?;
            Ok(Unpacked { written: Extracted::files(dir, files.iter().map(|f| &*f.path)), files })
        })
    }
}

// ------------ Tests ------------
// Unpacking a package, the install's version and record, the leftover packages and the settings file.
#[cfg(test)]
mod tests;
