// ------------ Screenshot Capture ------------
// Takes screenshots of the game window (Windows only, through Windows Graphics Capture), saves them into a per-game folder and keeps small thumbnails for the gallery.
// It also lists, shows, copies and deletes captures for the gallery and the overlay; clips from the recorder show up in the same list.
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use windows::Win32::Foundation::HWND;

use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, ok_with};
use gallery::{capture_kind, hide_dir, inside_capture_dir, missing_response, screenshot_thumb, Located};
use frame_grab::capture_window;

const FRAME_POOL_DEPTH: i32 = 3;

const FRAME_TIMEOUT_MS: u64 = 1500;

// Tells whether this Windows can capture a window, answering no when it cannot ask.
pub fn is_supported() -> bool {
    windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

// ------------ Saving Screenshots ------------
// Writes the frame out as PNG or JPEG. The overlay hotkey calls this, and a press is skipped while the last one is still being saved.

// Saves the image to a partial file first and only then puts it in place.
fn encode(image: &image::RgbImage, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    let partial = path.with_file_name(name);
    let written = encode_to(image, &partial, format, quality)
        .and_then(|()| crate::backend::system::fs_util::finalize_replace(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

// Encodes the image as JPEG at the given quality or as a fast PNG into the file.
fn encode_to(image: &image::RgbImage, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let (width, height) = image.dimensions();
    let file = std::fs::File::create(path).map_err(|e| {
        save_error(
            "Could not save the screenshot",
            path.parent().unwrap_or(path),
            &e,
        )
    })?;
    let mut writer = std::io::BufWriter::new(file);

    match format {
        "jpeg" => {
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality);
            encoder
                .encode_image(image)
                .map_err(|e| format!("Could not save the screenshot: {e}"))?;
        }
        _ => {
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                &mut writer,
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Up,
            );
            use image::ImageEncoder;
            encoder
                .write_image(image, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|e| format!("Could not save the screenshot: {e}"))?;
        }
    }
    writer
        .into_inner()
        .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not save the screenshot", e.error()))?;
    Ok(())
}

static SHOOTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Takes a screenshot, skipping the press while one is still saving, and announces a failure.
pub(in crate::backend) async fn take_screenshot(app: &App, args: &[Value]) -> Result<Value, String> {
    if SHOOTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        log::debug!("capture: a screenshot is already being saved, so this press was skipped");
        return Ok(ok_with(json!({ "skipped": true })));
    }
    let outcome = take_screenshot_inner(app, args).await;
    SHOOTING.store(false, std::sync::atomic::Ordering::Release);
    let failed = match &outcome {
        Ok(value) if value.get("success") == Some(&Value::Bool(false)) => Some(
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("The screenshot failed."),
        ),
        Err(e) => Some(e.as_str()),
        _ => None,
    };
    if let Some(error) = failed {
        let _ = app.emit("overlay-capture-failed", json!({ "error": error }));
    }
    outcome
}

// Captures the game window and saves it with its thumbnail into the game's capture folder.
async fn take_screenshot_inner(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw_hwnd) = super::game_hwnd().map(|h| h as i64) else {
        return Ok(err_response("No game is running."));
    };

    let state = app.backend();
    let game_id = arg_str(args, 0)
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| state.overlay.capture_game_id());
    let format = state
        .config
        .get("behavior.overlayShotFormat")
        .as_str()
        .unwrap_or("png")
        .to_string();
    let quality = state
        .config
        .get("behavior.overlayShotQuality")
        .as_str()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(90)
        .clamp(40, 100);

    let root = super::capture_dir(app);
    let directory = root.join(game_folder(&game_id));
    if let Err(e) = std::fs::create_dir_all(&directory) {
        return Ok(err_response(save_error(
            "Could not create the captures folder",
            &directory,
            &e,
        )));
    }

    let extension = if format == "jpeg" { "jpg" } else { "png" };
    let path: PathBuf = capture_path(&directory, &game_id, extension);

    let thumb = screenshot_thumb(&root, &path);
    let outcome = host::spawn_blocking({
        let path = path.clone();
        move || -> Result<(), String> {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                )
            };
            let frame = capture_window(HWND(raw_hwnd as *mut core::ffi::c_void))?;
            let image = frame_to_rgb(frame)?;
            encode(&image, &path, &format, quality)?;
            if let Err(e) = write_thumbnail(&image, &thumb) {
                log::debug!("capture: no screenshot thumbnail: {e}");
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| format!("the screenshot task failed: {e}"))?;

    match outcome {
        Ok(()) => {
            log::info!("capture: saved {}", path.display());
            let payload = json!({ "path": path.to_string_lossy(), "gameId": game_id });
            let _ = app.emit("overlay-capture", payload.clone());
            Ok(ok_with(payload))
        }
        Err(e) => {
            log::warn!("capture: {e}");
            Ok(err_response(e))
        }
    }
}

pub(in crate::backend) mod clipboard;
mod frame_grab;
mod gallery;
pub(in crate::backend) mod notes;
pub(super) use frame_grab::{
    client_region, create_device, frame_to_rgb, read_texture, visible_region, window_item, Device, Region,
};
pub(in crate::backend) use gallery::{
    capture_status, delete_capture, game_folder, list_captures, open_screenshot_folder, reveal_capture,
};
pub(super) use gallery::{
    blocked_message, capture_path, save_error, thumb_path, unique_path, write_thumbnail, THUMB_DIR,
};
pub use frame_grab::Frame;

#[cfg(test)]
mod tests;
