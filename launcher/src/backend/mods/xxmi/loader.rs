// ------------ Running The Loader ------------
// Starts the loader armed for a game, watches how it exits, and cleans up a stray one
// left over from a crash. Only one loader runs at a time.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use peebify_helpers::mods::{describe_exit, Mode, EXE_NAME, EXIT_OK, EXIT_STOPPED, STOP_ALL_EVENT};
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::{fs_util, process_utils}};
use super::install::{
    apply_managed_ini, ensure_variant, lock_variant_when_free, run_update_commands, screen_size, stored_overrides, try_lock_variant,
    xcmd_path, IniOptions, DEFAULT_RELOAD_KEY, HUNTING_KEYBINDS_ONLY,
};
use super::tools::{verify_off_thread, IntegrityError, UPDATE_LOCK};
use super::{
    forget_version, installed_versions, mods_dir, variant_dir, CORE_KEY, LOADER_DLL, ORPHAN_GRACE, READY_TIMEOUT, STOP_GRACE, WATCH_SLACK,
};

struct ActiveLoader {
    game_id: String,
    stop: process_utils::NamedEvent,
    launched: process_utils::NamedEvent,
    process: std::sync::Arc<process_utils::ProcessHandle>,
}

static ACTIVE_LOADER: Mutex<Option<ActiveLoader>> = Mutex::new(None);
static IN_GAME: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static LOADER_SERIAL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static STOP_ALL: std::sync::OnceLock<Option<process_utils::NamedEvent>> = std::sync::OnceLock::new();

// Returns the shared event that tells every running loader to stop, creating it once.
pub(super) fn stop_all_event() -> Option<&'static process_utils::NamedEvent> {
    STOP_ALL
        .get_or_init(|| process_utils::NamedEvent::create(STOP_ALL_EVENT))
        .as_ref()
}

// Returns the path of the mod loader's log in the launcher's logs folder.
fn loader_log_path(app: &App) -> PathBuf {
    app.backend()
        .logs_dir
        .join("mod-loader.log")
}

// Returns the last lines of the loader log joined on one line, or nothing when it is unreadable.
fn loader_log_tail(log_path: &Path, limit: usize) -> String {
    let Ok(text) = std::fs::read_to_string(log_path) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().rev().take(limit).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join(" | ")
}

const HOOK_ASSUMED: &str = "assumed to have landed";

// Returns the text with its first letter in upper case.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

// Builds the message a player sees when the loader fails, depending on whether the game still runs.
fn loader_failure_message(display: &str, code: i32, game_running: bool) -> String {
    let reason = capitalized(&describe_exit(code));
    if code == peebify_helpers::mods::EXIT_TARGET_EXITED && game_running {
        format!("{display} restarted itself before mods loaded. Close it and launch it again from Peebify.")
    } else if game_running {
        format!("{display} is running without mods. {reason}")
    } else {
        format!("Mods were not loaded for {display}. {reason}")
    }
}

// Logs how the loader finished and tells whether it only assumed the hook landed.
fn log_loader_finish(game_id: &str, outcome: &str, log_path: &Path) -> bool {
    let detail = loader_log_tail(log_path, usize::MAX);
    let assumed = detail.contains(HOOK_ASSUMED);
    if assumed {
        log::warn!("xxmi: the mod loader {outcome} for {game_id} without confirming the hook: {detail}");
    } else {
        log::info!("xxmi: the mod loader {outcome} for {game_id}: {detail}");
    }
    assumed
}

// Tells the page once that a launch is waiting for the mod tools to finish updating.
fn announce_tools_busy(app: &App, game_id: &str, announced: &mut bool) {
    if std::mem::replace(announced, true) {
        return;
    }
    log::info!("xxmi: {game_id} is waiting for the mod tools to finish updating");
    let _ = app.emit("mods-tools-updating", json!({ "gameId": game_id }));
}

// Tells whether a mod loader is still running for any game.
pub fn loader_active() -> bool {
    ACTIVE_LOADER
        .lock()
        .as_ref()
        .is_some_and(|a| a.process.exit_code().is_none())
}

// Tells whether the running mod loader belongs to the given game.
pub fn loader_active_for(game_id: &str) -> bool {
    ACTIVE_LOADER
        .lock()
        .as_ref()
        .is_some_and(|a| a.game_id == game_id && a.process.exit_code().is_none())
}

// Signals the game's loader that the game has been launched.
pub fn handed_off(game_id: &str) {
    if let Some(active) = ACTIVE_LOADER.lock().as_ref().filter(|a| a.game_id == game_id) {
        active.launched.set();
    }
}

// ------------ Mods In The Running Game ------------
// Which games have the loader in this session: set when it is armed for a launch, gone when it fails, the game stops
// or restarts itself. The mods status reports it, so the in-game tab knows whether the reload key does anything.

// Marks a game as having mods loaded or not, telling whether that changed anything.
fn note_in_game(set: &mut BTreeSet<String>, game_id: &str, loaded: bool) -> bool {
    if loaded {
        set.insert(game_id.to_string())
    } else {
        set.remove(game_id)
    }
}

// Records whether the game has mods loaded and tells the page when that changes.
fn set_in_game(app: &App, game_id: &str, loaded: bool) {
    if note_in_game(&mut IN_GAME.lock(), game_id, loaded) {
        let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
    }
}

// Tells whether the loader was armed for the game in this session and has not been forgotten.
pub fn loaded_in_game(game_id: &str) -> bool {
    IN_GAME.lock().contains(game_id)
}

// Marks the game as running without mods loaded.
pub fn forget_in_game(app: &App, game_id: &str) {
    set_in_game(app, game_id, false);
}

// Returns the checksum option for a loader file, or nothing with a warning when no valid hash is known.
fn checksum_arg(integrity: &BTreeMap<String, String>, option: &str, name: &str) -> Vec<String> {
    match integrity
        .get(name)
        .filter(|digest| peebify_helpers::mods::parse_sha256(digest).is_some())
    {
        Some(digest) => vec![option.to_string(), digest.clone()],
        None => {
            log::warn!("xxmi: no checksum is on hand for {name}, so the mod loader will not check it");
            Vec::new()
        }
    }
}

// Installs and checks the mod tools, writes the ini and starts the loader armed for the game.
pub async fn prepare_and_spawn(
    app: &App,
    root: &Path,
    game_root: &Path,
    profile: &Value,
    confirm_timeout: Duration,
) -> Result<(), String> {
    let variant = game_profiles::mod_variant(profile)
        .ok_or("This game does not support mods.")?
        .to_string();
    let profile_id = game_profiles::profile_id(profile).to_string();
    let target = game_profiles::client_process_name(profile).to_string();
    forget_in_game(app, &profile_id);

    let integrity = {
        let mut announced = false;
        let guard = match try_lock_variant(&variant) {
            Some(guard) => Some(guard),
            None => {
                announce_tools_busy(app, &profile_id, &mut announced);
                lock_variant_when_free(&variant, Duration::from_secs(300)).await
            }
        };
        let Some(_guard) = guard else {
            return Err(format!(
                "The mod tools for {variant} are still installing. Try again in a moment."
            ));
        };
        let _update = match UPDATE_LOCK.try_lock() {
            Ok(update) => update,
            Err(_) => {
                announce_tools_busy(app, &profile_id, &mut announced);
                UPDATE_LOCK.lock().await
            }
        };
        let progress = |package: &str, percent: f64| log::debug!("xxmi: {package} {percent:.0}%");
        ensure_variant(root, &variant, progress).await?;
        match verify_off_thread(root).await? {
            Ok(integrity) => integrity,
            Err(IntegrityError::Mismatch(name)) => {
                log::warn!("xxmi: {name} does not match its recorded checksum, so the mod tools are reinstalled");
                forget_version(root, CORE_KEY)?;
                ensure_variant(root, &variant, progress).await?;
                verify_off_thread(root).await?.map_err(IntegrityError::message)?
            }
            Err(error) => return Err(error.message()),
        }
    };

    let state = app.try_backend();
    let overrides = state
        .map(|state| stored_overrides(&state.config, &profile_id))
        .unwrap_or_default();
    let reload_key = overrides
        .iter()
        .find(|(s, k, _)| s.eq_ignore_ascii_case("Hunting") && k.eq_ignore_ascii_case("reload_fixes"))
        .map(|(_, _, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_RELOAD_KEY.to_string());

    let dir = variant_dir(root, &variant);
    run_update_commands(&xcmd_path(&dir), "PreLaunch", &dir);
    apply_managed_ini(
        &dir,
        &IniOptions {
            target: target.clone(),
            hunting_mode: HUNTING_KEYBINDS_ONLY,
            reload_key,
            defaults: game_profiles::mod_ini_defaults(profile),
            screen: screen_size(),
        },
        &overrides,
    )?;

    let tidied = {
        let (mods, rules) = (
            mods_dir(root, &variant),
            super::super::optimizer::Rules::of(profile, &dir),
        );
        host::spawn_blocking(move || super::super::optimizer::tidy(&mods, &rules))
            .await
            .unwrap_or_default()
    };
    if !tidied.is_empty() {
        let message = tidied.summary(&variant);
        log::info!("xxmi: {message}");
        let _ = app.emit("mods-notice", json!({ "gameId": profile_id, "kind": "tidied", "message": message }));
    }

    let host = fs_util::resource(EXE_NAME).ok_or_else(|| {
        "The mod loader is missing from this Peebify install. Reinstall Peebify to restore it."
            .to_string()
    })?;
    let mode = Mode::parse(game_profiles::mod_loader_mode(profile)).unwrap_or(Mode::Hook);

    displace_active_loader(app, &profile_id).await;
    if process_utils::is_process_running(EXE_NAME).await {
        log::warn!("xxmi: a {EXE_NAME} from an earlier run is still waiting, so it is stopped first");
        kill_orphan_loader().await;
    }

    let serial = LOADER_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let event = format!("Local\\PeebifyModLoader-{}-{serial}", std::process::id());
    let ready = process_utils::NamedEvent::create(&format!(
        "{event}{}",
        peebify_helpers::mods::READY_EVENT_SUFFIX
    ))
    .ok_or("Could not create the mod loader's handshake event.")?;
    let stop = process_utils::NamedEvent::create(&format!(
        "{event}{}",
        peebify_helpers::mods::STOP_EVENT_SUFFIX
    ))
    .ok_or("Could not create the mod loader's stop event.")?;
    let launched = process_utils::NamedEvent::create(&format!(
        "{event}{}",
        peebify_helpers::mods::LAUNCHED_EVENT_SUFFIX
    ))
    .ok_or("Could not create the mod loader's launch event.")?;

    let log_path = loader_log_path(app);
    let elevated = |path: &Path| {
        process_utils::resolve_subst(path)
            .to_string_lossy()
            .to_string()
    };
    let mut args = vec!["--dll".to_string(), elevated(&root.join(LOADER_DLL))];
    args.extend(checksum_arg(&integrity, "--dll-sha256", LOADER_DLL));
    args.extend(["--module".to_string(), elevated(&dir.join("d3d11.dll"))]);
    args.extend(checksum_arg(&integrity, "--module-sha256", "d3d11.dll"));
    args.extend([
        "--target".to_string(),
        target.clone(),
        "--mode".to_string(),
        mode.as_str().to_string(),
        "--timeout".to_string(),
        confirm_timeout.as_secs().to_string(),
        "--event".to_string(),
        event.clone(),
        "--log".to_string(),
        elevated(&log_path),
        "--root".to_string(),
        elevated(game_root),
        "--launcher".to_string(),
        std::process::id().to_string(),
    ]);
    let versions = installed_versions(root);
    let version_of = |key: &str| versions.get(key).map(String::as_str).unwrap_or("unknown");
    log::info!(
        "Starting mod loader for {variant} (mode={}, target={target}, timeout={}s, {CORE_KEY}={}, {variant}={}, root={})",
        mode.as_str(),
        confirm_timeout.as_secs(),
        version_of(CORE_KEY),
        version_of(&variant),
        root.display()
    );

    if let Some(stop_all) = stop_all_event() {
        stop_all.reset();
    }
    let process = {
        let (host, args, root) = (host.clone(), args.clone(), root.to_path_buf());
        host::spawn_blocking(move || {
            process_utils::spawn_tool_elevated_handle(&host, &args, &root)
        })
        .await
        .map_err(|e| format!("The mod loader could not be started: {e}"))?
    }
    .map_err(|e| {
        if e.declined {
            "You declined the Windows prompt, so the game is starting without mods.".to_string()
        } else {
            format!("The mod loader could not be started: {}", e.message)
        }
    })?;
    let process = std::sync::Arc::new(process);

    let outcome = {
        let ready = ready.clone();
        let process = process.clone();
        host::spawn_blocking(move || {
            process_utils::wait_ready_or_exit(&ready, &process, READY_TIMEOUT)
        })
        .await
        .map_err(|e| format!("The mod loader wait failed: {e}"))?
    };

    match outcome {
        process_utils::ReadyOutcome::Ready => {}
        process_utils::ReadyOutcome::Exited(code) => {
            let reason = describe_exit(code as i32);
            log::error!(
                "xxmi: the mod loader exited early for {profile_id}: {reason} {}",
                loader_log_tail(&log_path, 4)
            );
            return Err(format!("The mod loader stopped before the game started: {reason}"));
        }
        process_utils::ReadyOutcome::TimedOut => {
            stop.set();
            return Err(
                "The mod loader started but never reported ready. Security software may be \
                 scanning it. Try launching again."
                    .to_string(),
            );
        }
    }

    *ACTIVE_LOADER.lock() = Some(ActiveLoader {
        game_id: profile_id.clone(),
        stop,
        launched,
        process: process.clone(),
    });
    set_in_game(app, &profile_id, true);
    watch_loader(app.clone(), profile_id, log_path, process, confirm_timeout);
    log::info!("{EXE_NAME} is armed for {target} — starting the game");
    Ok(())
}

// Waits in the background for the loader to exit and tells the player when mods failed to load.
fn watch_loader(
    app: App,
    game_id: String,
    log_path: PathBuf,
    process: std::sync::Arc<process_utils::ProcessHandle>,
    confirm_timeout: Duration,
) {
    host::spawn(async move {
        let waited = process.clone();
        let (game, overdue) = (game_id.clone(), confirm_timeout + WATCH_SLACK);
        let code = host::spawn_blocking(move || {
            waited.wait(overdue).or_else(|| {
                log::warn!("xxmi: the mod loader for {game} is still running after its window, so it is watched on");
                waited.wait(Duration::MAX)
            })
        })
        .await
        .ok()
        .flatten();

        {
            let mut active = ACTIVE_LOADER.lock();
            if active
                .as_ref()
                .is_some_and(|a| std::sync::Arc::ptr_eq(&a.process, &process))
            {
                *active = None;
            }
        }

        match code.map(|c| c as i32) {
            Some(EXIT_OK) => {
                if log_loader_finish(&game_id, "finished", &log_path) {
                    let _ = app.emit("mods-notice", json!({ "gameId": game_id, "kind": "unconfirmed" }));
                }
            }
            Some(EXIT_STOPPED) => {
                log_loader_finish(&game_id, "was stopped", &log_path);
                forget_in_game(&app, &game_id);
            }
            Some(code) => {
                forget_in_game(&app, &game_id);
                let error = capitalized(&describe_exit(code));
                let detail = loader_log_tail(&log_path, 4);
                log::error!("xxmi: mod loader failed for {game_id}: {error} {detail}");
                let display = game_profiles::display_name(game_profiles::profile(&game_id));
                let game_running = app
                    .try_backend()
                    .is_some_and(|state| state.game.is_game_running_id(&game_id));
                let message = loader_failure_message(display, code, game_running);
                crate::backend::system::platform::notify_if_backgrounded(&app, "Mods didn't load", &message);
                let _ = app.emit(
                    "mods-load-failed",
                    json!({ "gameId": game_id, "error": error, "message": message }),
                );
            }
            None => log::warn!("xxmi: the mod loader for {game_id} is still running after its window"),
        }
    });
}

// Asks the running loader to stop and waits briefly for it to exit.
async fn stop_active_loader() {
    let active = ACTIVE_LOADER.lock().take();
    let Some(active) = active else {
        return;
    };
    if active.process.exit_code().is_some() {
        return;
    }
    active.stop.set();
    let process = active.process.clone();
    let _ = host::spawn_blocking(move || process.wait(STOP_GRACE)).await;
}

// Stops another game's loader before a new launch and tells the player that game runs without mods.
async fn displace_active_loader(app: &App, game_id: &str) {
    let displaced = ACTIVE_LOADER
        .lock()
        .as_ref()
        .filter(|a| a.game_id != game_id && a.process.exit_code().is_none())
        .map(|a| a.game_id.clone());
    stop_active_loader().await;
    let Some(other) = displaced else {
        return;
    };
    let display = game_profiles::display_name(game_profiles::profile(&other));
    let error = "Another game with mods was launched before it finished starting.".to_string();
    log::warn!("xxmi: stopped the mod loader for {other} because {game_id} launched with mods");
    let message = format!("{display} will run without mods. {error}");
    crate::backend::system::platform::notify_if_backgrounded(app, "Mods didn't load", &message);
    let _ = app.emit(
        "mods-load-failed",
        json!({ "gameId": other, "error": error, "message": message }),
    );
}

// Stops a loader left over from an earlier run, waiting a few seconds for it to exit.
pub async fn kill_orphan_loader() {
    stop_active_loader().await;
    if !process_utils::is_process_running(EXE_NAME).await {
        return;
    }
    let Some(stop_all) = stop_all_event() else {
        log::warn!("An orphaned {EXE_NAME} is still running. It exits on its own once its wait runs out.");
        return;
    };
    stop_all.set();
    let deadline = tokio::time::Instant::now() + ORPHAN_GRACE;
    let mut running = true;
    while running && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        running = process_utils::is_process_running(EXE_NAME).await;
    }
    stop_all.reset();
    if running {
        log::warn!("An orphaned {EXE_NAME} did not stop when asked. It exits on its own once its wait runs out.");
    } else {
        log::info!("Stopped an orphaned {EXE_NAME}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::install::link_core_libs;
    use super::super::tests::scratch;
    use super::super::tools::{file_sha256, verify_integrity};
    use super::super::CORE_FILES;

    #[test]
    fn a_game_has_mods_in_the_session_only_between_arming_and_forgetting() {
        let mut set = BTreeSet::new();
        assert!(note_in_game(&mut set, "zzz", true), "arming is a change");
        assert!(!note_in_game(&mut set, "zzz", true), "arming again is not");
        assert!(set.contains("zzz") && !set.contains("wuwa"));
        assert!(!note_in_game(&mut set, "wuwa", false), "forgetting a game without mods is not a change");
        assert!(note_in_game(&mut set, "zzz", false));
        assert!(set.is_empty());
    }

    #[test]
    fn the_loader_is_handed_the_checksums_that_were_verified() {
        use peebify_helpers::mods::{parse_options, sha256_hex};
        let dir = scratch("loader-checksums");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        std::fs::write(dir.join("zzmi").join("d3d11.dll"), b"stale").unwrap();
        let integrity = verify_integrity(&dir).unwrap();
        link_core_libs(&dir, "zzmi", false).unwrap();
        let module = dir.join("zzmi").join("d3d11.dll");
        let mut args = vec!["--dll".to_string(), dir.join(LOADER_DLL).display().to_string()];
        args.extend(checksum_arg(&integrity, "--dll-sha256", LOADER_DLL));
        args.extend(["--module".to_string(), module.display().to_string()]);
        args.extend(checksum_arg(&integrity, "--module-sha256", "d3d11.dll"));
        args.extend(
            ["--target", "ZenlessZoneZero.exe", "--mode", "hook", "--timeout", "30", "--event", "Local\\E"]
                .map(String::from),
        );
        let options = parse_options(&args).unwrap();
        let loader = file_sha256(&dir.join(LOADER_DLL)).unwrap();
        let linked = file_sha256(&module).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(sha256_hex(&options.dll_sha256.unwrap()), loader);
        assert_eq!(sha256_hex(&options.module_sha256.unwrap()), linked);
        assert_eq!(args[2], "--dll-sha256");
        assert_eq!(args[6], "--module-sha256");

        let mut partial = integrity.clone();
        partial.remove("d3d11.dll");
        partial.insert(LOADER_DLL.to_string(), "not a digest".to_string());
        assert!(checksum_arg(&partial, "--dll-sha256", LOADER_DLL).is_empty());
        assert!(checksum_arg(&partial, "--module-sha256", "d3d11.dll").is_empty());
    }
}
