// ------------ Game Storage And Disk Space ------------
// What a game's folder holds (game files, screenshots, clips), the free space on its drive, and the default install
// folder with the installs found there.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{
    arg_str, err_response, library::{game_file_ops, game_profiles}, named_known_profile, ok_with, resolve_profile,
};
use super::{configured_game_path, missing_install_error, pending_install_key};
use super::download::profile_arg;

// ------------ Game Storage ------------
// Measures how much disk a game uses, for the Storage section on the Games settings tab: the install folder, the
// game's mods folder and the screenshots and clips Peebify saved for it, plus free space on the drive.
const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "jxr"];
const VIDEO_EXT: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v"];

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct MediaTally {
    pub(super) bytes: u64,
    pub(super) screenshots: u64,
    pub(super) clips: u64,
}

// Measures the game's install, mods, shaders and saved media, plus the drive's free space.
pub(in crate::backend) async fn get_game_storage(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = arg_str(args, 0).filter(|id| game_profiles::is_known_game_id(id)) else {
        return Ok(err_response("Unknown game."));
    };
    let game_id = game_id.to_string();
    let profile = match named_known_profile(Some(&game_id)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_path = configured_game_path(app, game_profiles::profile_id(profile));
    let mods = crate::backend::mods::storage_dir(app, &game_id);
    let capture_root = crate::backend::overlay::capture_dir(app);
    let media_dir = capture_root.join(crate::backend::overlay::capture::game_folder(&game_id));
    let shader_dir =
        game_profiles::shader_profile(profile).map(|_| crate::backend::shaders::status::game_dir(app, &game_id));
    let (handle, gpu) = (app.clone(), app.backend().shaders.gpu());

    let measured = host::spawn_blocking(move || {
        let game_dir = PathBuf::from(&game_path);
        let has_game = !game_path.is_empty() && game_dir.is_dir();
        let size = |dir: &Path| crate::backend::system::fs_util::directory_size(dir);
        let mut game_bytes = if has_game { size(&game_dir) } else { 0 };

        let mods = mods.map(|(dir, installed, enabled)| {
            let bytes = if dir.is_dir() { size(&dir) } else { 0 };
            if has_game && dir.starts_with(&game_dir) {
                game_bytes = game_bytes.saturating_sub(bytes);
            }
            json!({ "bytes": bytes, "installed": installed, "enabled": enabled })
        });

        let media = if media_dir.is_dir() {
            tally_media(&media_dir)
        } else {
            MediaTally::default()
        };

        let shaders = shader_dir.map(|dir| {
            let on_disk = dir.is_dir();
            let bytes = if on_disk { size(&dir) } else { 0 };
            let state = crate::backend::shaders::status::load_state(&dir);
            let windows = gpu
                .as_ref()
                .and_then(|gpu| crate::backend::shaders::d3dsdisk::launched_bytes(&handle, &game_id, &state, gpu));
            let driver = gpu.as_ref().filter(|_| windows.is_some());
            let driver = driver.and_then(|gpu| crate::backend::shaders::cache::on_disk(gpu.vendor, &state.cache_keys));
            let cache = driver.or(state.cache_bytes).unwrap_or(0) + windows.unwrap_or(0);
            json!({ "bytes": bytes, "cacheBytes": cache, "windowsBytes": windows.unwrap_or(0) })
        });

        let unknown = has_game.then(|| super::super::validator::Record::load(&game_dir).unknown()).flatten();
        let probe = if has_game { game_dir.clone() } else { capture_root };
        let disk = crate::backend::system::fs_util::disk_space_for(&probe);
        let drive = crate::backend::system::fs_util::drive_root(&probe.to_string_lossy()).unwrap_or_default();

        json!({
            "gamePath": if has_game { game_path } else { String::new() },
            "gameBytes": game_bytes,
            "mods": mods,
            "shaders": shaders,
            "media": {
                "bytes": media.bytes,
                "screenshots": media.screenshots,
                "clips": media.clips,
            },
            "unknownFiles": unknown.map(|unknown| unknown.files),
            "unknownBytes": unknown.map(|unknown| unknown.bytes),
            "drive": drive.trim_end_matches('\\'),
            "free": disk.map(|(free, _)| free),
            "total": disk.map(|(_, total)| total),
        })
    })
    .await
    .map_err(|e| e.to_string())?;

    Ok(ok_with(measured))
}

// Adds up the bytes, screenshots and clips in a media folder, skipping hidden folders.
pub(super) fn tally_media(dir: &Path) -> MediaTally {
    let mut tally = MediaTally::default();
    crate::backend::system::fs_util::walk_files(dir, &AtomicBool::new(false), |path, len| {
        let hidden = path
            .strip_prefix(dir)
            .is_ok_and(|rel| rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
        if hidden {
            return;
        }
        tally.bytes = tally.bytes.saturating_add(len);
        match media_kind(path) {
            Some(MediaKind::Image) => tally.screenshots += 1,
            Some(MediaKind::Video) => tally.clips += 1,
            None => {}
        }
    });
    tally
}

#[derive(Debug, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

// Tells whether a file is an image or a video by its extension.
fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Image)
    } else if VIDEO_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

// ------------ Disk Space And Default Folders ------------
// The free space and default install folder commands, and the startup scan that adopts a game it finds already sitting in one of the default folders.

// Returns free and total space for the drive holding the given path, falling back to user data.
pub(in crate::backend) async fn get_disk_space(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = arg_str(args, 0).unwrap_or("");
    let probe = crate::backend::system::fs_util::existing_probe_dir(Path::new(target))
        .or_else(|| crate::backend::system::fs_util::existing_probe_dir(&app.backend().user_data))
        .or_else(|| std::env::var("USERPROFILE").ok());
    let Some(probe) = probe else {
        return Ok(err_response("Could not resolve a probe path."));
    };

    match crate::backend::system::fs_util::disk_free_total(&probe) {
        Ok((free, total)) => Ok(ok_with(
            json!({ "free": free, "total": total, "path": probe }),
        )),
        Err(e) => {
            log::error!("Failed to read disk space: {e}");
            Ok(err_response(e))
        }
    }
}

// Tells whether the config records an unfinished install with a path for the game.
fn has_pending_install(config: &crate::backend::system::config::LauncherConfig, profile_id: &str) -> bool {
    config
        .get(&pending_install_key(profile_id))
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
}

// Adds games found in the default install folders to the library and returns their ids.
pub(crate) async fn adopt_default_location_installs(app: &App) -> Vec<String> {
    game_file_ops::recover_interrupted_moves(app).await;
    let config = app.backend().config.clone();
    let mut adopted = Vec::new();

    for id in game_profiles::GAME_IDS {
        let configured = config.get(&format!("games.{id}.gamePath"));
        if !configured.as_str().unwrap_or("").is_empty() {
            continue;
        }
        if has_pending_install(&config, id) {
            log::debug!("Startup scan: {id} has an unfinished install, so it is not adopted.");
            continue;
        }
        let profile = game_profiles::profile(id);
        let found = host::spawn_blocking(move || game_profiles::install_in_default_dirs(profile))
            .await
            .unwrap_or(None);
        let Some(path) = found else {
            continue;
        };
        log::info!(
            "Startup scan: {} is already installed at {path}, adding it to the library.",
            game_profiles::display_name(profile)
        );
        crate::backend::system::config::set_config_value(app, &format!("games.{id}.gamePath"), json!(path));
        game_profiles::resolve_audio_language(app, profile, Path::new(&path), None).await;
        adopted.push(id.to_string());
    }

    if adopted.is_empty() {
        log::debug!("Startup scan: no unregistered games in Peebify's default install folders.");
    }
    adopted
}

// Reports whether the game's folder is missing, too deep or not writable, with the message to show.
pub(in crate::backend) async fn get_install_path_health(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let (profile, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    let game_path = configured_game_path(app, profile_id);

    let too_deep = (!game_path.is_empty())
        .then(|| game_profiles::path_budget_error(Path::new(&game_path), profile))
        .flatten();
    let (not_writable, missing) = if game_path.is_empty() {
        (false, None)
    } else {
        let path = game_path.clone();
        host::spawn_blocking(move || {
            let not_writable = crate::backend::system::fs_util::dir_denies_writes(Path::new(&path));
            let missing = missing_install_error(game_profiles::display_name(profile), &path);
            (not_writable, missing)
        })
        .await
        .unwrap_or((false, None))
    };
    let message = missing.clone().or_else(|| too_deep.clone()).or_else(|| {
        not_writable.then(|| crate::backend::system::fs_util::not_writable_message(Path::new(&game_path)))
    });

    Ok(ok_with(json!({
        "gameId": profile_id,
        "path": game_path,
        "tooDeep": too_deep.is_some(),
        "notWritable": not_writable,
        "missing": missing.is_some(),
        "message": message,
    })))
}

// Returns the first writable default install folder for the game, or why none could be used.
pub(in crate::backend) async fn get_default_install_path(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let opts = args.first().cloned().unwrap_or(Value::Null);
    let profile = match resolve_profile(app, opts.get("gameId").and_then(|v| v.as_str())) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };

    let attempts = game_profiles::default_install_dirs(profile);
    let mut last_error: Option<String> = None;
    for (_, dir) in &attempts {
        match crate::backend::system::fs_util::preview_writable(dir) {
            Ok(()) => {
                return Ok(ok_with(json!({
                    "path": dir.to_string_lossy(),
                    "maxRootLength": game_profiles::max_install_root_len(profile),
                    "folderName": game_profiles::install_folder_name(profile),
                })));
            }
            Err(e) => {
                log::warn!(
                    "Default install path candidate {} unwritable: {e}",
                    dir.display()
                );
                last_error = Some(e);
            }
        }
    }

    let message = match &last_error {
        Some(e) if e.to_lowercase().contains("denied") || e.to_lowercase().contains("access") => {
            "Could not create the default install folder. Pick a folder you have write access to."
                .to_string()
        }
        Some(e) => e.clone(),
        None => "Could not resolve a writable default install path.".to_string(),
    };
    Ok(err_response(message))
}
