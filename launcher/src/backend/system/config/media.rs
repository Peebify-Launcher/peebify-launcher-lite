// ------------ Media, Logs and Links ------------
// Custom wallpapers and game icons picked from disk, trusting only files actually picked in the dialog; opening the
// logs folder and external links; and wiping launcher data.
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::backend::{
    active_game_id, backend, err_response, library::{game_file_ops, game_profiles}, ok_response, ok_with, wrap_result,
};
use super::commands::{cancelled_pick, setting_log_value};
use super::set_config_value;
use super::super::fs_util::dialog::{open_folder, open_url, pick_file, Pick};
use super::super::host::App;
use super::super::platform;

const WALLPAPER_EXTENSIONS: [&str; 9] =
    ["mp4", "webm", "mov", "m4v", "png", "jpg", "jpeg", "webp", "gif"];
const ICON_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

// Returns the file extensions allowed for wallpapers or for game icons.
fn media_extensions(section: &str) -> &'static [&'static str] {
    match section {
        "wallpaper" => &WALLPAPER_EXTENSIONS,
        _ => &ICON_EXTENSIONS,
    }
}

// Returns the word used for wallpapers or game icons in error messages.
fn media_label(section: &str) -> &'static str {
    match section {
        "wallpaper" => "wallpaper",
        _ => "game icon",
    }
}

static PICKED_MEDIA: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

// Adds a path to the list of files picked in the dialog, once.
fn record_picked_media(path: PathBuf) {
    let mut picked = PICKED_MEDIA.lock();
    if !picked.contains(&path) {
        picked.push(path);
    }
}

// Tells whether the path was picked in the file dialog during this run.
fn was_picked(path: &Path) -> bool {
    PICKED_MEDIA.lock().iter().any(|p| p == path)
}

// Remembers a file the dialog returned when it is an absolute path of an allowed type.
fn remember_picked_media(section: &str, picked: &str) {
    let path = PathBuf::from(picked);
    if custom_media_path_ok(section, &path) {
        record_picked_media(path);
    }
}

// Tells whether a path is absolute and has an extension allowed for the section.
fn custom_media_path_ok(section: &str, path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                media_extensions(section)
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            })
}

// Parses a saved media slice into its clean stored form and the custom file it points to, if any.
fn parse_media_slice(section: &str, slice: &Value) -> Result<(Value, Option<PathBuf>), String> {
    let label = media_label(section);
    match slice.get("type").and_then(Value::as_str) {
        Some("default") => Ok((json!({ "type": "default", "path": null }), None)),
        Some("custom") => {
            let raw = slice.get("path").and_then(Value::as_str).unwrap_or_default();
            let path = PathBuf::from(raw);
            if !custom_media_path_ok(section, &path) {
                return Err(format!("That file can't be used as a {label}."));
            }
            Ok((json!({ "type": "custom", "path": raw }), Some(path)))
        }
        _ => Err(format!("The {label} setting was not understood.")),
    }
}

// Returns the file dialog filters offered for wallpapers or for game icons.
fn media_dialog_filters(section: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match section {
        "wallpaper" => &[
            ("Images and videos", &WALLPAPER_EXTENSIONS),
            ("Images", &["png", "jpg", "jpeg", "webp", "gif"]),
            ("Videos", &["mp4", "webm", "mov", "m4v"]),
        ],
        _ => &[
            ("All icons", &ICON_EXTENSIONS),
            ("Images", &["png", "jpg", "jpeg"]),
            ("Animated", &["gif", "webp"]),
        ],
    }
}

// Opens the file dialog for a custom wallpaper or icon and remembers the file picked.
pub(in crate::backend) async fn select_media_file(_app: &App, section: &str) -> Result<Value, String> {
    let title = if section == "wallpaper" { "Select Custom Wallpaper" } else { "Select Custom Game Icon" };
    let picked = pick_file(
        Pick {
            title: title.into(),
            filters: media_dialog_filters(section),
            ..Pick::default()
        },
    )
    .await?;
    let Some(path) = picked else {
        return Ok(cancelled_pick());
    };
    remember_picked_media(section, &path);
    Ok(ok_with(json!({ "path": path })))
}

// Saves one game's wallpaper or icon choice, refusing custom files not picked in the dialog.
pub(in crate::backend) async fn save_media_slice(app: &App, args: &[Value], section: &str) -> Result<Value, String> {
    let label = media_label(section);
    let payload = args.first().cloned().unwrap_or(Value::Null);
    if !payload.is_object() {
        return Ok(err_response(format!("The {label} setting was not understood.")));
    }

    let game_id = match payload.get("gameId") {
        None | Some(Value::Null) => active_game_id(app),
        Some(Value::String(id)) if id.is_empty() => active_game_id(app),
        Some(Value::String(id)) if game_profiles::is_known_game_id(id) => id.clone(),
        Some(other) => {
            log::warn!(
                "[config] Rejected a {section} save for an unknown game: {}",
                setting_log_value(&other.to_string())
            );
            return Ok(err_response("That is not a known game."));
        }
    };

    let slice_config = match payload.get("config") {
        Some(c) if !c.is_null() => c,
        _ => &payload,
    };
    let (slice_config, file) = match parse_media_slice(section, slice_config) {
        Ok(parsed) => parsed,
        Err(reason) => {
            log::warn!("[config] Rejected a {section} save for {game_id}: {reason}");
            return Ok(err_response(reason));
        }
    };
    if let Some(file) = &file {
        let stored = backend(app).config.get(&format!("{section}.{game_id}.path"));
        if stored.as_str() != file.to_str() && !was_picked(file) {
            log::warn!(
                "[config] Rejected a {section} save for {game_id}: {} was not picked",
                setting_log_value(&file.display().to_string())
            );
            return Ok(err_response(format!("Choose the {label} with the file picker.")));
        }
    }

    let mut slices = match backend(app).config.get(section) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    slices.retain(|id, _| game_profiles::is_known_game_id(id));
    slices.insert(game_id, slice_config);
    set_config_value(app, section, Value::Object(slices));

    Ok(ok_response())
}

// ------------ Logs, Folders and Links ------------
// Opening the logs folder and external links, and wiping launcher data.

// Finds the newest launch log in the logs folder, or None when there is none.
fn newest_launch_log(dir: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("launch-") && name.ends_with(".log"))
        .max()
        .map(|name| dir.join(name))
}

// Opens Explorer with the file selected and tells whether Explorer started.
fn reveal_in_explorer(file: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", file.to_string_lossy()))
        .spawn()
        .is_ok()
}

// Flushes the log and opens the logs folder with the newest launch log selected.
pub(in crate::backend) async fn open_logs_folder(app: &App) -> Result<Value, String> {
    super::super::logger::flush();
    let logs_dir = backend(app).logs_dir.clone();
    let _ = std::fs::create_dir_all(&logs_dir);
    let logs_str = logs_dir.to_string_lossy().to_string();

    if newest_launch_log(&logs_dir).is_some_and(|current| reveal_in_explorer(&current)) {
        return Ok(ok_with(json!({ "path": logs_str })));
    }

    match open_folder(&logs_dir) {
        Ok(()) => Ok(ok_with(json!({ "path": logs_str }))),
        Err(e) => {
            log::error!("[config] Failed to open logs folder: {e}");
            Ok(err_response(e))
        }
    }
}

const WIPE_BUSY_MSG: &str =
    "Finish or cancel the running download or uninstall before clearing launcher data.";

// Clears all launcher data and restarts, refusing while a job is running or a game is open.
pub(in crate::backend) async fn wipe_launcher_data(app: &App) -> Result<Value, String> {
    let uninstalling = game_profiles::GAME_IDS
        .iter()
        .any(|id| game_file_ops::is_uninstalling(id));
    if backend(app).engine.queue.is_busy()
        || uninstalling
        || crate::backend::mods::gamebanana::any_in_flight()
    {
        return Ok(err_response(WIPE_BUSY_MSG));
    }
    if let Some((game_id, _)) = backend(app).game.running_game() {
        return Ok(err_response(format!(
            "Close {} before clearing launcher data.",
            game_profiles::display_name(game_profiles::profile(&game_id))
        )));
    }

    let partials: Vec<(&'static str, std::path::PathBuf)> = {
        let config = &backend(app).config;
        game_profiles::GAME_IDS
            .iter()
            .filter(|id| {
                config
                    .get(&format!("games.{id}.gamePath"))
                    .as_str()
                    .is_none_or(str::is_empty)
            })
            .filter_map(|id| {
                config
                    .get(&format!("games.{id}.pendingInstall.path"))
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .map(|p| (*id, std::path::PathBuf::from(p)))
            })
            .collect()
    };
    let (mut files, mut bytes) = (0, 0);
    for (id, path) in &partials {
        let (f, b) = crate::backend::downloads::file_channels::discard_partial_install(path, id).await;
        (files, bytes) = (files + f, bytes + b);
    }
    if files > 0 {
        log::info!(
            "[config] Discarded {files} unfinished download file(s), {:.2} GB, before the data wipe",
            bytes as f64 / 1e9
        );
    }

    match platform::manage_windows_startup(false).await {
        Ok(note) => {
            log::info!("[config] Cleaned up startup methods during data wipe");
            if let Some(note) = note {
                log::warn!("[config] {note}");
            }
        }
        Err(e) => log::warn!("[config] Could not clean up startup methods during wipe: {e}"),
    }

    if let Err(e) = backend(app).config.wipe() {
        log::error!("[config] Failed to wipe launcher data: {e}");
        return Ok(err_response(e));
    }
    super::super::ui_state::wipe();

    super::super::process_utils::release_bound_helpers();
    super::super::logger::end_session("restart after the data wipe");
    super::super::window_manager::restart();
    Ok(ok_response())
}

// Opens an external link in the default browser, refusing an empty one.
pub(in crate::backend) async fn open_external_url(args: &[Value]) -> Result<Value, String> {
    let url = args.first().and_then(|v| v.as_str()).unwrap_or("");
    if url.trim().is_empty() {
        return Ok(err_response("Invalid URL provided."));
    }
    Ok(wrap_result(&format!("Failed to open external URL: {url}"), open_url(url)))
}

#[cfg(test)]
mod media_slice_tests {
    use super::*;

    #[test]
    fn a_default_slice_is_stored_without_a_path_or_extra_fields() {
        let (slice, file) = parse_media_slice(
            "wallpaper",
            &json!({ "type": "default", "path": r"C:\x.png", "junk": [1, 2, 3] }),
        )
        .unwrap();
        assert_eq!(slice, json!({ "type": "default", "path": null }));
        assert_eq!(file, None);
    }

    #[test]
    fn a_custom_slice_keeps_only_its_type_and_path() {
        let (slice, file) = parse_media_slice(
            "wallpaper",
            &json!({ "type": "custom", "path": r"D:\Walls\Night.MP4", "extra": { "big": "x" } }),
        )
        .unwrap();
        assert_eq!(slice, json!({ "type": "custom", "path": r"D:\Walls\Night.MP4" }));
        assert_eq!(file, Some(PathBuf::from(r"D:\Walls\Night.MP4")));
        assert!(
            parse_media_slice("gameIcons", &json!({ "type": "custom", "path": r"C:\i\icon.WebP" }))
                .is_ok()
        );
    }

    #[test]
    fn custom_paths_must_be_absolute_and_a_type_their_picker_offers() {
        for (section, path) in [
            ("wallpaper", json!("")),
            ("wallpaper", json!("wall.png")),
            ("wallpaper", json!(r"C:\Users\me\.ssh\id_rsa")),
            ("wallpaper", json!(r"C:\Users\me\notes.txt")),
            ("gameIcons", json!(r"C:\clips\intro.mp4")),
            ("gameIcons", json!(7)),
            ("gameIcons", Value::Null),
        ] {
            let slice = json!({ "type": "custom", "path": path });
            assert!(parse_media_slice(section, &slice).is_err(), "{section} {slice}");
        }
        assert!(parse_media_slice("wallpaper", &json!({ "type": "custom" })).is_err());
    }

    #[test]
    fn unknown_slice_shapes_are_refused() {
        for slice in [
            json!({}),
            json!({ "type": "remote", "path": null }),
            json!({ "type": 1 }),
            json!("custom"),
            Value::Null,
        ] {
            assert!(parse_media_slice("gameIcons", &slice).is_err(), "{slice}");
        }
    }

    #[test]
    fn only_files_from_the_picker_are_remembered() {
        let picked = PathBuf::from(r"C:\peebify-media-test\picked.png");
        let other = PathBuf::from(r"C:\peebify-media-test\other.png");
        record_picked_media(picked.clone());
        record_picked_media(picked.clone());
        assert!(was_picked(&picked));
        assert!(!was_picked(&other));
        assert_eq!(PICKED_MEDIA.lock().iter().filter(|p| **p == picked).count(), 1);
    }
}
