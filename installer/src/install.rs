// ------------ Install And Uninstall Engine ------------
// The work behind both setup flows, with no window code: install swaps the files in and registers with Windows.
// Uninstall removes it all again, sparing games, captures and anything else that is not ours.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::consts;
use crate::ilog::ilog;
use crate::msg::{committed, status, warn, Cancel, EngineError, EventSink};
use crate::paths;
use crate::payload::Payload;
use crate::swap;
use crate::win;

mod uninstall;
pub use uninstall::{
    dir_size, game_dir_verdict, installed_game_dirs, perform_uninstall, respawn_for_uninstall, schedule_self_delete,
    GameDirVerdict, SecondStage, UninstallOptions,
};
use uninstall::directory_ownership;

pub const ROLLBACK_FAILED: &str = "rollback failed";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallManifest {
    pub version: String,
    pub main_binary: String,
    pub installed_at: String,
    pub desktop_shortcut: bool,
    #[serde(default)]
    pub created_dir: bool,
    pub files: Vec<String>,
}

impl InstallManifest {
    // Reads the install record from the install folder, failing when it is missing or unreadable.
    pub fn load(install_dir: &Path) -> Result<Self, String> {
        let path = install_dir.join(consts::INSTALL_MANIFEST_NAME);
        let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("parse install manifest: {e}"))
    }

    // Writes the install record into the given folder.
    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(consts::INSTALL_MANIFEST_NAME), bytes)
            .map_err(|e| format!("write install manifest: {e}"))
    }
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_dir: PathBuf,
    pub desktop_shortcut: bool,
    pub install_vc_redist: bool,
}

// Returns the bytes an install needs, the payload's estimated size plus a safety margin.
pub fn required_bytes(estimated_size_kb: u64) -> u64 {
    let size = estimated_size_kb.saturating_mul(1024);
    size.saturating_add(size / 7)
}

// Formats a byte count in GB, MB or KB with one decimal, or plain bytes when small.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];
    for (unit, scale) in UNITS {
        if bytes >= scale {
            return format!("{:.1} {unit}", bytes as f64 / scale as f64);
        }
    }
    format!("{bytes} bytes")
}

// Fails with a plain message when the target drive lacks room, and passes when free space is unknown.
pub(crate) fn check_free_space(dir: &Path, payload: &Payload) -> Result<(), String> {
    let needed = required_bytes(payload.manifest.estimated_size_kb);
    let Some(free) = win::free_space_bytes(dir) else {
        return Ok(());
    };
    if free >= needed {
        return Ok(());
    }
    Err(format!(
        "Not enough space to install here. Setup needs about {} and only {} is free. \
         Free some space or choose a folder on another drive.",
        human_bytes(needed),
        human_bytes(free)
    ))
}

// Rolls back an update that was cut off, returning the old install record when the rollback failed.
fn recover_interrupted_update(
    dir: &Path,
    backup: &Path,
    sink: &EventSink,
) -> Option<InstallManifest> {
    let marker = dir.join(consts::UPDATE_STATE_NAME);
    if !marker.exists() {
        return None;
    }
    let mut fallback = None;
    if backup.exists() {
        status(sink, "Recovering from an interrupted update…", 4.0);
        ilog!("install: found an interrupted update, rolling it back first");
        if let Err(e) = swap::recover_interrupted(dir) {
            ilog!("install: could not roll back the interrupted update ({e}), installing over it");
            fallback = InstallManifest::load(backup).ok();
        }
    }
    let _ = std::fs::remove_file(&marker);
    fallback
}

// Installs the payload into the chosen folder after verifying it and closing the running launcher.
pub fn perform_install(
    payload: &Payload,
    opts: &InstallOptions,
    cancel: &Cancel,
    sink: &EventSink,
) -> Result<(), EngineError> {
    let normalized = paths::normalize_install_dir(&opts.install_dir);
    let dir = &normalized;
    ilog!(
        "install: v{} -> {} (desktop shortcut: {})",
        payload.manifest.version,
        dir.display(),
        opts.desktop_shortcut
    );

    if let Err(refusal) = paths::validate_install_dir(dir) {
        ilog!("install: refusing target {}: {refusal:?}", dir.display());
        return Err(refusal.message().to_string().into());
    }

    payload.verify_with_progress(|frac| {
        status(sink, "Verifying installer…", frac * 4.0);
    })?;

    let main_exe = dir.join(&payload.manifest.main_binary);
    if !win::pids_by_exe_name(&payload.manifest.main_binary).is_empty() {
        status(sink, "Closing Peebify Launcher…", 4.0);
        if !win::close_all_by_name(
            &payload.manifest.main_binary,
            Duration::from_secs(4),
            Duration::from_secs(5),
        ) {
            return Err(format!(
                "{} is still running and could not be closed. Close it manually and run the installer again.",
                consts::PRODUCT_NAME
            )
            .into());
        }
    }
    if dir.is_dir() {
        release_install_dir(dir)?;
    }

    let staged = dir.join(consts::STAGED_DIR_NAME);
    let backup = dir.join(consts::BACKUP_DIR_NAME);
    let interrupted_manifest = recover_interrupted_update(dir, &backup, sink);
    let old_manifest = InstallManifest::load(dir).ok().or(interrupted_manifest);
    let created_dir = directory_ownership(dir, old_manifest.as_ref());
    check_free_space(dir, payload)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;

    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&backup);

    let mut installed: Vec<PathBuf> = Vec::new();
    let result = stage_and_swap(
        payload,
        opts,
        cancel,
        sink,
        dir,
        &staged,
        &backup,
        created_dir,
        old_manifest.as_ref(),
        &mut installed,
    );
    if let Err(e) = result {
        ilog!("install: failed ({e}), cleaning up");
        let rollback = swap::roll_back_swap(dir, &backup, &installed);
        let _ = std::fs::remove_dir_all(&staged);
        if created_dir {
            let _ = std::fs::remove_dir(dir);
        }
        if let Err(re) = rollback {
            ilog!("install: rollback failed ({re})");
            return Err(EngineError::Failed(format!("{e}; {ROLLBACK_FAILED}: {re}")));
        }
        return Err(e);
    }

    status(sink, "Registering with Windows…", 78.0);
    if let Err(e) = win::write_uninstall_entry(
        dir,
        &payload.manifest.version,
        payload.manifest.estimated_size_kb,
    ) {
        ilog!("install: uninstall entry failed: {e}");
        warn(
            sink,
            format!(
                "{} is installed, but Windows would not list it under Installed apps ({e}). \
                 Run {} in the install folder to remove it.",
                consts::PRODUCT_NAME,
                consts::UNINSTALLER_NAME
            ),
        );
    }
    win::fix_run_key(&main_exe);

    status(sink, "Creating shortcuts…", 82.0);
    let shortcut = |dir_of: Option<PathBuf>, what: &str| {
        let Some(parent) = dir_of else {
            ilog!("install: no {what} folder, skipping that shortcut");
            return;
        };
        let lnk = parent.join(consts::SHORTCUT_NAME);
        match win::create_shortcut(&lnk, &main_exe, dir, consts::PRODUCT_NAME) {
            Ok(()) => ilog!("install: wrote {}", lnk.display()),
            Err(e) => {
                ilog!("install: {what} shortcut failed: {e}");
                warn(
                    sink,
                    format!("The {what} shortcut could not be created ({e})."),
                );
            }
        }
    };
    shortcut(win::start_menu_programs_dir(), "Start menu");
    if opts.desktop_shortcut {
        shortcut(win::desktop_dir(), "desktop");
    }

    remove_webview_profile();

    if opts.install_vc_redist {
        status(sink, "Checking Visual C++ runtime…", 92.0);
        if let Err(e) = crate::prereqs::vcredist::ensure(|phase, frac| {
            status(sink, phase, band(frac, 92.0, 97.0));
        }) {
            warn(sink, e);
        }
    }

    status(sink, "Finishing up…", 98.0);
    ilog!("install: complete");
    Ok(())
}

// Returns where the old web profile lives inside the app cache folder.
fn webview_profile(cache: &Path) -> PathBuf {
    cache.join("EBWebView")
}

// Deletes the web profile the earlier launcher left in the app cache, if it is still there.
pub fn remove_webview_profile() {
    let Some(profile) = consts::app_cache_dir().map(|cache| webview_profile(&cache)) else {
        return;
    };
    if !profile.exists() {
        return;
    }
    match win::remove_quietly(|| std::fs::remove_dir_all(&profile)) {
        Ok(()) => ilog!("install: removed the old web profile {}", profile.display()),
        Err(e) => ilog!("install: could not remove the old web profile {} ({e})", profile.display()),
    }
}

// Maps a step's fraction onto a slice of the overall progress, keeping unknown progress unknown.
fn band(fraction: f32, from: f32, to: f32) -> f32 {
    if fraction < 0.0 {
        crate::msg::INDETERMINATE
    } else {
        from + fraction.clamp(0.0, 1.0) * (to - from)
    }
}

// Unpacks the payload, refuses foreign files, writes the uninstaller and record, then swaps files in.
#[allow(clippy::too_many_arguments)]
fn stage_and_swap(
    payload: &Payload,
    opts: &InstallOptions,
    cancel: &Cancel,
    sink: &EventSink,
    dir: &Path,
    staged: &Path,
    backup: &Path,
    created_dir: bool,
    old_manifest: Option<&InstallManifest>,
    installed: &mut Vec<PathBuf>,
) -> Result<(), EngineError> {
    status(sink, "Copying files…", 5.0);
    let files = payload.extract_to(staged, cancel, |frac| {
        status(sink, "Copying files…", 5.0 + frac * 60.0);
    })?;

    if old_manifest.is_none() {
        let collisions = swap::foreign_collisions(dir, &files);
        if !collisions.is_empty() {
            ilog!(
                "install: {} already holds {collisions:?}, refusing to replace them",
                dir.display()
            );
            return Err(swap::collision_message(&collisions).into());
        }
    }

    status(sink, "Writing uninstaller…", 68.0);
    payload.write_stub_copy(&staged.join(consts::UNINSTALLER_NAME))?;

    let replaceable = swap::replaceable_names(old_manifest, &files);
    InstallManifest {
        version: payload.manifest.version.clone(),
        main_binary: payload.manifest.main_binary.clone(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        desktop_shortcut: opts.desktop_shortcut,
        created_dir,
        files,
    }
    .save(staged)?;

    cancel.check()?;
    committed(sink);

    status(sink, "Installing files…", 72.0);
    swap::swap(dir, staged, backup, &replaceable, installed, |_| {})?;
    let _ = std::fs::remove_dir_all(backup);
    let _ = std::fs::remove_dir_all(staged);
    Ok(())
}

const HOOK_RELEASE_WAIT: Duration = Duration::from_secs(25);
const HOOK_RELEASE_POLL: Duration = Duration::from_millis(500);

// Waits for our hook DLLs to be let go and closes helper programs running from the install folder.
pub(crate) fn release_install_dir(dir: &Path) -> Result<(), String> {
    let deadline = std::time::Instant::now() + HOOK_RELEASE_WAIT;
    release_with(
        dir,
        win::file_in_use,
        |name| win::pids_by_exe_name_under(name, dir),
        |pids| {
            win::close_pids(pids, Duration::from_secs(2), Duration::from_secs(3));
        },
        || {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(HOOK_RELEASE_POLL);
            true
        },
    )
}

// Frees the install folder using the given checks, failing with advice when a game still holds a hook.
fn release_with(
    dir: &Path,
    in_use: impl Fn(&Path) -> bool,
    pids_under: impl Fn(&str) -> Vec<u32>,
    mut close: impl FnMut(&[u32]),
    mut wait: impl FnMut() -> bool,
) -> Result<(), String> {
    const ATTACHED: &str = "Close your game first. Peebify is still attached to it.";
    let running = |name: &str| !pids_under(name).is_empty();
    let loaded_hook = || {
        consts::HOOK_DLLS
            .into_iter()
            .map(|name| dir.join(consts::RESOURCES_DIR_NAME).join(name))
            .find(|path| in_use(path))
    };
    let mut waited = false;
    let mut confirming = false;
    while let Some(hook_dll) = loaded_hook() {
        match consts::HELPER_BINARIES.into_iter().find(|name| running(name)) {
            Some(helper) => {
                if !waited {
                    ilog!("install: {} is in use while {helper} runs, waiting for it to be let go", hook_dll.display());
                }
                confirming = false;
            }
            None if waited && !confirming => {
                ilog!("install: {} is in use with no helper running, checking once more", hook_dll.display());
                confirming = true;
            }
            None => {
                ilog!("install: {} is still loaded by a running process", hook_dll.display());
                return Err(ATTACHED.into());
            }
        }
        waited = true;
        if !wait() {
            ilog!("install: {} is still in use and the wait ran out", hook_dll.display());
            return Err(ATTACHED.into());
        }
    }
    for name in consts::HELPER_BINARIES {
        let pids = pids_under(name);
        if pids.is_empty() {
            continue;
        }
        ilog!("install: closing {name} ({} running)", pids.len());
        close(&pids);
    }
    if let Some(name) = consts::HELPER_BINARIES.into_iter().find(|name| running(name)) {
        ilog!("install: {name} is still running and could not be closed");
        return Err(format!(
            "Close your game first. {name} from {} is still running.",
            consts::PRODUCT_NAME
        ));
    }
    Ok(())
}

// Starts the installed launcher, refusing when setup itself runs as administrator.
pub fn launch_app(install_dir: &Path, main_binary: &str) -> Result<(), String> {
    if win::is_elevated() {
        ilog!("launch: setup is running as administrator, not starting the launcher elevated");
        return Err(format!(
            "setup ran as administrator, so it did not start {} with those rights. \
             Open it from the Start menu",
            consts::PRODUCT_NAME
        ));
    }
    win::spawn_detached(&install_dir.join(main_binary), &[], Some(install_dir))
}

#[cfg(test)]
mod tests;
