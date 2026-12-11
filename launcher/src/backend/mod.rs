// ------------ Backend Root ------------
// Lists every backend module, routes each UI command by channel name (like "launch-game" or "list-mods") to the
// module that handles it, and holds the shared backend state and the small response helpers every module uses.

pub(crate) mod downloads;
pub(crate) mod games;
pub(crate) mod library;
pub(crate) mod mods;
pub(crate) mod overlay;
pub(crate) mod shaders;
pub(crate) mod system;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::downloads::commands::EnginePools;
use crate::backend::library::launch::GameManager;
use crate::backend::library::updates::GameUpdater;
use crate::backend::overlay::OverlayManager;
use crate::backend::shaders::ShaderService;
use crate::backend::system::config::LauncherConfig;
use crate::backend::system::host::App;
use crate::backend::system::remote_config::{ApiConfig, Policy};
use crate::backend::system::wallpaper_cache::WallpaperCache;
use crate::backend::system::window::WindowManager;

pub const BUILD_TYPE: &str = match option_env!("PEEBIFY_BUILD_TYPE") {
    Some(v) if matches!(v.as_bytes(), b"beta") => v,
    _ => "stable",
};

// Runs the handler for a UI command by its channel name, or gives nothing for an unknown channel.
pub async fn dispatch(
    app: &App,
    channel: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    Some(match channel {
        "get-build-info" => Ok(json!({ "buildType": BUILD_TYPE })),

        "get-config" => system::config::get_config(app, args).await,
        "set-config" => system::config::set_config(app, args).await,
        "get-settings" => system::config::get_settings(app).await,
        "set-setting" => system::config::set_setting(app, args).await,
        "get-app-version" => system::config::get_app_version(app).await,
        "get-launcher-update-state" => system::updater::get_launcher_update_state(app).await,
        "check-launcher-update" => system::updater::check_launcher_update(app).await,
        "restart-and-install-update" => system::updater::restart_and_install_update(app, args).await,
        "take-whats-new" => system::updater::take_whats_new(app).await,
        "set-active-game" => system::config::set_active_game(app, args).await,
        "browse-game-path" => system::config::browse_game_path(app, args).await,
        "detect-default-game-path" => system::config::detect_default_game_path(app, args).await,
        "set-custom-launcher" => system::config::set_custom_launcher(app, args).await,
        "select-wallpaper-file" => system::config::select_media_file(app, "wallpaper").await,
        "select-game-icon-file" => system::config::select_media_file(app, "gameIcons").await,
        "save-game-icon" => system::config::save_media_slice(app, args, "gameIcons").await,
        "save-wallpaper" => system::config::save_media_slice(app, args, "wallpaper").await,
        "open-logs-folder" => system::config::open_logs_folder(app).await,
        "save-diagnostics" => system::config::save_diagnostics(app).await,
        "wipe-launcher-data" => system::config::wipe_launcher_data(app).await,

        "minimize-window" => system::window::minimize_window(app).await,
        "close-window" => system::window::close_window(app).await,
        "quit-prompt-answer" => system::window::quit_prompt_answer(app, args).await,
        "toggle-maximize-window" => system::window::toggle_maximize_window(app).await,
        "get-window-state" => system::window::get_window_state(app).await,

        "open-external-url" => system::config::open_external_url(args).await,
        "get-game-links" => library::launch::get_game_links().await,
        "open-game-folder" => library::launch::open_game_folder(app, args).await,
        "add-to-steam" => library::steam::add_to_steam(app, args).await,
        "get-game-regions" => library::game_profiles::get_game_regions(app, args).await,
        "open-screenshot-folder" => overlay::capture::open_screenshot_folder(app, args).await,
        "get-applied-voice-packs" => games::sophon::get_applied_voice_packs(app, args).await,

        "get-news-data" => library::news::get_news_data(app, args).await,

        "get-wallpaper-media" => system::wallpaper_cache::get_wallpaper_media(app).await,

        "get-network-status" => Ok(ok_with(json!({ "isOnline": system::http::is_online_cached() }))),
        "network-recheck" => system::http::network_recheck(app).await,

        "launch-game" => library::launch::launch_game(app, args).await,
        "get-running-game" => library::launch::get_running_game(app, args).await,
        "check-for-updates" => library::launch::check_for_updates(app, args).await,
        "get-install-preview" => downloads::install::get_install_preview(app, args).await,
        "get-resource-quality" => games::kuro::get_resource_quality(app, args).await,
        "check-resource-quality" => games::kuro::check_resource_quality(app, args).await,
        "get-content-packs" => games::nte::get_content_packs(app, args).await,
        "discord-audio-clients" => overlay::list_audio_clients().await,
        "get-steam-install" => library::launch::get_steam_install(app, args).await,

        "shaders-overview" => shaders::status::overview(app, args).await,
        "shaders-set-cache-limit" => shaders::gpu::set_cache_limit(app, args).await,
        "shaders-set-cleanup" => shaders::gpu::set_cleanup(app, args).await,
        "shaders-compile" => shaders::compile(app, args).await,
        "shaders-queue-add" => shaders::jobs::add(app, args).await,
        "shaders-queue-add-ready" => shaders::jobs::add_ready(app).await,
        "shaders-queue-remove" => shaders::jobs::remove(app, args).await,
        "shaders-queue-order" => shaders::jobs::order(app, args).await,
        "shaders-queue-start" => shaders::jobs::start(app).await,
        "shaders-queue-pause" => shaders::jobs::pause(app, args).await,
        "shaders-queue-clear" => shaders::jobs::clear(app, args).await,
        "shaders-skip" => shaders::skip(app, args).await,
        "shaders-clear" => shaders::clear(app, args).await,
        "shaders-delete-recording" => shaders::delete_recording(app, args).await,
        "shaders-cloud-sync" => shaders::cloud::sync_now().await,

        "get-fps-unlock" => mods::fps_unlock::get_fps_unlock(app, args).await,
        "set-fps-unlock" => mods::fps_unlock::set_fps_unlock(app, args).await,
        "get-playtime-data" => library::playtime::get_playtime_data(app).await,
        "get-playtime-sessions" => library::playtime::get_playtime_sessions(app, args).await,
        "playtime-delete-session" => library::playtime::delete_session(app, args).await,

        "get-download-queue-state" => downloads::queue::get_state().await,
        "start-download" => downloads::commands::start_download(app, args).await,
        "pause-download" => downloads::commands::pause_download(app, args).await,
        "resume-download" => downloads::commands::resume_download(app, args).await,
        "keep-going-while-playing" => downloads::commands::keep_going_while_playing(app, args).await,
        "cancel-download" => downloads::commands::cancel_download(app, args).await,
        "prioritize-download" => downloads::commands::prioritize_download(app, args).await,
        "start-repair" => downloads::commands::start_repair(app, args).await,
        "start-quick-repair" => downloads::commands::start_quick_repair(app, args).await,
        "cancel-repair" => downloads::commands::cancel_repair(app, args).await,
        "pause-repair" => downloads::commands::pause_repair(app, args).await,
        "resume-repair" => downloads::commands::resume_repair(app, args).await,
        "cancel-cleanup" => downloads::commands::cancel_cleanup(app, args).await,
        "cancel-move" => downloads::commands::cancel_move(app, args).await,
        "clean-game-files" => downloads::commands::clean_game_files(app, args).await,
        "preview-cleanup" => downloads::commands::preview_cleanup(app, args).await,
        "select-install-directory" => downloads::commands::select_install_directory(app).await,
        "get-disk-space" => downloads::commands::get_disk_space(app, args).await,
        "get-game-storage" => downloads::commands::get_game_storage(app, args).await,
        "get-default-install-path" => downloads::commands::get_default_install_path(app, args).await,
        "get-install-path-health" => downloads::commands::get_install_path_health(app, args).await,
        "move-game-location" => downloads::commands::move_game_location(app, args).await,
        "uninstall-game" => downloads::commands::uninstall_game(app, args).await,
        "open-leftover-folder" => downloads::commands::open_leftover_folder(args).await,

        "mods-status" => mods::mods_status(app, args).await,
        "mod-ini-settings" => mods::xxmi::mod_ini_settings(app, args).await,
        "set-mod-ini-setting" => mods::xxmi::set_mod_ini_setting(app, args).await,
        "set-game-mods-enabled" => mods::set_game_mods_enabled(app, args).await,
        "list-mods" => mods::list_mods(app, args).await,
        "import-mod-archive" => mods::import_mod_archive(app, args).await,
        "set-mod-enabled" => mods::files::set_mod_enabled(app, args).await,
        "delete-mod" => mods::files::delete_mod(app, args).await,
        "roll-back-mod" => mods::files::roll_back_mod(app, args).await,
        "roll-back-mod-tools" => mods::xxmi_tools::roll_back_tools(app, args).await,
        "open-mods-folder" => mods::files::open_mods_folder(app, args).await,
        "set-mods-path" => mods::files::set_mods_path(app, args).await,
        "set-mods-enabled-bulk" => mods::files::set_mods_enabled_bulk(app, args).await,

        "list-mod-profiles" => mods::profiles::list_mod_profiles(app, args).await,
        "create-mod-profile" => mods::profiles::create_mod_profile(app, args).await,
        "rename-mod-profile" => mods::profiles::rename_mod_profile(app, args).await,
        "delete-mod-profile" => mods::profiles::delete_mod_profile(app, args).await,
        "duplicate-mod-profile" => mods::profiles::duplicate_mod_profile(app, args).await,
        "set-mod-profile-members" => mods::profiles::set_mod_profile_members(app, args).await,
        "apply-mod-profile" => mods::profiles::apply_mod_profile(app, args).await,

        "get-overlay-config" => overlay::get_overlay_config(app).await,
        "set-overlay-hotkey" => overlay::set_overlay_hotkey(app, args).await,
        "set-overlay-capture-folder" => overlay::set_overlay_capture_folder(app, args).await,
        "open-capture-folder" => overlay::open_capture_folder(app).await,
        "get-overlay-status" => overlay::get_overlay_status(app).await,
        "overlay-screenshot" => overlay::capture::take_screenshot(app, args).await,
        "overlay-capture-status" => overlay::capture::capture_status(app).await,
        "overlay-list-captures" => overlay::capture::list_captures(app).await,
        "overlay-delete-capture" => overlay::capture::delete_capture(app, args).await,
        "overlay-reveal-capture" => overlay::capture::reveal_capture(app, args).await,
        "overlay-copy-captures" => overlay::capture::copy_captures(app, args).await,
        "overlay-set-favourite" => overlay::capture::set_favourite(app, args).await,
        "overlay-record" => overlay::overlay_record(app).await,
        "overlay-save-replay" => overlay::overlay_save_replay(app).await,
        "overlay-trim-clip" => overlay::capture::trim_capture(app, args).await,
        "suspend-overlay-hotkeys" => overlay::suspend_overlay_hotkeys(app, args).await,
        "overlay-toggle" => overlay::overlay_toggle(app, args).await,
        "overlay-open-launcher" => overlay::open_launcher(app).await,

        "gamebanana-feed" => mods::gamebanana::feed(app, args).await,
        "gamebanana-categories" => mods::gamebanana::categories(app, args).await,
        "gamebanana-mod-profile" => mods::gamebanana::mod_profile(app, args).await,
        "install-gamebanana-mod" => mods::gamebanana::install(app, args).await,
        "cancel-gamebanana-install" => mods::gamebanana::cancel_install(app, args).await,
        "gamebanana-backfill-thumbnails" => mods::gamebanana::backfill_thumbnails(app, args).await,
        "check-mod-updates" => mods::gamebanana::check_updates(app, args).await,
        "update-gamebanana-mod" => mods::gamebanana::update_mod(app, args).await,

        "discord-clients" => library::discord::list_clients(args).await,

        _ => return None,
    })
}

// Returns the shared backend state.
pub(crate) fn backend(app: &App) -> &BackendState {
    app.backend()
}

// Returns the id of the game currently picked in the launcher.
pub(crate) fn active_game_id(app: &App) -> String {
    backend(app).config.active_game_id()
}

// Returns the plain success reply.
pub(crate) fn ok_response() -> Value {
    json!({ "success": true })
}

// Returns the current time in milliseconds, or the snapshot clock in debug snapshot runs.
pub(crate) fn now_ms() -> i64 {
    #[cfg(debug_assertions)]
    if let Some(ms) = crate::views::snapshot::now_ms() {
        return ms as i64;
    }
    chrono::Utc::now().timestamp_millis()
}

// Returns a success reply with the given object's fields merged in.
pub(crate) fn ok_with(data: Value) -> Value {
    let mut response = serde_json::Map::new();
    response.insert("success".to_string(), Value::Bool(true));
    if let Value::Object(map) = data {
        for (k, v) in map {
            response.insert(k, v);
        }
    }
    Value::Object(response)
}

// Returns a failure reply carrying the error message.
pub(crate) fn err_response(error: impl Into<String>) -> Value {
    json!({ "success": false, "error": error.into() })
}

// Returns a command argument as text, or nothing when it is missing or empty.
pub(crate) fn arg_str(args: &[Value], index: usize) -> Option<&str> {
    args.get(index)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

// Returns the named game's profile, or the active game's when none is named, refusing unknown ids.
pub(crate) fn resolve_profile(app: &App, game_id: Option<&str>) -> Result<&'static Value, Value> {
    requested_profile(game_id, || app.backend().config.active_game_id())
}

// Returns the named game's profile or the active game's, refusing a named game that is unknown.
fn requested_profile(
    game_id: Option<&str>,
    active_game_id: impl FnOnce() -> String,
) -> Result<&'static Value, Value> {
    match game_id {
        Some(id) if !id.is_empty() => named_known_profile(Some(id)),
        _ => Ok(library::game_profiles::profile(&active_game_id())),
    }
}

// Returns a refusal reply when a game is named but unknown, else nothing.
pub(crate) fn unknown_game_refusal(game_id: Option<&str>) -> Option<Value> {
    game_id
        .filter(|id| !id.is_empty())
        .and_then(|id| named_known_profile(Some(id)).err())
}

// Returns the named or active game's profile, refusing when that game is unknown.
pub(crate) fn known_profile_or_error(
    app: &App,
    game_id: Option<&str>,
) -> Result<&'static Value, Value> {
    match game_id {
        Some(id) if !id.is_empty() => named_known_profile(Some(id)),
        _ => named_known_profile(Some(&app.backend().config.active_game_id())),
    }
}

// Returns the named game's profile, refusing when no game or an unknown game is named.
pub(crate) fn named_known_profile(game_id: Option<&str>) -> Result<&'static Value, Value> {
    let Some(id) = game_id.filter(|id| !id.is_empty()) else {
        log::warn!("Refusing a file operation that named no game.");
        return Err(err_response(
            "No game was given. Select the game again and retry.",
        ));
    };
    library::game_profiles::known_profile(id).ok_or_else(|| {
        log::warn!("Refusing a file operation for unknown game id \"{id}\".");
        err_response(format!(
            "Unknown game \"{id}\". Select the game again and retry."
        ))
    })
}

// Turns an outcome into a success reply, or a logged failure reply with its error.
pub(crate) fn wrap_result<T>(label: &str, outcome: Result<T, String>) -> Value {
    match outcome {
        Ok(_) => ok_response(),
        Err(e) => {
            log::error!("{label}: {e}");
            err_response(e)
        }
    }
}

// ------------ Backend State ------------
// The shared state every command can reach, made once at startup from the user data folder and the config.
// It holds the managers for games, downloads, windows and the overlay, plus the shader policy and service.

pub struct BackendState {
    pub user_data: PathBuf,
    pub logs_dir: PathBuf,
    pub config: Arc<LauncherConfig>,
    pub api_config: Arc<ApiConfig>,
    pub wallpaper: Arc<WallpaperCache>,
    pub game: Arc<GameManager>,
    pub engine: Arc<EnginePools>,
    pub window: Arc<WindowManager>,
    pub game_updater: Arc<GameUpdater>,
    pub overlay: Arc<OverlayManager>,
    pub policy: Arc<Policy>,
    pub shaders: Arc<ShaderService>,
}

impl BackendState {
    // Builds the backend state and its managers from a loaded config, without any startup work.
    pub(crate) fn assemble(app: &App, user_data: PathBuf, config: Arc<LauncherConfig>) -> Self {
        let logs_dir = user_data.join("logs");
        let api_config = ApiConfig::new(&user_data);
        let wallpaper = WallpaperCache::new(app.clone(), &user_data);
        let game = GameManager::new(app.clone());
        let engine = EnginePools::new(app.clone());
        let window = WindowManager::new(app.clone());
        let game_updater = GameUpdater::new(app.clone());
        let overlay = OverlayManager::new(app.clone());
        let policy = Policy::new();
        let shaders = ShaderService::new(app.clone(), &user_data);

        Self {
            user_data,
            logs_dir,
            config,
            api_config,
            wallpaper,
            game,
            engine,
            window,
            game_updater,
            overlay,
            policy,
            shaders,
        }
    }

    // Sets up logging and the config, starts the background cleanups and builds the backend state.
    pub fn init(app: &App, user_data: PathBuf) -> Self {
        let logs_dir = user_data.join("logs");
        let _ = std::fs::create_dir_all(&user_data);
        let _ = std::fs::create_dir_all(&logs_dir);

        system::logger::init(&logs_dir, Some(system::platform::is_boot_launch()));

        let config = LauncherConfig::load(&user_data);
        system::config::apply_game_packs(&config);
        games::sophon::set_manifest_cache_dir(user_data.join("manifest-cache").join("sophon"));
        system::tray::set_dir(user_data.clone());
        system::host::spawn_blocking(|| {
            games::sophon::sweep_manifest_cache(std::time::Duration::from_secs(60 * 60 * 24 * 14));
        });

        let now_ms = chrono::Utc::now().timestamp_millis();
        let install_roots: Vec<(&'static str, std::path::PathBuf)> =
            library::game_profiles::GAME_IDS
                .iter()
                .filter(|id| {
                    part_sweep_due(&config.get(&format!("games.{id}.lastPartSweep")), now_ms)
                })
                .filter_map(|id| match config.get(&format!("games.{id}.gamePath")) {
                    serde_json::Value::String(path) if !path.trim().is_empty() => {
                        Some((*id, std::path::PathBuf::from(path)))
                    }
                    _ => None,
                })
                .collect();
        let sweep_config = Arc::clone(&config);
        system::host::spawn_blocking(move || {
            for (id, root) in install_roots {
                downloads::validator::sweep_orphaned_parts(
                    &root,
                    std::time::Duration::from_secs(60 * 60 * 24 * 7),
                );
                sweep_config.set(
                    &format!("games.{id}.lastPartSweep"),
                    serde_json::json!(chrono::Utc::now().timestamp_millis()),
                );
            }
        });
        let state = Self::assemble(app, user_data, config);
        shaders::recorder::seed_verdict(&state.policy, &state.user_data);
        system::remote_config::drop_old_overrides(&state.user_data);
        let content_on = state.config.get("behavior.peebifyContent") != serde_json::Value::Bool(false);
        system::remote_config::load_endpoints(&state.user_data, content_on);
        if !debug_quiet_run() {
            downloads::queue::load_saved(&state.user_data);
        }
        state.shaders.start();
        let transfer_settings = system::config::transfer_settings(&state.config.get("behavior"));
        system::host::spawn_blocking(move || {
            system::http::shared_transfer().apply_settings(transfer_settings);
        });
        state
    }
}

const PART_SWEEP_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;

// Tells whether a day has passed since the last sweep of leftover part files.
fn part_sweep_due(last: &serde_json::Value, now_ms: i64) -> bool {
    match last.as_i64() {
        Some(last) if last <= now_ms => now_ms - last >= PART_SWEEP_INTERVAL_MS,
        _ => true,
    }
}

// Returns the user data folder before the app is set up, honouring the debug override.
pub(crate) fn user_data_dir_before_setup() -> Option<std::path::PathBuf> {
    debug_user_data_override().or_else(|| {
        std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("Peebify Launcher"))
    })
}

// Returns the debug builds' user data folder override, or nothing in release builds.
fn debug_user_data_override() -> Option<std::path::PathBuf> {
    #[cfg(debug_assertions)]
    {
        let raw = std::env::var("PEEBIFY_USER_DATA").ok()?;
        let path = std::path::PathBuf::from(raw.trim());
        if path.is_absolute() {
            return Some(path);
        }
    }
    None
}

// Tells whether this is a quiet debug run against an overridden user data folder.
pub(crate) fn debug_quiet_run() -> bool {
    cfg!(debug_assertions) && std::env::var_os("PEEBIFY_QUIET_RUN").is_some() && debug_user_data_override().is_some()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Backend Root Tests ------------

    #[test]
    fn part_sweep_waits_for_interval() {
        let now = 10 * PART_SWEEP_INTERVAL_MS;
        assert!(part_sweep_due(&serde_json::Value::Null, now));
        assert!(!part_sweep_due(&serde_json::json!(now - 1), now));
        assert!(!part_sweep_due(
            &serde_json::json!(now - PART_SWEEP_INTERVAL_MS + 1),
            now
        ));
        assert!(part_sweep_due(
            &serde_json::json!(now - PART_SWEEP_INTERVAL_MS),
            now
        ));
    }

    #[test]
    fn destructive_operations_refuse_a_missing_game_id() {
        assert!(named_known_profile(None).is_err());
        assert!(named_known_profile(Some("")).is_err());
    }

    #[test]
    fn destructive_operations_refuse_an_unknown_game_id() {
        let refusal = named_known_profile(Some("not-a-game")).unwrap_err();
        assert_eq!(refusal["success"], json!(false));
    }

    #[test]
    fn destructive_operations_resolve_the_named_game_not_the_default() {
        let profile = named_known_profile(Some("zzz")).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(profile), "zzz");
    }

    #[test]
    fn a_requested_unknown_game_is_refused_not_treated_as_the_default() {
        let refusal = requested_profile(Some("not-a-game"), || "zzz".to_string()).unwrap_err();
        assert_eq!(refusal, named_known_profile(Some("not-a-game")).unwrap_err());
        assert_eq!(refusal["success"], json!(false));
        assert!(refusal["error"].as_str().is_some_and(|e| e.contains("not-a-game")));
    }

    #[test]
    fn no_requested_game_resolves_the_active_game() {
        let none = requested_profile(None, || "zzz".to_string()).unwrap();
        let empty = requested_profile(Some(""), || "hsr".to_string()).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(none), "zzz");
        assert_eq!(super::library::game_profiles::profile_id(empty), "hsr");
        let saved_but_gone = requested_profile(None, || "not-a-game".to_string()).unwrap();
        assert_eq!(
            super::library::game_profiles::profile_id(saved_but_gone),
            super::library::game_profiles::DEFAULT_GAME_ID
        );
    }

    #[test]
    fn only_an_unknown_requested_game_is_refused_at_the_boundary() {
        let refusal = unknown_game_refusal(Some("not-a-game")).unwrap();
        assert_eq!(refusal, named_known_profile(Some("not-a-game")).unwrap_err());
        assert_eq!(unknown_game_refusal(Some("hsr")), None);
        assert_eq!(unknown_game_refusal(Some("")), None);
        assert_eq!(unknown_game_refusal(None), None);
    }

    #[test]
    fn a_requested_known_game_resolves_that_game() {
        let profile = requested_profile(Some("hsr"), || "zzz".to_string()).unwrap();
        assert_eq!(super::library::game_profiles::profile_id(profile), "hsr");
    }

    #[test]
    fn settings_commands_run_with_no_window() {
        let dir = super::system::fs_util::TempDir::new("no-window-settings");
        let app = App::new();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| log.lock().push((event.name.to_string(), event.payload.clone())));
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        super::system::host::block_on(async {
            assert_eq!(super::system::config::get_settings(&app).await.unwrap()["success"], true);
            super::system::config::set_setting(&app, &[json!("osNotifications"), json!("false")]).await.unwrap();
            assert_eq!(
                super::system::config::get_settings(&app).await.unwrap()["settings"]["osNotifications"],
                "false"
            );
            let routed = dispatch(&app, "get-settings", &[]).await.unwrap().unwrap();
            assert_eq!(routed["settings"]["osNotifications"], "false");
        });
        assert!(seen
            .lock()
            .iter()
            .any(|(name, payload)| name == "settings-changed" && payload["key"] == "osNotifications"));
        app.backend().config.flush();
        let saved = std::fs::read_to_string(dir.path().join(super::system::config::CONFIG_FILE)).unwrap();
        assert!(saved.contains("\"osNotifications\": false") || saved.contains("\"osNotifications\":false"));
    }
}
