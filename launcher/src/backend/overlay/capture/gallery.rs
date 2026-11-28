// ------------ Capture Files And Gallery ------------
// How capture files are named and where they live, their preview images, the gallery's list newest first with its
// notes, and deleting a capture through the Recycle Bin.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use windows::core::{Ref, HRESULT, PCWSTR};
use windows::Win32::UI::Shell::{IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem};

use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, ok_with};
use super::frame_grab::frame_to_rgb;
use super::{is_supported, notes};

// ------------ Names and Thumbnails ------------
// How capture files are named and where they live, plus the small preview images, including the background pass that fills in missing ones.

// Builds a capture file name from the game's prefix and the local date and time.
pub fn timestamped_name(game_id: &str, extension: &str) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
    format!("{} {now}.{extension}", name_prefix(game_id))
}

// Gives the name prefix for a game, a safe slug for unknown ids or the default game id.
pub(super) fn name_prefix(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        return game_id.to_string();
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id).replace(' ', "_");
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Returns a free path in the folder for a new capture of the game.
pub(in crate::backend::overlay) fn capture_path(directory: &Path, game_id: &str, extension: &str) -> PathBuf {
    unique_path(directory, &timestamped_name(game_id, extension))
}

// Returns the path for the file name, adding a number in brackets when the name is taken.
pub(in crate::backend::overlay) fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (file_name.to_string(), String::new()),
    };
    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", chrono::Utc::now().timestamp()))
}

// Reads the moment a capture was taken from its file name, or nothing for other names.
pub(super) fn taken_at_from_name(name: &str) -> Option<i64> {
    use chrono::TimeZone;
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let (_, rest) = stem.split_once(' ')?;
    let stamp = rest.get(..19)?;
    let naive = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H-%M-%S").ok()?;
    let local = chrono::Local.from_local_datetime(&naive);
    local
        .single()
        .or_else(|| local.earliest())
        .map(|t| t.timestamp_millis())
}

// Tells whether a file is a screenshot or a clip by its extension, or nothing otherwise.
pub(super) fn capture_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => "screenshot",
        "mp4" | "mkv" | "webm" => "clip",
        _ => return None,
    })
}

pub(in crate::backend::overlay) const THUMB_DIR: &str = ".thumbs";

// Returns the thumbnail path of a clip, named from the clip's file stem.
pub(in crate::backend::overlay) fn thumb_path(root: &Path, capture: &Path) -> PathBuf {
    let stem = capture
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    root.join(THUMB_DIR).join(format!("pending-{stem}.jpg"))
}

// Returns the thumbnail path of a screenshot, named from its full file name.
pub(super) fn screenshot_thumb(root: &Path, capture: &Path) -> PathBuf {
    let name = capture
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    root.join(THUMB_DIR).join(format!("shot-{name}.jpg"))
}

// Returns the thumbnail path that fits the capture's kind, or nothing for other files.
pub(super) fn capture_thumb(root: &Path, capture: &Path) -> Option<PathBuf> {
    match capture_kind(capture)? {
        "clip" => Some(thumb_path(root, capture)),
        _ => Some(screenshot_thumb(root, capture)),
    }
}

pub(super) const THUMB_WIDTH: u32 = 320;
pub(super) const THUMB_QUALITY: u8 = 80;

// Marks the folder hidden in Explorer, leaving it alone when it already is.
pub(super) fn hide_dir(dir: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
    };
    let wide = crate::backend::system::process_utils::wide_path(dir);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_HIDDEN != 0 {
        return;
    }
    if unsafe { SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN) } == 0 {
        log::debug!("capture: could not hide {}", dir.display());
    }
}

// Scales a size down to the thumbnail width, keeping small images as they are.
pub(super) fn thumb_size(width: u32, height: u32) -> (u32, u32) {
    if width <= THUMB_WIDTH {
        return (width, height);
    }
    let scaled = (height as u64 * THUMB_WIDTH as u64 / width as u64).max(1) as u32;
    (THUMB_WIDTH, scaled)
}

// Writes a small JPEG thumbnail of the image, replacing the old one only once it is whole.
pub(in crate::backend::overlay) fn write_thumbnail(image: &image::RgbImage, dest: &Path) -> Result<(), String> {
    let (width, height) = image.dimensions();
    let (thumb_width, thumb_height) = thumb_size(width, height);
    let scaled;
    let small = if thumb_width < width {
        scaled = image::imageops::thumbnail(image, thumb_width, thumb_height);
        &scaled
    } else {
        image
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not create the thumbnail folder", &e))?;
        hide_dir(parent);
    }
    let tmp = PathBuf::from(format!("{}.tmp", dest.display()));
    let written = (|| {
        let file = std::fs::File::create(&tmp)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not write the thumbnail", &e))?;
        let mut writer = std::io::BufWriter::new(file);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, THUMB_QUALITY)
            .encode_image(small)
            .map_err(|e| format!("Could not encode the thumbnail: {e}"))?;
        writer
            .into_inner()
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not write the thumbnail", e.error()))?;
        crate::backend::system::fs_util::finalize_replace(&tmp, dest)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

const BACKFILL_BATCH: usize = 200;
const BACKFILL_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

static BACKFILLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static BACKFILL_FAILED: parking_lot::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    parking_lot::Mutex::new(None);

// Tells whether a thumbnail can be made for the capture and has not failed before.
fn can_backfill(capture: &Path) -> bool {
    let decodable = capture
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "mp4"));
    decodable
        && !BACKFILL_FAILED
            .lock()
            .as_ref()
            .is_some_and(|failed| failed.contains(capture))
}

// Returns where a missing thumbnail should be made, or nothing when none is needed.
pub(super) fn backfill_target(root: &Path, capture: &Path, has_thumb: bool) -> Option<PathBuf> {
    (!has_thumb && can_backfill(capture))
        .then(|| capture_thumb(root, capture))
        .flatten()
}

// Makes one missing thumbnail from a screenshot or a clip's frame, doing nothing if it exists.
fn backfill_one(capture: &Path, thumb: &Path) -> Result<(), String> {
    if thumb.is_file() || !capture.is_file() {
        return Ok(());
    }
    if capture_kind(capture) == Some("clip") {
        let frame = super::super::recorder::clip_frame(capture)?;
        return write_thumbnail(&frame_to_rgb(frame)?, thumb);
    }
    let decoded = image::ImageReader::open(capture)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let (width, height) = thumb_size(decoded.width(), decoded.height());
    let small = if width < decoded.width() {
        decoded.thumbnail_exact(width, height)
    } else {
        decoded
    };
    write_thumbnail(&small.to_rgb8(), thumb)
}

// Tells whether the overlay is recording a clip right now.
fn recording(app: &App) -> bool {
    app.try_backend()
        .is_some_and(|state| state.overlay.active_recording_path().is_some())
}

// Makes missing thumbnails on a low-priority thread, one pass at a time, skipping clips while recording.
fn backfill_thumbs(app: App, missing: Vec<(PathBuf, PathBuf)>) {
    use std::sync::atomic::Ordering;
    if missing.is_empty() || BACKFILLING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("capture-thumbs".into())
        .spawn(move || {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
            };
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            let mut made = 0usize;
            for (capture, thumb) in missing.into_iter().take(BACKFILL_BATCH) {
                if capture_kind(&capture) == Some("clip") && recording(&app) {
                    continue;
                }
                match backfill_one(&capture, &thumb) {
                    Ok(()) => made += 1,
                    Err(e) => {
                        log::debug!("capture: no thumbnail for {}: {e}", capture.display());
                        BACKFILL_FAILED
                            .lock()
                            .get_or_insert_with(Default::default)
                            .insert(capture);
                    }
                }
                std::thread::sleep(BACKFILL_PAUSE);
            }
            log::debug!("capture: made {made} capture thumbnail(s)");
            BACKFILLING.store(false, Ordering::Release);
        });
    if let Err(e) = spawned {
        log::warn!("capture: could not start making thumbnails: {e}");
        BACKFILLING.store(false, Ordering::Release);
    }
}

// Returns the folder name for a game's captures, its display name when known.
pub(in crate::backend) fn game_folder(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        let pretty = crate::backend::system::fs_util::sanitize_folder_name(
            crate::backend::library::game_profiles::display_name(
                crate::backend::library::game_profiles::profile(game_id),
            ),
        );
        if !pretty.is_empty() {
            return pretty;
        }
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id);
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Reads the game id from a capture's file name, when it starts with a known one.
pub(super) fn game_id_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let slug = name.split(' ').next()?;
    crate::backend::library::game_profiles::is_known_game_id(slug).then(|| slug.to_string())
}

// Builds the message shown when Windows blocks saving to the capture folder.
pub(in crate::backend::overlay) fn blocked_message(folder: &Path) -> String {
    format!(
        "Windows would not let Peebify save to {}. If Controlled folder access is on, allow Peebify Launcher there, or choose another capture folder in Settings.",
        folder.display()
    )
}

// Builds a save error, naming Controlled folder access when Windows denied access.
pub(in crate::backend::overlay) fn save_error(context: &str, folder: &Path, e: &std::io::Error) -> String {
    if crate::backend::system::fs_util::is_access_denied(e) {
        blocked_message(folder)
    } else {
        crate::backend::system::fs_util::fmt_io(context, e)
    }
}

// ------------ Capture Gallery ------------
// Lists everything in the captures folder newest first with its notes (favourite, clip length), finds a capture again
// safely when you show, copy or delete it, and opens a game's screenshot folder.

// Adds every non-empty screenshot and clip in one folder to the list.
pub(super) fn collect_captures(
    dir: &Path,
    out: &mut Vec<(std::time::SystemTime, PathBuf, u64, bool)>,
) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(kind) = capture_kind(&path) else {
            continue;
        };
        let clip = kind == "clip";
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        out.push((modified, path, meta.len(), clip));
    }
}

// Gathers captures from the root folder and its game folders, skipping hidden dot folders.
pub(super) fn walk_captures(root: &Path) -> Vec<(std::time::SystemTime, PathBuf, u64, bool)> {
    let mut entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)> = Vec::new();
    collect_captures(root, &mut entries);
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        collect_captures(&entry.path(), &mut entries);
    }
    entries
}

// Returns when a capture was taken, from its name or else its modified time.
pub(super) fn taken_at_ms(path: &Path, modified: std::time::SystemTime) -> i64 {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(taken_at_from_name)
        .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis())
}

// Sorts captures by when they were taken, newest first, and keeps at most the given number.
pub(super) fn newest_first(
    entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)>,
    max: usize,
) -> Vec<(i64, PathBuf, u64, bool)> {
    let mut dated: Vec<(i64, PathBuf, u64, bool)> = entries
        .into_iter()
        .map(|(modified, path, size, clip)| (taken_at_ms(&path, modified), path, size, clip))
        .collect();
    dated.sort_by_key(|(taken, _, _, _)| std::cmp::Reverse(*taken));
    dated.truncate(max);
    dated
}

// Lists captures newest first with thumbnails and notes, and starts making missing thumbnails.
pub(in crate::backend) async fn list_captures(app: &App) -> Result<Value, String> {
    const MAX: usize = 5000;
    let directory = super::super::capture_dir(app);

    let root = directory.clone();
    let app = app.clone();
    let captures = host::spawn_blocking(move || {
        let listed = newest_first(walk_captures(&root), MAX);
        let thumbs: std::collections::HashSet<std::ffi::OsString> =
            std::fs::read_dir(root.join(THUMB_DIR))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name())
                .collect();
        let keys: Vec<Option<String>> = listed
            .iter()
            .map(|(_, path, _, _)| notes::key(&root, path))
            .collect();
        let clips: Vec<(&str, &Path)> = listed
            .iter()
            .zip(&keys)
            .filter(|((_, _, _, clip), _)| *clip)
            .filter_map(|((_, path, _, _), key)| Some((key.as_deref()?, path.as_path())))
            .collect();
        let notes = notes::Notes::listed(&root, &clips, listed.len() < MAX);
        let mut missing = Vec::new();
        let captures = listed
            .iter()
            .zip(&keys)
            .map(|((taken, path, size, clip), key)| {
                let wanted = capture_thumb(&root, path);
                let has_thumb = wanted
                    .as_deref()
                    .and_then(Path::file_name)
                    .is_some_and(|name| thumbs.contains(name));
                let thumb = wanted.filter(|_| has_thumb);
                if let Some(dest) = backfill_target(&root, path, has_thumb) {
                    missing.push((path.clone(), dest));
                }
                json!({
                    "path": path.to_string_lossy(),
                    "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    "sizeBytes": size,
                    "kind": if *clip { "clip" } else { "screenshot" },
                    "takenAt": chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*taken)
                        .map(|t| t.to_rfc3339()),
                    "gameId": game_id_of(path),
                    "thumbPath": thumb.map(|t| t.to_string_lossy().to_string()),
                    "favourite": key.as_deref().is_some_and(|key| notes.favourite(key)),
                    "durationMs": key.as_deref().and_then(|key| notes.length(key)),
                })
            })
            .collect::<Vec<Value>>();
        backfill_thumbs(app, missing);
        captures
    })
    .await
    .map_err(|e| format!("the capture listing failed: {e}"))?;

    Ok(ok_with(json!({
        "captures": captures,
        "folder": directory.to_string_lossy(),
    })))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Located {
    Present(PathBuf),
    Missing(PathBuf),
}

// Finds a given path inside the captures folder, or nothing when it points elsewhere.
pub(super) fn inside_capture_dir(app: &App, raw: &str) -> Option<Located> {
    let configured = super::super::capture_dir(app);
    if !lexically_local_to(&configured, raw) {
        return None;
    }
    let directory = configured.canonicalize().ok()?;
    locate_capture(&directory, Path::new(raw))
}

// Tells whether a network path stays under the configured captures folder before touching it.
pub(super) fn lexically_local_to(configured: &Path, raw: &str) -> bool {
    let norm = |text: &str| text.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let raw = norm(raw);
    if !raw.starts_with(r"\\") {
        return true;
    }
    let dir = norm(&configured.to_string_lossy());
    !dir.is_empty() && raw.starts_with(&format!("{dir}\\"))
}

// Resolves a capture path under the root, telling a present file from one already gone.
pub(super) fn locate_capture(root: &Path, raw: &Path) -> Option<Located> {
    use std::path::Component;
    if !raw.is_absolute()
        || capture_kind(raw).is_none()
        || raw
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    match raw.canonicalize() {
        Ok(path) => (path.starts_with(root) && capture_kind(&path).is_some())
            .then_some(Located::Present(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut tail = Vec::new();
            let mut base = raw;
            let resolved = loop {
                tail.push(base.file_name()?);
                base = base.parent()?;
                if let Ok(dir) = base.canonicalize() {
                    break dir;
                }
            };
            let path = tail.iter().rev().fold(resolved, |path, part| path.join(part));
            path.starts_with(root).then_some(Located::Missing(path))
        }
        Err(_) => None,
    }
}

const MISSING_MSG: &str = "That capture no longer exists. It may have been moved or deleted.";

// Announces that a capture is gone so the gallery and overlay drop it.
fn emit_deleted(app: &App, raw: &str) {
    let _ = app.emit("overlay-capture-deleted", json!({ "path": raw }));
}

// Announces a vanished capture and returns the missing error for it.
pub(super) fn missing_response(app: &App, raw: &str) -> Value {
    emit_deleted(app, raw);
    let mut response = err_response(MISSING_MSG);
    response["code"] = json!("missing");
    response
}

// Sends a capture to the Recycle Bin with its thumbnail and notes, never deleting it for good.
pub(in crate::backend) async fn delete_capture(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw) = arg_str(args, 0) else {
        return Ok(err_response("No file was given."));
    };
    let root = super::super::capture_dir(app);
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(path)) => {
            if let Some(thumb) = capture_thumb(&root, &path) {
                let _ = std::fs::remove_file(thumb);
            }
            notes::forget(&root, Path::new(raw));
            log::info!("capture: {} was already gone", path.display());
            emit_deleted(app, raw);
            return Ok(crate::backend::ok_response());
        }
        None => return Ok(err_response("That file is not in the captures folder.")),
    };
    let thumb = capture_thumb(&root, &path);
    let target = path.clone();
    let stopped = || RecycleError::Io(std::io::Error::other("the delete task stopped"));
    let recycled = host::spawn_blocking(move || {
        std::thread::spawn(move || recycle_file(&target))
            .join()
            .unwrap_or_else(|_| Err(stopped()))
    })
    .await
    .unwrap_or_else(|_| Err(stopped()));
    match recycled {
        Ok(()) => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            notes::forget(&root, Path::new(raw));
            log::info!("capture: moved {} to the Recycle Bin", path.display());
            emit_deleted(app, raw);
            Ok(crate::backend::ok_response())
        }
        Err(RecycleError::NotRecyclable) => {
            log::warn!(
                "capture: kept {}, it cannot go to the Recycle Bin",
                path.display()
            );
            let mut response = err_response(NOT_RECYCLABLE_MSG);
            response["code"] = json!("not-recyclable");
            Ok(response)
        }
        Err(RecycleError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            notes::forget(&root, Path::new(raw));
            emit_deleted(app, raw);
            Ok(crate::backend::ok_response())
        }
        Err(RecycleError::Io(e)) => Ok(err_response(crate::backend::system::fs_util::fmt_io(
            "Could not delete that capture",
            &e,
        ))),
    }
}

// Opens the game's capture folder, or the captures root when the game has none yet.
pub(in crate::backend) async fn open_screenshot_folder(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let game_id = arg_str(args, 0)
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| crate::backend::active_game_id(app));
    let root = super::super::capture_dir(app);
    let per_game = root.join(game_folder(&game_id));
    let dir = if per_game.is_dir() { per_game } else { root };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Ok(err_response(format!("Could not open that folder: {e}")));
    }
    crate::backend::system::fs_util::dialog::open_folder(&dir)?;
    Ok(crate::backend::ok_response())
}

// ------------ Recycle Bin Delete ------------
// Deleting a capture sends it to the Recycle Bin through the Windows shell, and refuses to delete it for good if the bin cannot take it.
const NOT_RECYCLABLE_MSG: &str = "This capture can't go to the Recycle Bin (it may be too large for it, or this drive has none), so it was not deleted.";

enum RecycleError {
    NotRecyclable,
    Io(std::io::Error),
}

#[windows_core::implement(IFileOperationProgressSink)]
struct RecycleOnly {
    refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

macro_rules! accept_all {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $name(&self, $($arg: $ty),*) -> windows::core::Result<()> {
            Ok(())
        })*
    };
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
    accept_all! {
        StartOperations();
        FinishOperations(_hr: HRESULT);
        PreRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PostDeleteItem(_flags: u32, _item: Ref<'_, IShellItem>, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _template: &PCWSTR, _attributes: u32, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        UpdateProgress(_total: u32, _done: u32);
        ResetTimer();
        PauseTimer();
        ResumeTimer();
    }
    // Stops the delete when the shell would remove the file for good instead of recycling it.
    fn PreDeleteItem(&self, flags: u32, _item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        use windows::Win32::UI::Shell::TSF_DELETE_RECYCLE_IF_POSSIBLE;
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        Ok(())
    }
}

// Turns a shell error into an IO error, keeping the Windows error code when it has one.
fn shell_io_error(e: windows::core::Error) -> std::io::Error {
    let code = e.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        return std::io::Error::from_raw_os_error((code & 0xFFFF) as i32);
    }
    std::io::Error::other(e)
}

// Moves a file to the Recycle Bin, refusing anything that is not a file.
fn recycle_file(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(RecycleError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "That path is not a file.",
            )))
        }
        Err(e) => return Err(RecycleError::Io(e)),
    }
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if let Err(e) = init.ok() {
        return Err(RecycleError::Io(shell_io_error(e)));
    }
    let result = recycle_with_shell(path);
    unsafe { CoUninitialize() };
    result
}

// Asks the Windows shell to recycle the file and reports when the bin refused it.
fn recycle_with_shell(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
        FOF_ALLOWUNDO, FOF_NO_UI,
    };
    let io = |e: windows::core::Error| RecycleError::Io(shell_io_error(e));
    let wide = peebify_helpers::common::wide(&crate::backend::system::fs_util::plain_path(path));
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).map_err(io)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(io)?;
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)
            .map_err(io)?;
        let sink: IFileOperationProgressSink = RecycleOnly {
            refused: refused.clone(),
        }
        .into();
        op.DeleteItem(&item, &sink).map_err(io)?;
        let performed = op.PerformOperations();
        if refused.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(RecycleError::NotRecyclable);
        }
        performed.map_err(io)?;
        if op
            .GetAnyOperationsAborted()
            .is_ok_and(|aborted| aborted.as_bool())
        {
            return Err(RecycleError::Io(std::io::Error::other(
                "The Recycle Bin move was cancelled",
            )));
        }
    }
    Ok(())
}

// Shows a capture selected in Explorer, or reports it missing when it is gone.
pub(in crate::backend) async fn reveal_capture(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw) = arg_str(args, 0) else {
        return Ok(err_response("No file was given."));
    };
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(_)) => return Ok(missing_response(app, raw)),
        None => return Ok(err_response("That file is not in the captures folder.")),
    };
    use std::os::windows::process::CommandExt;
    let argument = format!("/select,\"{}\"", crate::backend::system::fs_util::plain_path(&path));
    match std::process::Command::new("explorer.exe")
        .raw_arg(argument)
        .spawn()
    {
        Ok(_) => Ok(crate::backend::ok_response()),
        Err(e) => Ok(err_response(crate::backend::system::fs_util::fmt_io(
            "Could not show that file",
            &e,
        ))),
    }
}

// Reports whether screenshots and recording work here and where captures are saved.
pub(in crate::backend) async fn capture_status(app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({
        "supported": is_supported(),
        "recordingSupported": super::super::recorder::recording_supported(),
        "folder": super::super::capture_dir(app).to_string_lossy(),
    })))
}
