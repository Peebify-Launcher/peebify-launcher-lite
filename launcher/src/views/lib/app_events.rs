// ------------ App Events ------------
// Where every backend event lands inside a views turn, each in the store that keeps it.
// Games, downloads, mods, the overlay, shader compiles, the launcher's own update and the views' own start.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::Value;

use super::app_notices::{game_or_the_game, job_notice, shader_finished_notice, shader_recorded_notice};
use super::format::fmt_bytes;
use super::game_actions::quality_label;
use super::hooks::now_ms;
use super::i18n::{t, tv, Arg};
use super::ipc::{
    fps_unlock_status, games_detected, get_settings, id_of, installation_complete, network_status_changed,
    remote_media, renderer_power_save, string, window_covered, window_maximized_changed, ConfigNotice,
};
use super::ipc_games::{
    apply_queue_jobs, check_game_update, download_enqueue, download_state, game_launch_failed, game_started,
    game_stopped, get_running_game_ids, list_games, mods_load_failed, mods_notice, queue_state, update_available,
    ModsNoticeKind, QueueJob, ENDED_PHASES,
};
use super::ipc_mods::{mod_ini_changed, mod_progress, mods_status_changed};
use super::ipc_overlay::captures_changed;
use super::ipc_shaders::{
    cloud_status_of, compile_shaders, shader_ask, shader_fold_waits, shader_progress, shader_queue, shader_recorded,
    ShaderAsk, ShaderFinishedItem, ShaderQueueState,
};
use super::shaders::finished_notice;
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game, game_meta, GameId};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{
    downloads_store, games_store, launcher_update_store, library_store, media_store, mods_store, overlay_store,
    playtime_store, remote_content_store, settings_store, ui_store, Changed, Stores,
};

pub const VIEWS_STARTED: &str = "views-started";
const SHADER_ASK_KEY: &str = "shader-ask";
const RESTORE_THROTTLE_MS: f64 = 2000.0;

// ------------ The Route Table ------------
// Each event name and what it moves. Names the views don't handle (the web's own window events) are dropped.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Started,
    GameStarted,
    GameStopped,
    LaunchFailed,
    LaunchWaiting,
    LauncherMissing,
    FpsUnlock,
    GameUpdate,
    InstallationComplete,
    GamesDetected,
    QueueState,
    WallpaperMedia,
    Network,
    Maximized,
    Covered,
    Away,
    PowerSave,
    Restored,
    SettingsChanged,
    ModsLoadFailed,
    ModsNotice,
    ModToolsUpdating,
    ModsStatusChanged,
    ModsProgress,
    ModIniChanged,
    OverlayStatus,
    OverlayShown(bool),
    OverlayRecord,
    OverlayBlocked,
    Captures,
    ShaderProgress,
    ShaderQueue,
    ShaderCloud,
    ShaderAsk,
    ShaderFoldWaits,
    ShaderRecorded,
    LauncherUpdate,
    LauncherUpdateDiscarded,
}

// Returns the route for a backend event name, or nothing for events the views do not handle.
pub fn route_of(name: &str) -> Option<Route> {
    Some(match name {
        VIEWS_STARTED => Route::Started,
        "game-started" => Route::GameStarted,
        "game-stopped" => Route::GameStopped,
        "game-launch-failed" => Route::LaunchFailed,
        "game-launch-waiting" => Route::LaunchWaiting,
        "custom-launcher-missing" => Route::LauncherMissing,
        "fps-unlock-status" => Route::FpsUnlock,
        "update-available" => Route::GameUpdate,
        "installation-complete" => Route::InstallationComplete,
        "games-detected" => Route::GamesDetected,
        "download-queue-state" => Route::QueueState,
        "wallpaper-media-updated" => Route::WallpaperMedia,
        "network-status-changed" => Route::Network,
        "window:maximized-changed" => Route::Maximized,
        "window-covered" => Route::Covered,
        "display-off" => Route::Away,
        "renderer-power-save" => Route::PowerSave,
        "window-restored" => Route::Restored,
        "settings-changed" => Route::SettingsChanged,
        "mods-load-failed" => Route::ModsLoadFailed,
        "mods-notice" => Route::ModsNotice,
        "mods-tools-updating" => Route::ModToolsUpdating,
        "mods-status-changed" => Route::ModsStatusChanged,
        "mods-progress" => Route::ModsProgress,
        "mod-ini-changed" => Route::ModIniChanged,
        "overlay-status" | "overlay-hotkeys-registered" => Route::OverlayStatus,
        "overlay-opened" => Route::OverlayShown(true),
        "overlay-closed" => Route::OverlayShown(false),
        "overlay-record-starting"
        | "overlay-record-started"
        | "overlay-record-stopped"
        | "overlay-record-failed"
        | "overlay-record-cancelled" => Route::OverlayRecord,
        "overlay-fullscreen-blocked" => Route::OverlayBlocked,
        "overlay-capture" | "overlay-capture-deleted" => Route::Captures,
        "shader-progress" => Route::ShaderProgress,
        "shader-queue" => Route::ShaderQueue,
        "shader-cloud" => Route::ShaderCloud,
        "shader-ask" => Route::ShaderAsk,
        "shader-fold-waits" => Route::ShaderFoldWaits,
        "shader-recorded" => Route::ShaderRecorded,
        "launcher-update-available" => Route::LauncherUpdate,
        "launcher-update-discarded" => Route::LauncherUpdateDiscarded,
        _ => return None,
    })
}

// Sends a backend event to the store or handler that keeps it, ignoring names with no route.
pub fn route(cx: &mut Cx<'_>, screens: &mut Screens, name: &str, payload: &Value) {
    let Some(route) = route_of(name) else {
        return;
    };
    match route {
        Route::Started => started(cx),
        Route::GameStarted | Route::GameStopped | Route::LaunchFailed | Route::LaunchWaiting => {
            games_event(cx, route, payload);
        }
        Route::LauncherMissing => tell_launcher_missing(cx.stores, &id_of(payload), payload),
        Route::FpsUnlock => games_store::fps_unlock_status(cx.stores, fps_unlock_status(payload)),
        Route::GameUpdate => game_update(cx.stores, payload),
        Route::InstallationComplete => installation_done(cx, payload),
        Route::GamesDetected => detected(cx, payload),
        Route::QueueState => queue_jobs(cx, screens, queue_state(payload)),
        Route::WallpaperMedia => remote_content_store::apply_media(cx.stores, remote_media(payload)),
        Route::Network => ui_store::network_changed(cx.stores, network_status_changed(payload)),
        Route::Maximized => ui_store::maximized_changed(cx.stores, window_maximized_changed(payload)),
        Route::Covered => ui_store::set_covered(cx.stores, window_covered(payload)),
        Route::Away => ui_store::set_away(cx.stores, window_covered(payload)),
        Route::PowerSave => power_save(cx, renderer_power_save(payload)),
        Route::Restored => restored(cx),
        Route::SettingsChanged => {
            settings_store::settings_changed(cx, payload);
            refresh_captures(cx, name, payload);
        }
        Route::ModsLoadFailed | Route::ModsNotice | Route::ModToolsUpdating => mods_notes(cx.stores, route, payload),
        Route::ModsStatusChanged => {
            let changed = mods_status_changed(payload);
            mods_store::mods_status_changed(cx, changed.as_deref());
            if let Some(drawer) = crate::views::app::overlay_app(screens).as_mut() {
                drawer.mods_status_changed(cx, changed.as_deref());
            }
        }
        Route::ModsProgress => mods_store::mod_progress(cx, mod_progress(payload)),
        Route::ModIniChanged => {
            if let Ok(id) = mod_ini_changed(payload).parse::<GameId>() {
                overlay_store::reload_loader(cx, id);
                mods_store::reload_key_changed(cx, id);
            }
        }
        Route::OverlayStatus => overlay_store::reload_status(cx),
        Route::OverlayShown(shown) => overlay_store::set_shown(cx.stores, shown),
        Route::OverlayRecord => {
            overlay_store::record_event(cx.stores, name, payload);
            refresh_captures(cx, name, payload);
        }
        Route::OverlayBlocked => tell_overlay_blocked(cx.stores),
        Route::Captures => refresh_captures(cx, name, payload),
        Route::ShaderProgress
        | Route::ShaderQueue
        | Route::ShaderCloud
        | Route::ShaderAsk
        | Route::ShaderFoldWaits
        | Route::ShaderRecorded => shaders_event(cx, route, payload),
        Route::LauncherUpdate => launcher_update_store::update_available(cx, payload),
        Route::LauncherUpdateDiscarded => launcher_update_store::update_discarded(cx),
    }
}

// ------------ Heard So Far ------------
// What the routes remember between events: each queued job's last phase, the shader compiles already told, whether the
// config notice was asked for, and when a window restore last refreshed.

#[derive(Default)]
struct Heard {
    phases: HashMap<String, String>,
    shaders_told: HashSet<String>,
    config_notice: bool,
    restored_at: Option<f64>,
}

// Pushes a notification and marks the notification list as changed.
fn notify(stores: &mut Stores, notice: Notice) {
    stores.notifications.push(notice, now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Builds the single game name variable that notification strings take.
fn named(name: String) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name))]
}

// Returns the display name of a known game id, or nothing for an unknown one.
fn known_name(id: &str) -> Option<String> {
    id.parse::<GameId>().ok().map(|id| game(id).name.to_string())
}

// ------------ Start ------------
// Once the main window is open: the config notice (once, and as a dialog when saving is blocked), the installed games
// with any quality switch left unfinished, the download queue and the games already running.

// Runs the first refresh once the main window is open: config notice, installs, queue and running games.
fn started(cx: &mut Cx<'_>) {
    announce_config_notice(cx);
    refresh_installed(cx, None, true);
    download_state(cx, |cx, screens, jobs| queue_jobs(cx, screens, jobs));
    seed_running(cx);
}

// Asks for the settings config notice the first time only and tells it when there is one.
fn announce_config_notice(cx: &mut Cx<'_>) {
    if std::mem::replace(&mut cx.ui.slot::<Heard>().config_notice, true) {
        return;
    }
    get_settings(cx, |cx, _, reply| {
        if let Some(notice) = reply.config_notice {
            tell_config_notice(cx.stores, notice);
        }
    });
}

// Tells the config notice and also opens an OK-only dialog when saving settings is blocked.
fn tell_config_notice(stores: &mut Stores, notice: ConfigNotice) {
    notify(stores, Notice::new(notice.kind, notice.title.clone(), notice.text.clone()));
    if !notice.save_blocked {
        return;
    }
    let confirm = Confirm {
        title: notice.title,
        message: notice.text,
        confirm_label: Some(t("common.ok")),
        cancel_label: Some(None),
        danger: false,
        on_confirm: Rc::new(|_: &mut Cx<'_>, _: &mut Screens| {}),
    };
    modal_store::open_confirm(stores, confirm);
}

// Reads the installed games again and checks each one, or only the given ones, for an update.
fn refresh_installed(cx: &mut Cx<'_>, only: Option<Vec<GameId>>, at_startup: bool) {
    list_games(cx, move |cx, _, games| {
        let Some(games) = games else {
            return;
        };
        games_store::apply_listed(cx.stores, &games);
        if at_startup {
            tell_unfinished_switches(cx.stores);
        }
        let installed = cx.stores.games.installed.clone();
        for id in installed.into_iter().filter(|id| only.as_ref().is_none_or(|only| only.contains(id))) {
            check_game_update(cx, id, false, move |cx, _, update| {
                if let Ok(update) = update {
                    games_store::set_update(cx.stores, id, update.available, Some(update.versions));
                }
            });
        }
    });
}

// Tells each game whose quality switch was left unfinished, with a button that resumes its download.
fn tell_unfinished_switches(stores: &mut Stores) {
    for id in GameId::ALL {
        let Some(quality) = stores.games.quality_switches.get(&id).copied() else {
            continue;
        };
        let label = quality_label(quality);
        let vars = [("game", Arg::Text(game(id).name.to_string())), ("quality", Arg::Text(label))];
        let resume = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| download_enqueue(cx, id, None));
        let notice = Notice::new(
            NotifType::Info,
            tv("actions.game.switchUnfinished.title", &vars),
            tv("actions.game.switchUnfinished.text", &vars),
        );
        notify(stores, notice.action(t("common.resume"), resume));
    }
}

// Asks the backend which games are already running and seeds the running set and live playtime.
fn seed_running(cx: &mut Cx<'_>) {
    let epoch = cx.stores.games.seed_epoch();
    get_running_game_ids(cx, GameId::ALL.to_vec(), move |cx, _, ids| {
        if let Some(ids) = ids {
            games_store::seed_running(cx.stores, epoch, ids);
            playtime_store::sync_live(cx);
        }
    });
}

// ------------ Games ------------
// Starts, stops and failed or waiting launches move the running set (a stop with no game clears it), then the live
// playtime gets another look. Updates found, installs finished and games found on disk refresh the installed list.

// Returns which game a stop event names, None inside for all games, or nothing for an unknown id.
pub fn stopped_target(id: &str) -> Option<Option<GameId>> {
    if id.is_empty() {
        return Some(None);
    }
    id.parse::<GameId>().ok().map(Some)
}

// Applies a game start, stop, failed or waiting launch to the running set and live playtime.
fn games_event(cx: &mut Cx<'_>, route: Route, p: &Value) {
    match route {
        Route::GameStarted => {
            if let Ok(id) = game_started(p).parse::<GameId>() {
                games_store::game_started(cx.stores, id);
            }
        }
        Route::GameStopped => {
            if let Some(target) = stopped_target(&game_stopped(p)) {
                games_store::game_stopped(cx.stores, target);
            }
            playtime_store::update(cx);
            launcher_update_store::try_auto_update(cx);
        }
        Route::LaunchFailed => {
            let (id, reason) = game_launch_failed(p);
            if let Ok(known) = id.parse::<GameId>() {
                games_store::launch_failed(cx.stores, known);
            }
            tell_launch_failed(cx.stores, &id, &reason);
            launcher_update_store::try_auto_update(cx);
        }
        _ => {
            let id = id_of(p);
            if let Ok(known) = id.parse::<GameId>() {
                games_store::set_launching(cx.stores, known, false, false);
            }
            tell_launch_waiting(cx.stores, &id, &string(&p["reason"]));
        }
    }
    playtime_store::sync_live(cx);
}

// Warns that a game failed to launch, with the backend's reason or a general text.
fn tell_launch_failed(stores: &mut Stores, id: &str, reason: &str) {
    let title = known_name(id)
        .map_or_else(|| t("app.launchFailed.titleUnknown"), |name| tv("app.launchFailed.title", &named(name)));
    let text = if reason.is_empty() { t("app.launchFailed.text") } else { reason.to_string() };
    notify(stores, Notice::new(NotifType::Warning, title, text));
}

// Warns that a game launch is waiting, with the backend's reason or a general text.
fn tell_launch_waiting(stores: &mut Stores, id: &str, reason: &str) {
    let title = known_name(id)
        .map_or_else(|| t("app.launchWaiting.titleUnknown"), |name| tv("app.launchWaiting.title", &named(name)));
    let text = if reason.is_empty() { t("app.launchWaiting.text") } else { reason.to_string() };
    notify(stores, Notice::new(NotifType::Warning, title, text));
}

// Warns that a game's custom launcher is missing, naming its path when the event gives one.
fn tell_launcher_missing(stores: &mut Stores, id: &str, p: &Value) {
    let name = game_or_the_game(id);
    let text = match p.get("path").and_then(Value::as_str).filter(|path| !path.is_empty()) {
        Some(path) => {
            let vars = [("path", Arg::Text(path.to_string())), ("game", Arg::Text(name))];
            tv("app.customLauncherMissing.text", &vars)
        }
        None => tv("app.customLauncherMissing.textNoPath", &named(name)),
    };
    notify(stores, Notice::new(NotifType::Warning, t("app.customLauncherMissing.title"), text));
}

// Marks a known game as having an update with the versions the event reports.
fn game_update(stores: &mut Stores, p: &Value) {
    let Some((id, versions)) = update_available(p) else {
        return;
    };
    if let Ok(id) = id.parse::<GameId>() {
        games_store::set_update(stores, id, true, Some(versions));
    }
}

// Turns game id strings into known game ids, dropping any that are unknown.
fn known_ids(ids: &[String]) -> Vec<GameId> {
    ids.iter().filter_map(|id| id.parse().ok()).collect()
}

// Refreshes the installed state after an install finished, only for its game when it names one.
fn installation_done(cx: &mut Cx<'_>, p: &Value) {
    let (id, _) = installation_complete(p);
    let only = (!id.is_empty()).then(|| known_ids(&[id]));
    refresh_installed(cx, only, false);
}

// Refreshes games found on disk, shows them in the library and tells which ones were found.
fn detected(cx: &mut Cx<'_>, p: &Value) {
    let ids = games_detected(p);
    let known = known_ids(&ids);
    refresh_installed(cx, Some(known.clone()), false);
    if ids.is_empty() {
        return;
    }
    library_store::show_detected(cx, known);
    tell_games_detected(cx.stores, &ids);
}

// Tells how many games were found on disk and names them.
fn tell_games_detected(stores: &mut Stores, ids: &[String]) {
    let names: Vec<String> = ids.iter().map(|id| game_meta(Some(id)).name).collect();
    let count = ("count", Arg::Number(names.len() as f64));
    let title = tv("app.gamesDetected.title", &[count.clone()]);
    let text = tv("app.gamesDetected.text", &[count, ("names", Arg::Text(names.join(", ")))]);
    notify(stores, Notice::new(NotifType::Success, title, text));
}

// ------------ The Download Queue ------------
// A job that moves from an active phase to an ended one is added to the history (unless it was only put off), told
// in a notification, and refreshes its game's install state; then the speed sampler follows the queue.

// Returns each job's phase now and the jobs that moved from an active phase to an ended one.
pub fn finished_jobs(before: &HashMap<String, String>, jobs: &[QueueJob]) -> (HashMap<String, String>, Vec<QueueJob>) {
    let ended = |phase: &str| ENDED_PHASES.contains(&phase);
    let mut phases = HashMap::new();
    let mut finished = Vec::new();
    for job in jobs {
        phases.insert(job.id.clone(), job.phase.clone());
        let was_active = before.get(&job.id).is_some_and(|phase| !ended(phase));
        if was_active && ended(&job.phase) {
            finished.push(job.clone());
        }
    }
    (phases, finished)
}

// Applies a queue update, recording and telling each finished job and refreshing its game.
fn queue_jobs(cx: &mut Cx<'_>, screens: &mut Screens, jobs: Vec<QueueJob>) {
    let before = std::mem::take(&mut cx.ui.slot::<Heard>().phases);
    let (phases, finished) = finished_jobs(&before, &jobs);
    cx.ui.slot::<Heard>().phases = phases;
    apply_queue_jobs(cx, screens, jobs);
    for job in &finished {
        let kind = job.base_kind_or_kind().to_string();
        if job.phase != "deferred" {
            downloads_store::add_history(cx, &QueueJob { kind: kind.clone(), ..job.clone() });
        }
        job_notice(cx.stores, job, &kind);
    }
    if !finished.is_empty() {
        let games = finished.iter().filter_map(|job| job.game_id.parse().ok()).collect();
        refresh_installed(cx, Some(games), false);
        launcher_update_store::try_auto_update(cx);
    }
    downloads_store::sync_sampler(cx);
}

// ------------ The Window ------------
// Power saving pauses the live playtime; a restore ends it, tells the page warm-up the window is shown and, at most
// every two seconds, reads the queue, the installed games and the running games again.

// Tells whether a window restore may refresh again, at most once every two seconds.
pub fn restore_due(last: Option<f64>, now: f64) -> bool {
    last.is_none_or(|last| now - last >= RESTORE_THROTTLE_MS)
}

// Turns power saving on or off and reloads the gallery if a capture change was missed meanwhile.
fn power_save(cx: &mut Cx<'_>, on: bool) {
    ui_store::set_power_save(cx.stores, on);
    playtime_store::sync_live(cx);
    if !on && std::mem::take(&mut cx.stores.media.missed) {
        media_store::refresh(cx);
    }
}

// Ends power saving after a restore and, when due, reads the queue, installs and running games again.
fn restored(cx: &mut Cx<'_>) {
    power_save(cx, false);
    super::page_preload::shown(cx);
    let now = now_ms();
    let heard = cx.ui.slot::<Heard>();
    if !restore_due(heard.restored_at, now) {
        return;
    }
    heard.restored_at = Some(now);
    download_state(cx, |cx, screens, jobs| queue_jobs(cx, screens, jobs));
    refresh_installed(cx, None, false);
    seed_running(cx);
}

// ------------ Mods and the Overlay ------------
// The overlay's fullscreen warning is told only once while an unread one stands.
// A capture change reloads the gallery once it has loaded, or after the window comes back from power saving.

// Sends a failed mod load, a mods notice or a tool update event to the notice it tells.
fn mods_notes(stores: &mut Stores, route: Route, p: &Value) {
    match route {
        Route::ModsLoadFailed => {
            let (id, error, message) = mods_load_failed(p);
            tell_mods_load_failed(stores, &id, &error, &message);
        }
        Route::ModsNotice => {
            if let Some((kind, id, message)) = mods_notice(p) {
                tell_mods_notice(stores, kind, &id, message);
            }
        }
        _ => tell_mod_tools_updating(stores, &id_of(p)),
    }
}

// Warns that mods failed to load, using the backend's message when it sends one.
fn tell_mods_load_failed(stores: &mut Stores, id: &str, error: &str, message: &str) {
    let error = ("error", Arg::Text(error.to_string()));
    let text = if !message.is_empty() {
        message.to_string()
    } else {
        match known_name(id) {
            Some(name) => tv("app.modsLoadFailed.text", &[("game", Arg::Text(name)), error]),
            None => tv("app.modsLoadFailed.textUnknown", &[error]),
        }
        .trim()
        .to_string()
    };
    notify(stores, Notice::new(NotifType::Warning, t("app.modsLoadFailed.title"), text));
}

// Tells a mods notice with the type, title and text that its kind calls for.
fn tell_mods_notice(stores: &mut Stores, kind: ModsNoticeKind, id: &str, message: String) {
    let game = || named(known_name(id).unwrap_or_else(|| t("app.theGame")));
    let (kind, title, text) = match kind {
        ModsNoticeKind::Settings => (NotifType::Warning, t("app.modsNotice.settingsTitle"), message),
        ModsNoticeKind::Tidied => (NotifType::Info, t("app.modsNotice.tidiedTitle"), message),
        ModsNoticeKind::CustomLauncher => (
            NotifType::Warning,
            t("app.modsNotice.customLauncherTitle"),
            tv("app.modsNotice.customLauncherText", &game()),
        ),
        ModsNoticeKind::Unconfirmed => {
            (NotifType::Info, t("app.modsNotice.unconfirmedTitle"), tv("app.modsNotice.unconfirmedText", &game()))
        }
        ModsNoticeKind::Restarted { mods, fps } => {
            let text = match (mods, fps) {
                (true, true) => "app.modsNotice.restartedBoth",
                (true, false) => "app.modsNotice.restartedMods",
                _ => "app.modsNotice.restartedFps",
            };
            (NotifType::Warning, tv("app.modsNotice.restartedTitle", &game()), t(text))
        }
    };
    notify(stores, Notice::new(kind, title, text));
}

// Shows a progress notice that a game's mod tools are being updated.
fn tell_mod_tools_updating(stores: &mut Stores, id: &str) {
    let text = known_name(id)
        .map_or_else(|| t("app.modToolsUpdating.textUnknown"), |name| tv("app.modToolsUpdating.text", &named(name)));
    notify(stores, Notice::new(NotifType::Progress, t("app.modToolsUpdating.title"), text));
}

// Warns that the overlay cannot show over fullscreen, unless an unread warning already stands.
fn tell_overlay_blocked(stores: &mut Stores) {
    let title = t("app.overlayBlocked.title");
    if stores.notifications.items.iter().any(|n| n.title == title && !n.read) {
        return;
    }
    notify(stores, Notice::new(NotifType::Warning, title, t("app.overlayBlocked.text")));
}

// Reloads the capture gallery after a capture change, or marks it missed while power saving.
fn refresh_captures(cx: &mut Cx<'_>, name: &str, p: &Value) {
    if !captures_changed(name, p) || !cx.stores.media.hydrated {
        return;
    }
    if cx.stores.ui.power_save {
        cx.stores.media.missed = true;
    } else {
        media_store::refresh(cx);
    }
}

// ------------ Shaders ------------
// Progress, the queue and the sharing status go to the shader store, which says whether anything moved. A queue event
// tells each finished compile once; an ask replaces the last one (an empty ask only takes it away).

// Applies a shader progress, queue, sharing, ask, fold or recording event and marks shaders changed.
fn shaders_event(cx: &mut Cx<'_>, route: Route, p: &Value) {
    let moved = match route {
        Route::ShaderProgress => cx.stores.shaders.apply(shader_progress(p), now_ms()),
        Route::ShaderCloud => cx.stores.shaders.set_cloud(cloud_status_of(p), now_ms()),
        Route::ShaderQueue => {
            let told = std::mem::take(&mut cx.ui.slot::<Heard>().shaders_told);
            let (told, fresh) = fresh_finished(&told, shader_queue(p));
            cx.ui.slot::<Heard>().shaders_told = told;
            queue_changed(cx.stores, fresh, now_ms())
        }
        Route::ShaderAsk => {
            tell_shader_ask(cx.stores, shader_ask(p));
            false
        }
        Route::ShaderFoldWaits => {
            tell_fold_waits(cx.stores, &shader_fold_waits(p));
            false
        }
        _ => {
            shader_recorded_notice(cx.stores, &shader_recorded(p));
            false
        }
    };
    if moved {
        cx.stores.changed.insert(Changed::SHADERS);
    }
}

// Returns the key that marks a finished compile as told, from its game and finish time.
fn told_key(item: &ShaderFinishedItem) -> String {
    format!("{}:{}", item.game_id, item.at_ms)
}

pub struct FreshQueue {
    pub queue: ShaderQueueState,
    pub fresh: Vec<ShaderFinishedItem>,
}

// Returns the finished compiles not told yet along with the new set of told keys.
pub fn fresh_finished(told: &HashSet<String>, queue: ShaderQueueState) -> (HashSet<String>, FreshQueue) {
    let fresh = queue.finished.iter().filter(|item| !told.contains(&told_key(item))).cloned().collect();
    let told = queue.finished.iter().map(told_key).collect();
    (told, FreshQueue { queue, fresh })
}

// Stores a new shader queue, tells each fresh finished compile and says whether the queue moved.
fn queue_changed(stores: &mut Stores, queue: FreshQueue, now: f64) -> bool {
    let moved = stores.shaders.set_queue_from_event(queue.queue);
    for item in &queue.fresh {
        if let Some(notice) = finished_notice(item, now) {
            shader_finished_notice(stores, item, notice);
        }
    }
    moved
}

// Replaces the shader compile ask with a new one, or only removes it when the ask is empty.
fn tell_shader_ask(stores: &mut Stores, ask: ShaderAsk) {
    let notes = &mut stores.notifications;
    let old: Vec<u64> = notes.items.iter().filter(|n| n.key.as_deref() == Some(SHADER_ASK_KEY)).map(|n| n.id).collect();
    for id in &old {
        notes.dismiss(*id);
    }
    if !old.is_empty() {
        stores.changed.insert(Changed::NOTIFICATIONS);
    }
    if ask.game_ids.is_empty() {
        return;
    }
    let title = tv("app.shaderAsk.title", &[("count", Arg::Number(ask.game_ids.len() as f64))]);
    let text = match ask.held.first() {
        Some(big) => {
            let vars = [("game", Arg::Text(game_or_the_game(&big.game_id))), ("size", Arg::Text(fmt_bytes(big.bytes)))];
            tv("app.shaderAsk.big", &vars)
        }
        None => t("app.shaderAsk.text"),
    };
    let ids = ask.game_ids;
    let compile = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| compile_shaders(cx, ids.clone(), |_, _, _| {}));
    let notice = Notice::new(NotifType::Info, title, text).key(Some(SHADER_ASK_KEY.to_string()));
    notify(stores, notice.action(t("app.shaderAsk.action"), compile));
}

// Tells that a game's compiled shaders wait to be folded in, keyed to that game.
fn tell_fold_waits(stores: &mut Stores, id: &str) {
    let vars = named(game_or_the_game(id));
    let (title, text) = (tv("app.shaderFoldWaits.title", &vars), tv("app.shaderFoldWaits.text", &vars));
    notify(stores, Notice::new(NotifType::Info, title, text).key(Some(format!("shader-fold-waits:{id}"))));
}

// ------------ Tests ------------
// The route table, a job turning finished, shader compiles told once, the stop and restore rules, and the
// notifications the events push.

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::views::data::games::ResourceQuality;
    use crate::views::lib::ipc_shaders::{ShaderHeld, ShaderOutcome};

    fn job(id: &str, phase: &str) -> QueueJob {
        let (id, phase) = (id.to_string(), phase.to_string());
        QueueJob { id, game_id: "wuwa".into(), kind: "update".into(), phase, ..QueueJob::default() }
    }

    fn phases(list: &[(&str, &str)]) -> HashMap<String, String> {
        list.iter().map(|(id, phase)| (id.to_string(), phase.to_string())).collect()
    }

    fn texts(stores: &Stores) -> Vec<(NotifType, String, String)> {
        stores.notifications.items.iter().map(|n| (n.kind, n.title.clone(), n.text.clone())).collect()
    }

    fn wuwa() -> String {
        game(GameId::Wuwa).name.to_string()
    }

    #[test]
    fn every_event_the_web_listened_to_has_a_route() {
        let names = [
            "game-started", "game-stopped", "game-launch-failed", "game-launch-waiting", "custom-launcher-missing",
            "fps-unlock-status", "update-available", "installation-complete", "games-detected", "download-queue-state",
            "wallpaper-media-updated", "network-status-changed", "window:maximized-changed", "window-covered",
            "renderer-power-save", "window-restored", "settings-changed", "mods-load-failed", "mods-notice",
            "mods-tools-updating", "mods-status-changed", "mods-progress", "mod-ini-changed", "overlay-status",
            "overlay-hotkeys-registered", "overlay-opened", "overlay-closed", "overlay-record-starting",
            "overlay-record-started", "overlay-record-stopped", "overlay-record-failed", "overlay-record-cancelled",
            "overlay-fullscreen-blocked", "overlay-capture", "overlay-capture-deleted", "shader-progress",
            "shader-queue", "shader-cloud", "shader-ask", "shader-fold-waits", "shader-recorded", VIEWS_STARTED,
        ];
        for name in names {
            assert!(route_of(name).is_some(), "{name} has no route");
        }
        assert_eq!(route_of("overlay-opened"), Some(Route::OverlayShown(true)));
        assert_eq!(route_of("launcher-update-available"), Some(Route::LauncherUpdate));
        assert_eq!(route_of("launcher-update-discarded"), Some(Route::LauncherUpdateDiscarded));
        assert_eq!(route_of("overlay-closed"), Some(Route::OverlayShown(false)));
        assert_eq!(route_of("overlay-hotkeys-registered"), Some(Route::OverlayStatus));
        assert_eq!(route_of("overlay-record-stopped"), Some(Route::OverlayRecord));
        for gone in ["main-window-revealed", "ui-scale-transition", "window-ready-to-show", "overlay-page-ready", ""] {
            assert_eq!(route_of(gone), None, "{gone}");
        }
    }

    #[test]
    fn a_job_is_finished_only_when_it_moves_from_an_active_phase_to_an_ended_one() {
        let before = phases(&[("a", "downloading"), ("b", "done"), ("c", "queued"), ("d", "verifying")]);
        let jobs = [job("a", "done"), job("b", "done"), job("c", "deferred"), job("d", "verifying"), job("e", "error")];
        let (next, finished) = finished_jobs(&before, &jobs);
        let ids: Vec<&str> = finished.iter().map(|job| job.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        let after = [("a", "done"), ("b", "done"), ("c", "deferred"), ("d", "verifying"), ("e", "error")];
        assert_eq!(next, phases(&after));
        let (_, again) = finished_jobs(&next, &jobs);
        assert!(again.is_empty());
    }

    #[test]
    fn a_stop_with_no_game_clears_every_game_and_an_unknown_game_changes_nothing() {
        assert_eq!(stopped_target(""), Some(None));
        assert_eq!(stopped_target("zzz"), Some(Some(GameId::Zzz)));
        assert_eq!(stopped_target("mystery"), None);
    }

    #[test]
    fn a_restore_refreshes_at_most_every_two_seconds() {
        assert!(restore_due(None, 0.0));
        assert!(!restore_due(Some(1000.0), 2999.0));
        assert!(restore_due(Some(1000.0), 3000.0));
    }

    fn finished_item(game_id: &str, at_ms: f64) -> ShaderFinishedItem {
        let game_id = game_id.to_string();
        ShaderFinishedItem { game_id, outcome: ShaderOutcome::Failed, at_ms, ..ShaderFinishedItem::default() }
    }

    #[test]
    fn a_queue_event_tells_each_finished_compile_once_and_marks_the_queue_moved() {
        let queue = |finished: Vec<ShaderFinishedItem>| ShaderQueueState { finished, ..ShaderQueueState::default() };
        let (told, first) = fresh_finished(&HashSet::new(), queue(vec![finished_item("wuwa", 1000.0)]));
        assert_eq!(first.fresh.len(), 1);
        let mut stores = Stores::default();
        assert!(queue_changed(&mut stores, first, 2000.0));
        assert_eq!(stores.notifications.items.len(), 1);
        assert_eq!(stores.notifications.items[0].key.as_deref(), Some("shader-failed:wuwa"));
        let both = queue(vec![finished_item("wuwa", 1000.0), finished_item("zzz", 5000.0)]);
        let (told, again) = fresh_finished(&told, both);
        let fresh: Vec<&str> = again.fresh.iter().map(|item| item.game_id.as_str()).collect();
        assert_eq!(fresh, ["zzz"]);
        assert_eq!(told.len(), 2);
        let (_, stale) = fresh_finished(&HashSet::new(), queue(vec![finished_item("hsr", 0.0)]));
        let mut quiet = Stores::default();
        queue_changed(&mut quiet, stale, 60_000.0);
        assert!(quiet.notifications.items.is_empty());
    }

    #[test]
    fn a_shader_ask_replaces_the_last_one_and_an_empty_ask_only_takes_it_away() {
        let mut stores = Stores::default();
        let ask = |ids: &[&str], held: Vec<ShaderHeld>| ShaderAsk {
            game_ids: ids.iter().map(|id| id.to_string()).collect(),
            held,
        };
        tell_shader_ask(&mut stores, ask(&["wuwa", "zzz"], Vec::new()));
        let big = ShaderHeld { game_id: "wuwa".into(), bytes: 3e9 };
        tell_shader_ask(&mut stores, ask(&["wuwa"], vec![big]));
        let vars = [("game", Arg::Text(wuwa())), ("size", Arg::Text(fmt_bytes(3e9)))];
        let title = tv("app.shaderAsk.title", &[("count", Arg::Number(1.0))]);
        assert_eq!(texts(&stores), [(NotifType::Info, title, tv("app.shaderAsk.big", &vars))]);
        let action = stores.notifications.items[0].action.as_ref().map(|action| action.label.clone());
        assert_eq!(action, Some(t("app.shaderAsk.action")));
        tell_shader_ask(&mut stores, ask(&[], Vec::new()));
        assert!(stores.notifications.items.is_empty());
    }

    #[test]
    fn a_failed_launch_names_the_game_and_its_reason() {
        let mut stores = Stores::default();
        tell_launch_failed(&mut stores, "wuwa", "Missing exe.");
        tell_launch_failed(&mut stores, "", "");
        assert_eq!(
            texts(&stores),
            [
                (NotifType::Warning, t("app.launchFailed.titleUnknown"), t("app.launchFailed.text")),
                (NotifType::Warning, tv("app.launchFailed.title", &named(wuwa())), "Missing exe.".to_string()),
            ]
        );
    }

    #[test]
    fn a_waiting_launch_and_a_missing_custom_launcher_are_warnings() {
        let mut stores = Stores::default();
        tell_launch_waiting(&mut stores, "wuwa", "");
        tell_launcher_missing(&mut stores, "mystery", &json!({ "path": "C:/Tools/run.exe" }));
        tell_launcher_missing(&mut stores, "wuwa", &json!({}));
        let path = [("path", Arg::Text("C:/Tools/run.exe".into())), ("game", Arg::Text(t("app.theGame")))];
        let title = t("app.customLauncherMissing.title");
        assert_eq!(
            texts(&stores),
            [
                (NotifType::Warning, title.clone(), tv("app.customLauncherMissing.textNoPath", &named(wuwa()))),
                (NotifType::Warning, title, tv("app.customLauncherMissing.text", &path)),
                (NotifType::Warning, tv("app.launchWaiting.title", &named(wuwa())), t("app.launchWaiting.text")),
            ]
        );
    }

    #[test]
    fn mods_that_failed_to_load_say_why_and_a_notice_has_its_own_title() {
        let mut stores = Stores::default();
        tell_mods_load_failed(&mut stores, "wuwa", "", "");
        tell_mods_load_failed(&mut stores, "", "Bad ini.", "");
        tell_mods_load_failed(&mut stores, "wuwa", "Bad ini.", "Loader blocked.");
        tell_mods_notice(&mut stores, ModsNoticeKind::Settings, "", "Kept your settings.".into());
        tell_mod_tools_updating(&mut stores, "wuwa");
        let rows = texts(&stores);
        assert_eq!(rows[4].2, format!("{} is starting without mods.", wuwa()));
        assert_eq!(rows[3].2, tv("app.modsLoadFailed.textUnknown", &[("error", Arg::Text("Bad ini.".into()))]));
        assert_eq!(rows[2].2, "Loader blocked.");
        assert_eq!((rows[1].0, rows[1].1.clone()), (NotifType::Warning, t("app.modsNotice.settingsTitle")));
        let updating = tv("app.modToolsUpdating.text", &named(wuwa()));
        assert_eq!((rows[0].0, rows[0].2.clone()), (NotifType::Progress, updating));
    }

    #[test]
    fn the_fullscreen_warning_waits_while_an_unread_one_stands() {
        let mut stores = Stores::default();
        tell_overlay_blocked(&mut stores);
        tell_overlay_blocked(&mut stores);
        assert_eq!(stores.notifications.items.len(), 1);
        stores.notifications.set_open(true);
        tell_overlay_blocked(&mut stores);
        assert_eq!(stores.notifications.items.len(), 2);
    }

    #[test]
    fn found_games_are_named_and_counted() {
        let mut stores = Stores::default();
        tell_games_detected(&mut stores, &["wuwa".to_string(), "mystery".to_string()]);
        let vars = [("count", Arg::Number(2.0)), ("names", Arg::Text(format!("{}, mystery", wuwa())))];
        let title = tv("app.gamesDetected.title", &[("count", Arg::Number(2.0))]);
        assert_eq!(texts(&stores), [(NotifType::Success, title, tv("app.gamesDetected.text", &vars))]);
    }

    #[test]
    fn an_unfinished_quality_switch_is_told_with_a_resume_button() {
        let mut stores = Stores::default();
        stores.games.quality_switches.insert(GameId::Zzz, ResourceQuality::Uhd);
        stores.games.quality_switches.insert(GameId::Wuwa, ResourceQuality::Sd);
        tell_unfinished_switches(&mut stores);
        let titles: Vec<String> = stores.notifications.items.iter().map(|n| n.title.clone()).collect();
        let title = |id: GameId, quality| {
            let vars = [("game", Arg::Text(game(id).name.to_string())), ("quality", Arg::Text(quality_label(quality)))];
            tv("actions.game.switchUnfinished.title", &vars)
        };
        assert_eq!(titles, [title(GameId::Zzz, ResourceQuality::Uhd), title(GameId::Wuwa, ResourceQuality::Sd)]);
        let resumes = |n: &crate::views::store::notifications_store::Notification| {
            n.action.as_ref().is_some_and(|action| action.label == t("common.resume"))
        };
        assert!(stores.notifications.items.iter().all(resumes));
    }

    #[test]
    fn a_config_notice_is_told_and_a_blocked_save_also_asks() {
        let notice = |save_blocked| ConfigNotice {
            kind: NotifType::Warning,
            title: "Settings reset".into(),
            text: "The file was damaged.".into(),
            save_blocked,
        };
        let mut stores = Stores::default();
        tell_config_notice(&mut stores, notice(false));
        assert!(stores.modal.modal.is_none());
        tell_config_notice(&mut stores, notice(true));
        assert_eq!(stores.notifications.items.len(), 2);
        let Some(modal_store::Modal::Confirm(asked)) = &stores.modal.modal else {
            panic!("no dialog opened");
        };
        assert_eq!((asked.message.as_str(), asked.cancel_label.clone()), ("The file was damaged.", Some(None)));
        assert_eq!(asked.confirm_label, Some(t("common.ok")));
    }

    #[test]
    fn a_fold_wait_is_keyed_to_its_game() {
        let mut stores = Stores::default();
        tell_fold_waits(&mut stores, "wuwa");
        let note = &stores.notifications.items[0];
        assert_eq!(note.key.as_deref(), Some("shader-fold-waits:wuwa"));
        assert_eq!(note.title, tv("app.shaderFoldWaits.title", &named(wuwa())));
    }
}
