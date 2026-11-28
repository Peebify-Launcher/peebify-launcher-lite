// ------------ Moving A Game ------------
// Copies a game's files to another folder (or just renames on the same drive) and removes the old copy, and writes
// a move down first so the next launch can finish or undo one that was cut short.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::fs_util::{fmt_io, is_same_or_inside, list_files, normalize_path as normalized};
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, ok_with};
use super::super::game_profiles;
use super::{
    eta_secs, inside_launcher_payload, is_nested, is_shared_folder, mark_uninstalling, remember_leftovers, resolved,
    running_refusal, CopyRate, MoveCancel, Protected, ERROR_ACCESS_DENIED, ERROR_NOT_SAME_DEVICE,
    ERROR_SHARING_VIOLATION, LAUNCHER_PAYLOAD, MOVE_CANCELLED, MOVE_NESTED, MOVE_REPORT_INTERVAL,
    REMOVE_RETRIES_PER_FILE, REMOVE_RETRY_BUDGET_MS, REMOVE_RETRY_DELAY_MS, REMOVING_OLD_COPY, STREAM_THRESHOLD,
};

// ------------ Interrupted Move Recovery ------------
// Writes down a move before it starts so the next launch can finish or undo it, and cleans up old copies that were left behind.

// Returns the config key that records a game's move in progress.
fn pending_move_key(profile_id: &str) -> String {
    format!("games.{profile_id}.pendingMove")
}

// Saves a move's source and target to the config before any file is touched.
fn record_pending_move(app: &App, profile_id: &str, from: &Path, to: &Path) {
    crate::backend::system::config::set_config_value(
        app,
        &pending_move_key(profile_id),
        json!({
            "from": from.to_string_lossy(),
            "to": to.to_string_lossy(),
            "startedAt": chrono::Utc::now().to_rfc3339(),
        }),
    );
    app.backend().config.flush();
}

// Forgets a game's move in progress and saves the config.
fn clear_pending_move(app: &App, profile_id: &str) {
    crate::backend::system::config::set_config_value(app, &pending_move_key(profile_id), Value::Null);
    app.backend().config.flush();
}

// Returns the config key that holds a game's old copy still waiting to be removed.
fn old_copy_key(profile_id: &str) -> String {
    format!("games.{profile_id}.leftoverFolder")
}

// Returns the saved install paths of every other game, skipping empty ones.
pub(super) fn other_game_paths(
    config: &crate::backend::system::config::LauncherConfig,
    profile_id: &str,
) -> Vec<String> {
    game_profiles::GAME_IDS
        .iter()
        .filter(|other| **other != profile_id)
        .filter_map(|other| {
            config
                .get(&format!("games.{other}.gamePath"))
                .as_str()
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub(super) enum Recovery {
    Keep,
    Adopt(String),
    OldCopy(PathBuf),
}

// Decides what an interrupted move left behind, removing a partial copy when that is safe.
pub(super) fn recover_move(profile_id: &str, game_path: &str, from: &Path, to: &Path, others: &[String]) -> Recovery {
    let from_text = from.to_string_lossy().into_owned();
    let to_text = to.to_string_lossy().into_owned();
    if is_nested(&to_text, &from_text) {
        return Recovery::Keep;
    }
    if normalized(game_path) == normalized(&to_text) {
        if from.exists() {
            log::warn!(
                "Startup: an interrupted move of {profile_id} left the old copy at {from_text}."
            );
            return Recovery::OldCopy(from.to_path_buf());
        }
        return Recovery::Keep;
    }
    if normalized(game_path) != normalized(&from_text) || !to.is_dir() {
        return Recovery::Keep;
    }
    if !from.exists() {
        log::info!(
            "Startup: the interrupted move of {profile_id} had already finished, so the game now points at {to_text}."
        );
        return Recovery::Adopt(to_text);
    }
    if Protected::current().refuses(&resolved(to)) || others.iter().any(|o| is_nested(o, &to_text)) {
        log::warn!(
            "Startup: kept {to_text} from an interrupted move of {profile_id} because it is a shared folder."
        );
        return Recovery::Keep;
    }
    match std::fs::remove_dir_all(to) {
        Ok(()) => log::info!(
            "Startup: removed the partial copy at {to_text} left by an interrupted move of {profile_id}."
        ),
        Err(e) => log::warn!(
            "Startup: {}",
            fmt_io(&format!("Could not remove the partial copy {to_text}"), &e)
        ),
    }
    Recovery::Keep
}

// Tells whether an old copy may be deleted: not linked, protected, shared or still in use.
pub(super) fn old_copy_deletable(game_path: &str, from: &Path, others: &[String]) -> bool {
    let from_text = from.to_string_lossy().into_owned();
    let from_real = resolved(from);
    if !Path::new(game_path).is_dir()
        || is_nested(game_path, &from_text)
        || is_nested(&resolved(Path::new(game_path)), &from_real)
    {
        return false;
    }
    if !std::fs::symlink_metadata(from).is_ok_and(|m| !m.file_type().is_symlink()) {
        return false;
    }
    let protected = Protected::current();
    !protected.refuses(&from_text)
        && !protected.refuses(&from_real)
        && !others
            .iter()
            .any(|o| is_nested(o, &from_text) || is_nested(o, &from_real))
}

// Finishes or undoes moves cut short by a closed launcher, then cleans old copies later.
pub(in crate::backend) async fn recover_interrupted_moves(app: &App) {
    let config = app.backend().config.clone();
    for id in game_profiles::GAME_IDS {
        let record = config.get(&pending_move_key(id));
        if record.is_null() {
            continue;
        }
        let (Some(from), Some(to)) = (record["from"].as_str(), record["to"].as_str()) else {
            clear_pending_move(app, id);
            continue;
        };
        let from = PathBuf::from(from);
        let to = PathBuf::from(to);
        let game_path = config
            .get(&format!("games.{id}.gamePath"))
            .as_str()
            .unwrap_or("")
            .to_string();
        let others = other_game_paths(&config, id);
        let recovery = host::spawn_blocking(move || {
            recover_move(id, &game_path, &from, &to, &others)
        })
        .await
        .unwrap_or(Recovery::Keep);
        match recovery {
            Recovery::Adopt(path) => {
                crate::backend::system::config::set_config_value(app, &format!("games.{id}.gamePath"), json!(path));
            }
            Recovery::OldCopy(dir) => {
                crate::backend::system::config::set_config_value(app, &old_copy_key(id), json!(dir.to_string_lossy()));
            }
            Recovery::Keep => {}
        }
        clear_pending_move(app, id);
    }
    let unfinished = game_profiles::GAME_IDS
        .iter()
        .any(|id| config.get(&old_copy_key(id)).as_str().is_some_and(|p| !p.is_empty()));
    if unfinished {
        let app = app.clone();
        host::spawn(async move { finish_old_copy_cleanup(&app).await });
    }
}

// Removes old copies left by interrupted moves once the window is up, reporting what stayed.
async fn finish_old_copy_cleanup(app: &App) {
    crate::backend::system::window_manager::wait_for_renderer(app).await;
    let config = app.backend().config.clone();
    for id in game_profiles::GAME_IDS {
        let key = old_copy_key(id);
        let Some(from) = config
            .get(&key)
            .as_str()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
        else {
            continue;
        };
        let Some(_mark) = mark_uninstalling(id) else {
            continue;
        };
        if app.backend().engine.queue.has_job_for(id) {
            log::info!("Startup: left the old copy of {id} for later because it has work queued.");
            continue;
        }
        let profile = game_profiles::profile(id);
        let name = game_profiles::display_name(profile);
        let game_path = config
            .get(&format!("games.{id}.gamePath"))
            .as_str()
            .unwrap_or("")
            .to_string();
        let others = other_game_paths(&config, id);
        let check = from.clone();
        let deletable = host::spawn_blocking(move || {
            check.exists().then(|| old_copy_deletable(&game_path, &check, &others))
        })
        .await
        .unwrap_or(Some(false));
        let Some(deletable) = deletable else {
            log::info!("Startup: the old copy of {id} at {} is already gone.", from.display());
            crate::backend::system::config::set_config_value(app, &key, Value::Null);
            app.backend().config.flush();
            continue;
        };

        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Moving,
            json!({
                "status": REMOVING_OLD_COPY,
                "percentage": 100,
                "speed": 0,
                "eta": 0,
                "gameId": id,
            }),
        );
        let failures = if deletable {
            log::info!("Startup: finishing the removal of the old copy of {id} at {}.", from.display());
            let target = from.clone();
            Some(
                host::spawn_blocking(move || remove_old_copy(&target))
                    .await
                    .unwrap_or_else(|e| {
                        vec![json!({ "file": from.to_string_lossy(), "error": e.to_string() })]
                    }),
            )
        } else {
            log::warn!(
                "Startup: kept the old copy of {id} at {} because it is shared, linked or the new copy is not reachable.",
                from.display()
            );
            None
        };
        crate::backend::system::config::set_config_value(app, &key, Value::Null);
        app.backend().config.flush();

        let warning = match &failures {
            Some(failures) if failures.is_empty() => None,
            Some(failures) => Some(format!(
                "Peebify closed before it finished removing the old copy of {name}. {} item{} in {} could not be removed. Delete them manually if needed.",
                failures.len(),
                if failures.len() == 1 { "" } else { "s" },
                from.display()
            )),
            None => Some(format!(
                "Peebify closed before it finished removing the old copy of {name}. The old files are still in {}.",
                from.display()
            )),
        };
        if let Some(warning) = &warning {
            log::warn!("Move ({id}): {warning}");
            remember_leftovers(id, &from);
        }
        let message = warning.clone().unwrap_or_else(|| {
            format!("Finished removing the old copy of {name} from {}.", from.display())
        });
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Update::new(Phase::Done).warning(warning.is_some()),
            json!({
                "percentage": 100,
                "gameId": id,
                "status": if warning.is_some() { "completed-with-warnings" } else { "completed" },
                "message": message,
            }),
        );
    }
}

// ------------ Move Game ------------
// Asks where to move to, then copies the files across (or just renames on the same drive) and removes the old copy.

// Asks the user for a new game location, returning an error reply when it cannot be used.
pub async fn pick_move_destination(
    profile: &'static Value,
    old_path: &str,
) -> Result<Result<PathBuf, Value>, String> {
    let picked = crate::backend::system::fs_util::dialog::pick_folder(
        Pick {
            title: format!("Select New {} Location", game_profiles::display_name(profile)),
            ..Pick::default()
        },
    )
    .await?;
    let Some(picked) = picked else {
        return Ok(Err(json!({
            "success": false,
            "cancelled": true,
            "error": "No new location selected."
        })));
    };

    let folder_name = game_profiles::install_folder_name(profile);
    let new_path = Path::new(&picked).join(&folder_name);

    if normalized(&new_path.to_string_lossy()) == normalized(old_path) {
        return Ok(Err(err_response(
            "The new location is the same as the current one.",
        )));
    }
    let old_real = resolved(Path::new(old_path));
    let new_real = format!("{}\\{}", resolved(Path::new(&picked)), folder_name);
    if is_nested(&new_real, &old_real) || is_nested(&new_path.to_string_lossy(), old_path) {
        return Ok(Err(err_response(MOVE_NESTED)));
    }
    if inside_launcher_payload(&new_path) {
        return Ok(Err(err_response(LAUNCHER_PAYLOAD)));
    }
    if new_path.exists() {
        return Ok(Err(err_response(format!(
            "A \"{folder_name}\" folder already exists at that location."
        ))));
    }
    if let Some(too_deep) = game_profiles::path_budget_error(&new_path, profile) {
        return Ok(Err(err_response(too_deep)));
    }
    Ok(Ok(new_path))
}

pub(super) struct Transfer {
    pub(super) renamed: bool,
    pub(super) files: usize,
    pub(super) bytes: u64,
    skipped_links: Vec<PathBuf>,
}

#[derive(Default)]
pub(super) struct Scan {
    pub(super) files: Vec<(PathBuf, u64)>,
    pub(super) links: Vec<PathBuf>,
    pub(super) total: u64,
}

// Lists every file with its size and every link under a folder, relative to the base.
pub(super) fn scan_tree(dir: &Path, base: &Path, scan: &mut Scan) -> Result<(), String> {
    let list_error = |e: std::io::Error| fmt_io(&format!("Could not list {}", dir.display()), &e);
    for entry in std::fs::read_dir(dir).map_err(list_error)? {
        let entry = entry.map_err(list_error)?;
        let path = entry.path();
        let read_error = |e: std::io::Error| fmt_io(&format!("Could not read {}", path.display()), &e);
        let file_type = entry.file_type().map_err(read_error)?;
        if file_type.is_symlink() {
            let rel = path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf();
            scan.links.push(rel);
        } else if file_type.is_dir() {
            scan_tree(&path, base, scan)?;
        } else {
            let size = entry.metadata().map_err(read_error)?.len();
            let rel = path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf();
            scan.files.push((rel, size));
            scan.total += size;
        }
    }
    Ok(())
}

// Points a link target that was inside the old folder at the same place in the new one.
pub(super) fn link_target_in(new_root: &Path, old_root: &Path, target: &Path) -> PathBuf {
    let target = PathBuf::from(crate::backend::system::fs_util::plain_path(target));
    let target_text = target.to_string_lossy();
    let old_text = old_root.to_string_lossy();
    let old_text = old_text.trim_end_matches(['\\', '/']);
    if !is_same_or_inside(&target_text, old_text) {
        return target;
    }
    match target_text.get(old_text.len()..) {
        Some(rest) => new_root.join(rest.trim_start_matches(['\\', '/'])),
        None => target,
    }
}

// Recreates a file or folder link in the new folder, following it if it pointed inside.
fn recreate_link(source: &Path, dest: &Path, old_root: &Path, new_root: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let target = std::fs::read_link(source)?;
    let target = if target.is_absolute() {
        link_target_in(new_root, old_root, &target)
    } else {
        target
    };
    if std::fs::symlink_metadata(source)?.file_type().is_symlink_dir() {
        std::os::windows::fs::symlink_dir(&target, dest)
    } else {
        std::os::windows::fs::symlink_file(&target, dest)
    }
}

// Flushes a copied file to disk, briefly lifting read-only so it can be opened.
pub(super) fn sync_copied(dest: &Path) -> std::io::Result<()> {
    let open = || std::fs::OpenOptions::new().write(true).open(dest);
    match open() {
        Ok(file) => file.sync_all(),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let perms = std::fs::metadata(dest)?.permissions();
            if !perms.readonly() {
                return Err(e);
            }
            let mut writable = perms.clone();
            #[allow(clippy::permissions_set_readonly_false)]
            writable.set_readonly(false);
            std::fs::set_permissions(dest, writable)?;
            let synced = open().and_then(|file| file.sync_all());
            std::fs::set_permissions(dest, perms)?;
            synced
        }
        Err(e) => Err(e),
    }
}

// Tells whether two paths are on the same drive.
fn same_volume(a: &Path, b: &Path) -> bool {
    match (
        crate::backend::system::fs_util::drive_root(&a.to_string_lossy()),
        crate::backend::system::fs_util::drive_root(&b.to_string_lossy()),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

// Copies a large file in chunks so progress shows and a cancel stops it midway.
pub(super) fn stream_copy(
    source: &Path,
    dest: &Path,
    check_cancel: &dyn Fn() -> Result<(), String>,
    on_chunk: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let read_error = |e: std::io::Error| fmt_io(&format!("Could not read {}", source.display()), &e);
    let write_error = |e: std::io::Error| fmt_io(&format!("Could not write {}", dest.display()), &e);
    let mut src = std::fs::File::open(source).map_err(read_error)?;
    let mut dst = std::fs::File::create(dest).map_err(write_error)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        check_cancel()?;
        let n = src.read(&mut buf).map_err(read_error)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).map_err(write_error)?;
        on_chunk(n as u64);
    }
    let modified = src.metadata().and_then(|m| m.modified()).map_err(read_error)?;
    dst.set_modified(modified).map_err(write_error)?;
    dst.sync_all().map_err(write_error)
}

type MoveEmit<'a> = &'a dyn Fn(f64, u64, u64, f64, f64);

// Moves a game folder by renaming on the same drive, else copies every file and link across.
pub(super) fn transfer(
    emit: MoveEmit,
    cancel: &AtomicBool,
    old_path: &Path,
    new_path: &Path,
) -> Result<Transfer, String> {
    let check_cancel = || {
        if cancel.load(Ordering::SeqCst) {
            Err(MOVE_CANCELLED.to_string())
        } else {
            Ok(())
        }
    };
    emit(0.0, 0, 0, 0.0, 0.0);
    check_cancel()?;

    if same_volume(old_path, new_path) {
        if let Some(parent) = new_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }
        match std::fs::rename(old_path, new_path) {
            Ok(()) => {
                emit(100.0, 0, 0, 0.0, 0.0);
                return Ok(Transfer {
                    renamed: true,
                    files: 0,
                    bytes: 0,
                    skipped_links: Vec::new(),
                });
            }
            Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => {
                log::info!(
                    "Move: {} is on another volume, copying the files instead.",
                    new_path.display()
                );
            }
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) => {
                return Err(format!(
                    "{}. Close the game and any program using its folder, then try again.",
                    fmt_io(&format!("Could not move {}", old_path.display()), &e)
                ));
            }
            Err(e) => {
                return Err(fmt_io(
                    &format!("Could not move {} to {}", old_path.display(), new_path.display()),
                    &e,
                ));
            }
        }
    }

    let mut scan = Scan::default();
    scan_tree(old_path, old_path, &mut scan)?;
    let Scan { files, links, total: total_bytes } = scan;
    check_cancel()?;

    crate::backend::downloads::engine::ensure_disk_space(
        new_path,
        total_bytes,
        1.0,
        crate::backend::downloads::engine::HEADROOM_INSTALL,
    )?;
    let largest = files.iter().map(|(_, size)| *size).max().unwrap_or(0);
    if let Some(hint) = crate::backend::system::fs_util::fat_limit_message(new_path, largest) {
        return Err(hint);
    }

    let mut bytes_copied: u64 = 0;
    let mut last_emit: Option<Instant> = None;
    let mut rate = CopyRate::new(Instant::now());
    let mut report = |bytes_copied: u64| {
        let now = Instant::now();
        if last_emit.is_some_and(|at| now.saturating_duration_since(at) < MOVE_REPORT_INTERVAL) {
            return;
        }
        last_emit = Some(now);
        let pct = if total_bytes > 0 {
            (bytes_copied as f64 / total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let speed = rate.sample(now, bytes_copied);
        emit(
            pct,
            bytes_copied,
            total_bytes,
            speed,
            eta_secs(speed, bytes_copied, total_bytes),
        );
    };
    for (rel, size) in &files {
        check_cancel()?;
        let source = old_path.join(rel);
        let dest = new_path.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }

        if *size > STREAM_THRESHOLD {
            stream_copy(&source, &dest, &check_cancel, &mut |n| {
                bytes_copied += n;
                report(bytes_copied);
            })?;
        } else {
            let copied = std::fs::copy(&source, &dest).map_err(|e| {
                fmt_io(
                    &format!("Could not copy {} to {}", source.display(), dest.display()),
                    &e,
                )
            })?;
            sync_copied(&dest)
                .map_err(|e| fmt_io(&format!("Could not write {}", dest.display()), &e))?;
            bytes_copied += copied;
            report(bytes_copied);
        }
    }

    let mut skipped_links = Vec::new();
    for rel in &links {
        check_cancel()?;
        let source = old_path.join(rel);
        let dest = new_path.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }
        let Err(e) = recreate_link(&source, &dest, old_path, new_path) else {
            continue;
        };
        let copied = std::fs::metadata(&source).is_ok_and(|m| m.is_file())
            && std::fs::copy(&source, &dest).and_then(|_| sync_copied(&dest)).is_ok();
        if !copied {
            log::warn!(
                "Move: {}",
                fmt_io(&format!("could not recreate the link {} in the new folder", rel.display()), &e)
            );
            skipped_links.push(rel.clone());
        }
    }

    emit(100.0, bytes_copied, total_bytes, 0.0, 0.0);
    Ok(Transfer {
        renamed: false,
        files: files.len(),
        bytes: bytes_copied,
        skipped_links,
    })
}

// Deletes a file or a folder link without following the link.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink_dir()) {
        return std::fs::remove_dir(path);
    }
    std::fs::remove_file(path)
}

// Deletes one file, clearing read-only once and retrying locked files within a shared budget.
pub(super) fn remove_with_retry(path: &Path, budget_ms: &mut u64) -> Result<(), String> {
    let mut retries = 0u32;
    let mut cleared_readonly = false;
    loop {
        let e = match remove_entry(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => e,
        };
        if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
            let readonly = std::fs::symlink_metadata(path)
                .ok()
                .filter(|m| !m.file_type().is_symlink() && m.permissions().readonly());
            let Some(meta) = readonly.filter(|_| !cleared_readonly) else {
                return Err(e.to_string());
            };
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(path, perms).map_err(|_| e.to_string())?;
            cleared_readonly = true;
            continue;
        }
        if retries >= REMOVE_RETRIES_PER_FILE || *budget_ms < REMOVE_RETRY_DELAY_MS {
            return Err(e.to_string());
        }
        retries += 1;
        *budget_ms -= REMOVE_RETRY_DELAY_MS;
        std::thread::sleep(std::time::Duration::from_millis(REMOVE_RETRY_DELAY_MS));
    }
}

// Removes a folder and all it holds, trying five times before giving up.
pub(super) fn remove_root(root: &Path) -> Result<(), String> {
    for i in 0..5 {
        match std::fs::remove_dir_all(root) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                if i == 4 {
                    return Err(e.to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    Ok(())
}

// Deletes the old copy of a moved game and returns each item that could not be removed.
fn remove_old_copy(root: &Path) -> Vec<Value> {
    let files = list_files(root);
    let mut failures: Vec<Value> = Vec::new();
    let mut budget_ms = REMOVE_RETRY_BUDGET_MS;
    for (file, _) in &files {
        if let Err(e) = remove_with_retry(file, &mut budget_ms) {
            log::warn!("Move: could not remove the old copy {}: {e}", file.display());
            failures.push(json!({ "file": file.to_string_lossy(), "error": e }));
        }
    }
    if let Err(e) = remove_root(root) {
        log::warn!("Move: could not remove the old folder {}: {e}", root.display());
        failures.push(json!({ "file": root.to_string_lossy(), "error": e }));
    }
    failures
}

// Moves a game to a new folder with progress, rolling back on failure or cancel.
pub async fn run_move(
    app: &App,
    profile: &'static Value,
    old_path: PathBuf,
    new_path: PathBuf,
) -> Value {
    let profile_id = game_profiles::profile_id(profile).to_string();
    let fail = |message: String| -> Value {
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Error,
            json!({
                "percentage": 0,
                "processedBytes": 0,
                "totalBytes": 0,
                "speed": 0,
                "eta": 0,
                "gameId": profile_id,
                "status": "error",
                "error": message,
            }),
        );
        err_response(format!("Move failed: {message}"))
    };
    let cancel = MoveCancel::register(&profile_id);

    if let Some(message) = running_refusal(app, profile).await {
        return fail(message);
    }
    let configured = app
        .backend()
        .config
        .get(&format!("games.{profile_id}.gamePath"));
    if normalized(configured.as_str().unwrap_or("")) != normalized(&old_path.to_string_lossy()) {
        return fail(format!(
            "{} is no longer at {}. Nothing was moved.",
            game_profiles::display_name(profile),
            old_path.display()
        ));
    }
    if is_nested(&new_path.to_string_lossy(), &old_path.to_string_lossy()) {
        return fail(MOVE_NESTED.to_string());
    }
    if !old_path.is_dir() {
        return fail(format!("{} was not found.", old_path.display()));
    }
    if is_shared_folder(app, &profile_id, &old_path.to_string_lossy()) {
        return fail(format!(
            "{} is not used by this game alone, so Peebify will not move it. Locate the game's own folder first.",
            old_path.display()
        ));
    }
    if new_path.exists() {
        return fail(format!(
            "{} already exists. Pick another location.",
            new_path.display()
        ));
    }

    log::info!(
        "Moving {profile_id} from {} to {}...",
        old_path.display(),
        new_path.display()
    );
    let _power = crate::backend::system::platform::TransferGuard::acquire();
    let started = Instant::now();
    record_pending_move(app, &profile_id, &old_path, &new_path);

    let app_for_task = app.clone();
    let profile_id_task = profile_id.clone();
    let old_for_task = old_path.clone();
    let new_for_task = new_path.clone();
    let cancel_for_task = Arc::clone(&cancel.flag);
    let result = host::spawn_blocking(move || -> Result<Transfer, String> {
        let emit = |percentage: f64, bytes_copied: u64, total_bytes: u64, speed: f64, eta: f64| {
            crate::backend::downloads::queue::publish(
                &app_for_task,
                "move-progress",
                Phase::Downloading,
                json!({
                    "percentage": percentage,
                    "processedBytes": bytes_copied,
                    "totalBytes": total_bytes,
                    "speed": speed,
                    "eta": eta,
                    "gameId": profile_id_task,
                }),
            );
        };
        transfer(&emit, &cancel_for_task, &old_for_task, &new_for_task)
    })
    .await
    .map_err(|e| format!("move task panicked: {e}"))
    .and_then(|r| r);
    drop(cancel);

    let moved = match result {
        Ok(moved) => moved,
        Err(e) => {
            let cancelled = e == MOVE_CANCELLED;
            if cancelled {
                log::info!(
                    "Move of {profile_id} cancelled after {:.1} s; removing the partial copy at {}.",
                    started.elapsed().as_secs_f64(),
                    new_path.display()
                );
            } else {
                log::error!(
                    "Failed to move {profile_id} after {:.1} s: {e}",
                    started.elapsed().as_secs_f64()
                );
            }
            if old_path.is_dir() {
                let partial = new_path.clone();
                let removed = host::spawn_blocking(move || std::fs::remove_dir_all(&partial))
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                if let Err(rm_err) = removed {
                    if rm_err.kind() != std::io::ErrorKind::NotFound {
                        log::warn!(
                            "Move rollback: {}",
                            fmt_io(
                                &format!("could not remove partial copy at {}", new_path.display()),
                                &rm_err
                            )
                        );
                    }
                }
            } else {
                log::warn!(
                    "Move rollback skipped: {} is gone, so {} was kept.",
                    old_path.display(),
                    new_path.display()
                );
            }
            clear_pending_move(app, &profile_id);
            if cancelled {
                crate::backend::downloads::queue::publish(
                    app,
                    "move-progress",
                    Phase::Cancelled,
                    json!({
                        "percentage": 0,
                        "speed": 0,
                        "eta": 0,
                        "gameId": profile_id,
                        "status": "cancelled",
                    }),
                );
                return json!({ "success": false, "cancelled": true, "error": MOVE_CANCELLED });
            }
            return fail(e);
        }
    };

    crate::backend::system::config::set_config_value(
        app,
        &format!("games.{profile_id}.gamePath"),
        json!(new_path.to_string_lossy()),
    );
    crate::backend::downloads::file_channels::follow_moved_pending_install(
        app,
        &profile_id,
        &old_path.to_string_lossy(),
        &new_path.to_string_lossy(),
    );
    app.backend().config.flush();

    let failures = if moved.renamed {
        Vec::new()
    } else {
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Moving,
            json!({
                "status": REMOVING_OLD_COPY,
                "percentage": 100,
                "processedBytes": moved.bytes,
                "totalBytes": moved.bytes,
                "speed": 0,
                "eta": 0,
                "gameId": profile_id,
            }),
        );
        let old_for_cleanup = old_path.clone();
        host::spawn_blocking(move || remove_old_copy(&old_for_cleanup))
            .await
            .unwrap_or_else(|e| {
                vec![json!({ "file": old_path.to_string_lossy(), "error": e.to_string() })]
            })
    };
    clear_pending_move(app, &profile_id);
    app.backend().shaders.on_game_updated(&profile_id);

    if moved.renamed {
        log::info!(
            "Moved {profile_id} to {} by rename in {:.1} s.",
            new_path.display(),
            started.elapsed().as_secs_f64(),
        );
    } else {
        log::info!(
            "Moved {profile_id} to {} by copy in {:.1} s: {} files, {:.2} GB, {} left in the old folder.",
            new_path.display(),
            started.elapsed().as_secs_f64(),
            moved.files,
            peebify_transfer::progress::gib(moved.bytes as f64),
            failures.len()
        );
    }

    let mut warnings: Vec<String> = Vec::new();
    if !failures.is_empty() {
        warnings.push(format!(
            "Moved {} to the new folder. {} item{} in {} could not be removed. Delete them manually if needed.",
            game_profiles::display_name(profile),
            failures.len(),
            if failures.len() == 1 { "" } else { "s" },
            old_path.display()
        ));
        remember_leftovers(&profile_id, &old_path);
    } else if !moved.skipped_links.is_empty() {
        remember_leftovers(&profile_id, &new_path);
    }
    if !moved.skipped_links.is_empty() {
        let names: Vec<String> = moved
            .skipped_links
            .iter()
            .take(3)
            .map(|rel| rel.display().to_string())
            .collect();
        warnings.push(format!(
            "Peebify could not recreate {} linked item{} in the new folder ({}{}). Recreate {} if you still need {}.",
            moved.skipped_links.len(),
            if moved.skipped_links.len() == 1 { "" } else { "s" },
            names.join(", "),
            if moved.skipped_links.len() > names.len() { ", …" } else { "" },
            if moved.skipped_links.len() == 1 { "it" } else { "them" },
            if moved.skipped_links.len() == 1 { "it" } else { "them" },
        ));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join(" "));
    crate::backend::downloads::queue::publish(
        app,
        "move-progress",
        Update::new(Phase::Done).warning(warning.is_some()),
        json!({
            "percentage": 100,
            "processedBytes": moved.bytes,
            "totalBytes": moved.bytes,
            "gameId": profile_id,
            "status": if warning.is_some() { "completed-with-warnings" } else { "completed" },
            "message": warning,
        }),
    );

    let Some(warning) = warning else {
        return ok_with(json!({ "newPath": new_path.to_string_lossy() }));
    };
    log::warn!("Move ({profile_id}): {warning}");
    ok_with(json!({
        "newPath": new_path.to_string_lossy(),
        "warning": warning,
    }))
}
