// ------------ GameBanana Installs ------------
// Downloads a mod file with a size cap and an archive check, installs it through the mod library, and updates
// installed mods when newer files exist.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{
    arg_str, err_response, library::game_profiles, ok_response, ok_with, resolve_profile, system::{fs_util, http},
};
use super::{get_json, preview_url, API, CLEAN_AV_RESULT};
use super::browse::{number, MULTI_CHUNK, UPDATE_CACHE, UPDATE_PARALLELISM};

// ------------ Installing Mods ------------
// Downloads a mod file from GameBanana, checks the archive and hands it to the mod library to install.

// Installs a GameBanana mod file that cannot be cancelled by the caller.
pub(crate) async fn install(app: &App, args: &[Value]) -> Result<Value, String> {
    install_with_cancel(app, args, None).await
}

// Installs a GameBanana mod file and logs whether it was cancelled, refused or failed.
pub(crate) async fn install_with_cancel(
    app: &App,
    args: &[Value],
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    let id_text = |index: usize| {
        args.get(index)
            .and_then(Value::as_u64)
            .map_or_else(|| "none".to_string(), |id| id.to_string())
    };
    log::info!(
        "gamebanana: install requested (game {}, mod {}, file {})",
        arg_str(args, 0).unwrap_or("active"),
        id_text(1),
        id_text(2),
    );
    let outcome = install_inner(app, args, cancel).await;
    match &outcome {
        Ok(value) if value.get("cancelled") == Some(&Value::Bool(true)) => {
            log::info!("gamebanana: install cancelled");
        }
        Ok(value) if value.get("success") == Some(&Value::Bool(false)) => {
            let reason = value.get("error").and_then(Value::as_str).unwrap_or("");
            log::warn!("gamebanana: install refused: {reason}");
        }
        Err(e) => log::warn!("gamebanana: install failed: {e}"),
        _ => {}
    }
    outcome
}

// Returns the reply for an install that was cancelled.
fn cancelled_response() -> Value {
    json!({ "success": false, "cancelled": true })
}

// Cancels a game's running mod downloads, or one mod file's when it is named.
pub(in crate::backend) async fn cancel_install(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile);
    let target = match (
        args.get(1).and_then(Value::as_u64),
        args.get(2).and_then(Value::as_u64),
    ) {
        (Some(mod_id), Some(file_id)) => Some((mod_id, file_id)),
        _ => None,
    };
    let stopped = cancel_fetches(game_id, target);
    log::info!("gamebanana: cancel requested for {stopped} {game_id} mod download(s)");
    Ok(ok_response())
}

// Flags matching downloads of a game to stop, skipping ones the caller cancels itself.
pub(super) fn cancel_fetches(game_id: &str, target: Option<(u64, u64)>) -> usize {
    let active = IN_FLIGHT.lock();
    let mut stopped = 0;
    for fetch in active.iter().filter(|f| f.game_id == game_id) {
        let hit = match target {
            Some(key) => fetch.key == key && !fetch.caller_cancel,
            None => !fetch.caller_cancel,
        };
        if hit {
            fetch.cancel.store(true, Ordering::SeqCst);
            stopped += 1;
        }
    }
    stopped
}

// Downloads and installs a mod file, skipping the download when that file is already installed.
async fn install_inner(
    app: &App,
    args: &[Value],
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    if !super::super::master_enabled(app) {
        return Ok(err_response("Turn on mod support first."));
    }

    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let Some(variant) = game_profiles::mod_variant(profile).map(str::to_string) else {
        return Ok(err_response(format!(
            "{} can't use mods.",
            game_profiles::display_name(profile)
        )));
    };
    let (Some(mod_id), Some(file_id)) = (
        args.get(1).and_then(Value::as_u64),
        args.get(2).and_then(Value::as_u64),
    ) else {
        return Ok(err_response("No mod file was specified."));
    };

    let title = arg_str(args, 3)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let label = title.clone().unwrap_or_else(|| "the mod".to_string());
    let publish =
        |message: &str, percent: f64| super::super::publish_progress(app, &profile_id, message, percent);

    let existing: Vec<super::super::GbEntry> = super::super::gamebanana_entries(app, &profile_id)
        .into_iter()
        .filter(|e| e.gb_mod_id == mod_id && e.gb_file_id == file_id)
        .collect();
    if !existing.is_empty() {
        log::info!(
            "gamebanana: file {file_id} of mod {mod_id} is already installed for {profile_id}, skipping the download"
        );
        let folders: Vec<&str> = existing.iter().map(|e| e.folder.as_str()).collect();
        return Ok(ok_with(json!({
            "alreadyInstalled": true,
            "installed": folders,
            "folder": folders[0],
            "enabled": existing.iter().any(|e| e.enabled),
        })));
    }

    let fetched = match fetch_gb_file(app, &profile_id, mod_id, file_id, &label, cancel).await {
        Ok(fetched) => fetched,
        Err(e) if e == fs_util::CANCELLED_MSG => return Ok(cancelled_response()),
        Err(e) => return Ok(err_response(e)),
    };
    if fetched.cancel_requested(app, &profile_id) {
        return Ok(cancelled_response());
    }

    let installing = format!("Installing {label}…");
    publish(&installing, INSTALL_PERCENT);
    let thumbnail = arg_str(args, 4)
        .map(str::to_string)
        .or_else(|| preview_url(&fetched.listing));
    let source = gb_source(&fetched, mod_id, file_id, thumbnail);

    let result = super::super::install_archive(
        app,
        &profile_id,
        &variant,
        &fetched.archive,
        source,
        super::super::ArchiveOptions {
            label: title.as_deref(),
            progress: Some((&installing, INSTALL_PERCENT, 99.0)),
            disabled: false,
        },
    )
    .await;
    let _ = std::fs::remove_dir_all(&fetched.staging);

    match result {
        Ok(installed) => {
            super::super::finish_progress(app, &profile_id, false);
            let ids = super::super::mod_ids_for_folders(app, &profile_id, &installed);
            super::super::profiles::add_to_active(app, &profile_id, &ids);
            super::super::notify_mods_changed(app, &profile_id);
            Ok(ok_with(json!({ "installed": installed })))
        }
        Err(e) => {
            super::super::finish_progress(app, &profile_id, true);
            Ok(err_response(e))
        }
    }
}

struct ActiveFetch {
    key: (u64, u64),
    game_id: String,
    cancel: Arc<AtomicBool>,
    caller_cancel: bool,
}

static IN_FLIGHT: parking_lot::Mutex<Vec<ActiveFetch>> = parking_lot::Mutex::new(Vec::new());

// Tells whether any GameBanana mod download is running.
pub(in crate::backend) fn any_in_flight() -> bool {
    !IN_FLIGHT.lock().is_empty()
}

pub(super) struct InFlight {
    key: (u64, u64),
    pub(super) cancel: Arc<AtomicBool>,
}

impl InFlight {
    // Registers a download of one mod file, giving nothing when that file is already downloading.
    pub(super) fn claim(
        game_id: &str,
        mod_id: u64,
        file_id: u64,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Option<Self> {
        let key = (mod_id, file_id);
        let mut active = IN_FLIGHT.lock();
        if active.iter().any(|f| f.key == key) {
            return None;
        }
        let caller_cancel = cancel.is_some();
        let cancel = cancel.unwrap_or_default();
        active.push(ActiveFetch {
            key,
            game_id: game_id.to_string(),
            cancel: cancel.clone(),
            caller_cancel,
        });
        Some(Self { key, cancel })
    }
}

impl Drop for InFlight {
    // Removes the download from the running list once it finishes.
    fn drop(&mut self) {
        IN_FLIGHT.lock().retain(|f| f.key != self.key);
    }
}

pub(super) struct ProgressGuard<F: FnOnce()> {
    finish: Option<F>,
}

impl<F: FnOnce()> ProgressGuard<F> {
    // Creates a guard that runs the finish step if the download ends early.
    pub(super) fn new(finish: F) -> Self {
        Self { finish: Some(finish) }
    }

    // Keeps the guard from running its finish step, once the download succeeded.
    pub(super) fn disarm(mut self) {
        self.finish = None;
    }
}

impl<F: FnOnce()> Drop for ProgressGuard<F> {
    // Runs the finish step when the guard was not disarmed.
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            finish();
        }
    }
}

struct Fetched {
    staging: PathBuf,
    archive: PathBuf,
    listing: Value,
    file: Value,
    _claim: InFlight,
}

const INSTALL_PERCENT: f64 = 90.0;

impl Fetched {
    // Tells whether the fetched file was cancelled, cleaning up its download and progress if so.
    fn cancel_requested(&self, app: &App, game_id: &str) -> bool {
        if !self._claim.cancel.load(Ordering::SeqCst) {
            return false;
        }
        let _ = std::fs::remove_dir_all(&self.staging);
        super::super::finish_progress(app, game_id, true);
        true
    }
}

// Tells whether a download error should not be retried: cancelled, too large, refused or disk full.
fn final_download_error(e: &str) -> bool {
    e == fs_util::CANCELLED_MSG
        || e == OVERSIZED_DOWNLOAD
        || e == TOO_LARGE_DOWNLOAD
        || e
            .strip_prefix("GameBanana returned ")
            .and_then(http::permanent_client_status)
            .is_some()
        || fs_util::classify(e) == fs_util::FailureKind::DiskFull
}

// Builds the library source record for a mod installed from GameBanana.
fn gb_source(fetched: &Fetched, mod_id: u64, file_id: u64, thumbnail: Option<String>) -> Value {
    json!({
        "kind": "gamebanana",
        "gbModId": mod_id,
        "gbFileId": file_id,
        "version": fetched.file.get("_sVersion").and_then(Value::as_str),
        "thumbnailUrl": thumbnail,
    })
}

// Tells whether GameBanana's virus scan marked a file clean.
pub(super) fn is_clean_file(file: &Value) -> bool {
    file.get("_sAvResult")
        .and_then(Value::as_str)
        .is_some_and(|av| av.eq_ignore_ascii_case(CLEAN_AV_RESULT))
}

// Returns a file name's words without numbers or version words, to match later uploads of it.
pub(super) fn file_family(name: &str) -> String {
    const VERSION_WORDS: [&str; 5] = ["v", "ver", "version", "update", "updated"];
    let lower = name.to_lowercase();
    let stem = match lower.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => lower.as_str(),
    };
    stem.split(|c: char| !c.is_alphabetic())
        .filter(|token| !token.is_empty() && !VERSION_WORDS.contains(token))
        .collect::<Vec<_>>()
        .join(" ")
}

// Picks the newest clean file of the same family uploaded after the installed one.
pub(super) fn update_target(listing: &Value, installed_file_id: u64) -> Option<&Value> {
    let files = listing.get("_aFiles")?.as_array()?;
    let clean = files.iter().filter(|f| is_clean_file(f));
    let installed = files
        .iter()
        .find(|f| f.get("_idRow").and_then(Value::as_u64) == Some(installed_file_id));
    let Some(installed) = installed else {
        return clean.max_by_key(|f| number(f, "_tsDateAdded"));
    };
    let family = file_family(installed.get("_sFile").and_then(Value::as_str).unwrap_or(""));
    let installed_at = number(installed, "_tsDateAdded");
    clean
        .filter(|f| f.get("_idRow").and_then(Value::as_u64) != Some(installed_file_id))
        .filter(|f| number(f, "_tsDateAdded") > installed_at)
        .filter(|f| file_family(f.get("_sFile").and_then(Value::as_str).unwrap_or("")) == family)
        .max_by_key(|f| number(f, "_tsDateAdded"))
}

// Downloads one GameBanana file into staging, refusing it unless its virus scan is clean and it is HTTPS.
async fn fetch_gb_file(
    app: &App,
    profile_id: &str,
    mod_id: u64,
    file_id: u64,
    label: &str,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<Fetched, String> {
    let claim = InFlight::claim(profile_id, mod_id, file_id, cancel)
        .ok_or_else(|| format!("{label} is already downloading. Wait for it to finish."))?;
    let cancel = claim.cancel.clone();
    let publish =
        |message: &str, percent: f64| super::super::publish_progress(app, profile_id, message, percent);

    let listing = get_json(&format!("{API}/Mod/{mod_id}/DownloadPage")).await?;
    let file = listing
        .get("_aFiles")
        .and_then(Value::as_array)
        .and_then(|files| {
            files
                .iter()
                .find(|f| f.get("_idRow").and_then(Value::as_u64) == Some(file_id))
        })
        .cloned()
        .ok_or("That file is no longer available.")?;

    let av = file
        .get("_sAvResult")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if !av.eq_ignore_ascii_case(CLEAN_AV_RESULT) {
        log::warn!("gamebanana: refusing file {file_id} — AV result \"{av}\"");
        return Err(format!(
            "GameBanana's virus scan reported \"{av}\" for this file, so Peebify won't install it."
        ));
    }

    let download_url = file
        .get("_sDownloadUrl")
        .and_then(Value::as_str)
        .ok_or("That file has no download link.")?
        .to_string();
    if !download_url.starts_with("https://") {
        log::warn!("gamebanana: refusing file {file_id} — download link is not HTTPS ({download_url})");
        return Err("GameBanana gave a download link that is not secure, so Peebify won't install it.".to_string());
    }
    let file_name = archive_file_name(
        file.get("_sFile")
            .and_then(Value::as_str)
            .unwrap_or("mod.zip"),
    );
    let expected_md5 = file
        .get("_sMd5Checksum")
        .and_then(Value::as_str)
        .map(str::to_string);
    let listed_size = file.get("_nFilesize").and_then(Value::as_u64).unwrap_or(0);

    publish(&format!("Downloading {label}…"), 1.0);
    let progress = ProgressGuard::new(|| super::super::finish_progress(app, profile_id, true));

    let state = app.backend();
    let downloads_root = state.user_data.join("mods").join(".downloads");
    super::super::prune_stale_staging(
        &downloads_root,
        std::time::Duration::from_secs(60 * 60 * 24),
    );
    let staging: PathBuf = downloads_root.join(format!(
        "{mod_id}-{file_id}-{}",
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not prepare a download: {e}"))?;
    let archive = staging.join(&file_name);

    let downloaded = http::with_retry(
        || async {
            let attempt = async {
                download(&download_url, &archive, listed_size, &cancel, |p| {
                    publish(&format!("Downloading {label}…"), (p * 0.8).clamp(1.0, 99.0))
                })
                .await?;
                archive_sanity_check(&archive)
            }
            .await;
            match attempt {
                Err(e) if final_download_error(&e) => Ok(Err(e)),
                other => other.map(Ok),
            }
        },
        3,
        1000,
        "GameBanana mod download",
    )
    .await
    .and_then(|r| r);
    let abandon = || {
        let _ = std::fs::remove_dir_all(&staging);
    };
    if let Err(e) = downloaded {
        if e == fs_util::CANCELLED_MSG {
            log::info!("gamebanana: download of {file_name} cancelled");
        }
        abandon();
        return Err(e);
    }

    if let Some(expected) = expected_md5.as_deref() {
        publish(&format!("Verifying {label}…"), 85.0);
        let hash_path = archive.clone();
        let hash_cancel = cancel.clone();
        let hashed = host::spawn_blocking(move || {
            fs_util::md5_file(&hash_path, &mut || hash_cancel.load(Ordering::SeqCst), &mut |_| {})
        })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        match hashed {
            Ok(actual) if actual.eq_ignore_ascii_case(expected) => {}
            Err(e) if e == fs_util::CANCELLED_MSG => {
                log::info!("gamebanana: download of {file_name} cancelled while it was verified");
                abandon();
                return Err(e);
            }
            Ok(actual) => {
                abandon();
                log::warn!("gamebanana: md5 mismatch for {file_name} ({actual} != {expected})");
                return Err(
                    "The downloaded file didn't match GameBanana's checksum, so it wasn't installed."
                        .to_string(),
                );
            }
            Err(e) => {
                abandon();
                log::warn!("gamebanana: could not hash {file_name}: {e}");
                return Err(
                    "Peebify couldn't check the downloaded file against GameBanana's checksum, so it wasn't installed."
                        .to_string(),
                );
            }
        }
    }

    progress.disarm();
    Ok(Fetched {
        staging,
        archive,
        listing,
        file,
        _claim: claim,
    })
}

// Fetches chosen fields for many mods in batches, failing only when every batch failed.
pub(super) async fn mod_multi(ids: &[u64], properties: &str) -> Result<HashMap<u64, Value>, String> {
    let requests = ids.chunks(MULTI_CHUNK).map(|chunk| {
        let csv = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let url = format!("{API}/Mod/Multi?_csvRowIds={csv}&_csvProperties={properties}");
        async move { (csv, get_json(&url).await) }
    });
    let mut out = HashMap::new();
    let mut succeeded = 0usize;
    let mut last_error = None;
    for (csv, result) in futures::future::join_all(requests).await {
        let json = match result {
            Ok(json) => json,
            Err(e) => {
                log::info!("gamebanana: skipped a batch of mods ({csv}) that GameBanana refused: {e}");
                last_error = Some(e);
                continue;
            }
        };
        succeeded += 1;
        for record in json.as_array().map(Vec::as_slice).unwrap_or_default() {
            if let Some(id) = record.get("_idRow").and_then(Value::as_u64) {
                out.insert(id, record.clone());
            }
        }
    }
    match last_error {
        Some(e) if succeeded == 0 => Err(e),
        _ => Ok(out),
    }
}

// ------------ Mod Updates ------------
// Checks whether newer files exist for installed GameBanana mods and updates them on request.

// Finds installed GameBanana mods with a newer upload, cached for an hour unless forced.
pub(in crate::backend) async fn check_updates(app: &App, args: &[Value]) -> Result<Value, String> {
    use futures::StreamExt;

    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile).to_string();
    let force = args.get(1).and_then(Value::as_bool).unwrap_or(false);

    if !force {
        if let Some(cached) = UPDATE_CACHE.get(&game_id) {
            return Ok(ok_with(json!({ "updates": cached })));
        }
    }

    let entries = super::super::gamebanana_entries(app, &game_id);
    if entries.is_empty() {
        UPDATE_CACHE.set(&game_id, Vec::new());
        return Ok(ok_with(json!({ "updates": [] })));
    }

    let ids: Vec<u64> = entries
        .iter()
        .map(|e| e.gb_mod_id)
        .collect::<HashSet<u64>>()
        .into_iter()
        .collect();
    let records = match mod_multi(&ids, "_idRow,_tsDateUpdated,_tsDateModified,_sVersion").await {
        Ok(records) => records,
        Err(e) => {
            log::warn!("gamebanana: update check failed: {e}");
            return Ok(err_response(e));
        }
    };

    let candidates: Vec<(usize, u64)> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let Some(record) = records.get(&entry.gb_mod_id) else {
                return false;
            };
            let updated = number(record, "_tsDateUpdated").max(number(record, "_tsDateModified"));
            match entry.installed_at {
                Some(installed) => updated as i64 > installed,
                None => true,
            }
        })
        .map(|(index, entry)| (index, entry.gb_mod_id))
        .collect();

    let checks: Vec<(usize, Result<Value, String>)> = futures::stream::iter(candidates)
        .map(|(index, gb_mod_id)| async move {
            let listing = get_json(&format!("{API}/Mod/{gb_mod_id}/DownloadPage")).await;
            (index, listing)
        })
        .buffer_unordered(UPDATE_PARALLELISM)
        .collect()
        .await;

    let mut updates = Vec::new();
    for (index, listing) in checks {
        let entry = &entries[index];
        let listing = match listing {
            Ok(listing) => listing,
            Err(e) => {
                log::warn!("gamebanana: could not read files for \"{}\": {e}", entry.name);
                continue;
            }
        };
        let Some(newest) = update_target(&listing, entry.gb_file_id) else {
            continue;
        };
        let Some(newest_id) = newest.get("_idRow").and_then(Value::as_u64) else {
            continue;
        };
        if newest_id == entry.gb_file_id {
            continue;
        }
        updates.push(json!({
            "modId": entry.mod_id,
            "name": entry.name,
            "fileId": newest_id,
            "version": newest
                .get("_sVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .or_else(|| records.get(&entry.gb_mod_id)?.get("_sVersion")?.as_str()),
        }));
    }
    updates.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or_default().to_lowercase())
    });

    log::info!(
        "gamebanana: {} of {} installed mod(s) for {game_id} have a newer upload",
        updates.len(),
        entries.len()
    );
    UPDATE_CACHE.set(&game_id, updates.clone());
    Ok(ok_with(json!({ "updates": updates })))
}

// Downloads a newer file for an installed GameBanana mod and replaces the old one with it.
pub(in crate::backend) async fn update_mod(app: &App, args: &[Value]) -> Result<Value, String> {
    if !super::super::master_enabled(app) {
        return Ok(err_response("Turn on mod support first."));
    }
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile).to_string();
    let Some(variant) = game_profiles::mod_variant(profile).map(str::to_string) else {
        return Ok(err_response(format!(
            "{} can't use mods.",
            game_profiles::display_name(profile)
        )));
    };
    let Some(local_id) = arg_str(args, 1).map(str::to_string) else {
        return Ok(err_response("No mod was specified."));
    };
    let Some(entry) = super::super::gamebanana_entries(app, &game_id)
        .into_iter()
        .find(|e| e.mod_id == local_id)
    else {
        return Ok(err_response(
            "That mod did not come from GameBanana, or it is no longer installed.",
        ));
    };

    let chosen = args.get(2).and_then(Value::as_u64);
    let cached_target = || {
        UPDATE_CACHE
            .get(&game_id)
            .and_then(|list| list.into_iter().find(|u| u["modId"].as_str() == Some(&local_id)))
            .and_then(|u| u["fileId"].as_u64())
    };
    let file_id = match chosen.or_else(cached_target) {
        Some(id) => id,
        None => {
            let listing = match get_json(&format!("{API}/Mod/{}/DownloadPage", entry.gb_mod_id)).await {
                Ok(listing) => listing,
                Err(e) => return Ok(err_response(e)),
            };
            match update_target(&listing, entry.gb_file_id).and_then(|f| f.get("_idRow")?.as_u64()) {
                Some(id) => id,
                None => return Ok(err_response(format!("{} is already up to date.", entry.name))),
            }
        }
    };
    if file_id == entry.gb_file_id {
        return Ok(err_response(format!("{} is already up to date.", entry.name)));
    }

    let label = entry.name.clone();
    let publish = |message: &str, percent: f64| super::super::publish_progress(app, &game_id, message, percent);
    let fetched = match fetch_gb_file(app, &game_id, entry.gb_mod_id, file_id, &label, None).await {
        Ok(fetched) => fetched,
        Err(e) if e == fs_util::CANCELLED_MSG => return Ok(cancelled_response()),
        Err(e) => return Ok(err_response(e)),
    };
    if fetched.cancel_requested(app, &game_id) {
        return Ok(cancelled_response());
    }

    let updating = format!("Updating {label}…");
    publish(&updating, INSTALL_PERCENT);
    let thumbnail = preview_url(&fetched.listing).or_else(|| entry.thumbnail_url.clone());
    let source = gb_source(&fetched, entry.gb_mod_id, file_id, thumbnail);
    let result = super::super::replace_mod(
        app,
        &game_id,
        &variant,
        &entry.folder,
        &fetched.archive,
        source,
        Some((&updating, INSTALL_PERCENT, 99.0)),
    )
    .await;
    let _ = std::fs::remove_dir_all(&fetched.staging);

    match result {
        Ok(folder) => {
            super::super::finish_progress(app, &game_id, false);
            if let Some(mut list) = UPDATE_CACHE.get(&game_id) {
                list.retain(|u| u["modId"].as_str() != Some(&local_id));
                UPDATE_CACHE.set(&game_id, list);
            }
            super::super::notify_mods_changed(app, &game_id);
            Ok(ok_with(json!({ "folderName": folder, "modId": local_id })))
        }
        Err(e) => {
            super::super::finish_progress(app, &game_id, true);
            Ok(err_response(e))
        }
    }
}

// ------------ Archive Downloads ------------
// The actual file download, with a size cap and a quick sanity check on the archive.
pub(super) const OVERSIZED_DOWNLOAD: &str =
    "GameBanana sent more data than the file size it announced, so the download was stopped.";

pub(super) const TOO_LARGE_DOWNLOAD: &str =
    "GameBanana sent a file larger than 8 GB, so the download was stopped.";

pub(super) const MAX_ARCHIVE_BYTES: u64 = 8 << 30;

// Returns why a download must stop when it grows past its announced size or the 8 GB cap.
pub(super) fn download_refusal(received: u64, announced: u64) -> Option<&'static str> {
    if announced > MAX_ARCHIVE_BYTES {
        Some(TOO_LARGE_DOWNLOAD)
    } else if announced > 0 {
        (received > announced).then_some(OVERSIZED_DOWNLOAD)
    } else {
        (received > MAX_ARCHIVE_BYTES).then_some(TOO_LARGE_DOWNLOAD)
    }
}

// Downloads a file to disk with the size limits, reporting percent done and stopping on cancel.
async fn download(
    url: &str,
    destination: &std::path::Path,
    listed_size: u64,
    cancel: &Arc<AtomicBool>,
    mut on_percent: impl FnMut(f64),
) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(fs_util::CANCELLED_MSG.to_string());
    }
    let job = http::ToolJob::new(Arc::clone(cancel));
    let refusal = |received: u64, announced: u64| {
        let announced = if announced > 0 { announced } else { listed_size };
        let refused = download_refusal(received, announced)?;
        log::warn!("gamebanana: {url} is refused ({received} received, {announced} announced): {refused}");
        Some(refused.to_string())
    };
    peebify_transfer::download_stream(
        &http::shared_transfer(),
        &job,
        url,
        destination,
        &refusal,
        &mut |written, announced| {
            let total = if announced > 0 { announced } else { listed_size };
            if total > 0 {
                on_percent((written as f64 / total as f64) * 100.0);
            }
        },
    )
    .await
    .map(|_| ())
    .map_err(|e| if e == peebify_transfer::files::CANCELLED { fs_util::CANCELLED_MSG.to_string() } else { e })
}

// Checks that a downloaded file is not empty and not a web page sent in place of the mod.
fn archive_sanity_check(path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;

    let mut head = [0u8; 512];
    let read = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("Could not read the downloaded file: {e}"))?;
    if read == 0 {
        return Err("The downloaded file was empty.".to_string());
    }
    let text = String::from_utf8_lossy(&head[..read]);
    let start = text.trim_start().to_ascii_lowercase();
    if start.starts_with("<!doctype") || start.starts_with("<html") {
        return Err(
            "GameBanana sent back a web page instead of the mod file. Try again in a moment."
                .to_string(),
        );
    }
    Ok(())
}

// Returns a safe file name for a downloaded archive, keeping its extension.
pub(super) fn archive_file_name(raw: &str) -> String {
    let (stem, extension) = match raw.rsplit_once('.') {
        Some((stem, extension)) if !stem.trim().is_empty() => {
            (stem, fs_util::sanitize_folder_name(extension))
        }
        _ => (raw, String::new()),
    };
    let stem = fs_util::sanitize_folder_name(stem);
    let stem = if stem.is_empty() { "mod".to_string() } else { stem };
    if extension.is_empty() {
        stem
    } else {
        format!("{stem}.{extension}")
    }
}
