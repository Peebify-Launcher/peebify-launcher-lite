// ------------ Events And Hotkeys ------------
// Where every backend event lands, each in the store that keeps it, the notifications the window pops for
// finished jobs, compiles and recorded sessions, and the key handling behind the shortcut pickers.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Hit, Input, Key};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::LineHeight;
use serde_json::Value;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_PRIOR, VK_RCONTROL, VK_RETURN,
    VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

use crate::views::actions::quality_label;
use crate::views::app::{Cx, Screens};
use crate::views::data::{game, game_meta, GameId};
use crate::views::ipc::{
    answer_quit, apply_queue_jobs, as_media_item, captures_changed, check_game_update, cloud_status_of, compile_shaders,
    download_enqueue, download_state, fps_unlock_status, game_launch_failed, game_started, game_stopped, games_detected,
    get_running_game_ids, get_settings, id_of, installation_complete, list_games, mod_ini_changed, mod_progress,
    mods_load_failed, mods_notice, mods_status_changed, network_status_changed, open_leftover_folder, queue_state,
    remote_media, renderer_power_save, shader_ask, shader_fold_waits, shader_progress, shader_queue, shader_recorded,
    string, suspend_overlay_hotkeys, update_available, window_covered, window_maximized_changed, ConfigNotice,
    ModsNoticeKind, QueueJob, ShaderAsk, ShaderFinishedItem, ShaderJobKind, ShaderQueueState, ShaderRecorded,
    ShaderRecordedStatus, ENDED_PHASES,
};
use crate::views::shader_data::{api_label, failure_key, finished_notice, fmt_count, FinishedNotice};
use crate::views::store::{self, job_key, Changed, Confirm, Notice, NotifType, Run, Stores, Target, View};
use crate::views::text::{fmt_bytes, has, now_ms, t, tv, Arg};
use crate::views::widgets::{flow, label, pad, plain_box, plate};
use crate::views::{white, RADIUS_SMALL, RADIUS_TINY};

// ------------ App Events ------------
// Where every backend event lands, each in the store that keeps it, and the notifications the window pops for
// finished jobs, shader compiles and recorded sessions.

// ------------ Event Routes ------------
// Where every backend event lands inside a views turn, each in the store that keeps it.
// Games, downloads, mods, the overlay, shader compiles, the launcher's own update and the views' own start.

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
    OpenView,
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
    QuitAsk,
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
        "open-view" => Route::OpenView,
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
        "overlay-capture"
        | "overlay-capture-deleted"
        | "overlay-capture-added"
        | "overlay-replay-saved"
        | "overlay-thumbs-ready" => Route::Captures,
        "shader-progress" => Route::ShaderProgress,
        "shader-queue" => Route::ShaderQueue,
        "shader-cloud" => Route::ShaderCloud,
        "shader-ask" => Route::ShaderAsk,
        "shader-fold-waits" => Route::ShaderFoldWaits,
        "shader-recorded" => Route::ShaderRecorded,
        "launcher-update-available" => Route::LauncherUpdate,
        "launcher-update-discarded" => Route::LauncherUpdateDiscarded,
        "quit-confirm" => Route::QuitAsk,
        _ => return None,
    })
}

// Opens the page a toast or the tray asked for, on its game when one is named, or the notification panel.
fn open_view(cx: &mut Cx<'_>, payload: &Value) {
    if let Some(id) = payload["gameId"].as_str().and_then(|id| id.parse::<GameId>().ok()) {
        store::set_active_game(cx, id);
    }
    match payload["page"].as_str() {
        Some("notifications") => {
            cx.stores.notifications.set_open(true);
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        Some(page) => {
            if let Ok(view) = page.parse::<View>() {
                store::set_view(cx, view);
            }
        }
        None => {}
    }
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
        Route::FpsUnlock => store::fps_unlock_status(cx.stores, fps_unlock_status(payload)),
        Route::GameUpdate => game_update(cx.stores, payload),
        Route::InstallationComplete => installation_done(cx, payload),
        Route::GamesDetected => detected(cx, payload),
        Route::QueueState => queue_jobs(cx, screens, queue_state(payload)),
        Route::WallpaperMedia => store::apply_media(cx.stores, remote_media(payload)),
        Route::Network => store::network_changed(cx.stores, network_status_changed(payload)),
        Route::Maximized => store::maximized_changed(cx.stores, window_maximized_changed(payload)),
        Route::Covered => store::set_covered(cx.stores, window_covered(payload)),
        Route::Away => store::set_away(cx.stores, window_covered(payload)),
        Route::PowerSave => power_save(cx, renderer_power_save(payload)),
        Route::Restored => restored(cx),
        Route::SettingsChanged => {
            store::settings_changed(cx, payload);
            refresh_captures(cx, name, payload);
        }
        Route::OpenView => open_view(cx, payload),
        Route::ModsLoadFailed | Route::ModsNotice | Route::ModToolsUpdating => mods_notes(cx.stores, route, payload),
        Route::ModsStatusChanged => {
            let changed = mods_status_changed(payload);
            store::mods_status_changed(cx, changed.as_deref());
            if let Some(drawer) = crate::views::app::overlay_app(screens).as_mut() {
                drawer.mods_status_changed(cx, changed.as_deref());
            }
        }
        Route::ModsProgress => store::mod_progress(cx, mod_progress(payload)),
        Route::ModIniChanged => {
            if let Ok(id) = mod_ini_changed(payload).parse::<GameId>() {
                store::reload_loader(cx, id);
                store::reload_key_changed(cx, id);
            }
        }
        Route::OverlayStatus => store::reload_status(cx),
        Route::OverlayShown(shown) => store::set_shown(cx.stores, shown),
        Route::OverlayRecord => {
            store::record_event(cx.stores, name, payload);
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
        Route::LauncherUpdate => store::update_available(cx, payload),
        Route::LauncherUpdateDiscarded => store::update_discarded(cx),
        Route::QuitAsk => ask_quit(cx.stores, payload),
    }
}

// ------------ Quit Prompt ------------
// Quitting while risky work runs asks in the launcher's own dialog; Cancel takes the focus, and closing it any other
// way, or another dialog taking its place, answers Cancel so the backend can ask again next time.

// Returns the warning key for a risky job kind the backend names, or nothing for a kind it does not know.
pub fn quit_warning_key(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "move" => "app.quit.move",
        "uninstall" => "app.quit.uninstall",
        "unpack" => "app.quit.unpack",
        "patch" => "app.quit.patch",
        "repair" => "app.quit.repair",
        _ => return None,
    })
}

// Words the quit prompt's warning for a risky job kind and its game, with a plain line for an unknown kind.
pub fn quit_warning(kind: &str, game_id: Option<&str>) -> String {
    let name = game_id.map_or_else(|| t("app.theGame"), game_or_the_game);
    tv(quit_warning_key(kind).unwrap_or("app.quit.other"), &[("name", Arg::Text(name))])
}

// Opens the quit prompt for the risky job the backend names and sends the choice back.
fn ask_quit(stores: &mut Stores, p: &Value) {
    let kind = p.get("kind").and_then(Value::as_str).unwrap_or_default();
    let confirm = Confirm {
        title: t("app.quit.title"),
        message: quit_warning(kind, p.get("gameId").and_then(Value::as_str)),
        confirm_label: Some(t("app.quit.quitAnyway")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| answer_quit(cx, "quit")),
    };
    let extra = store::ConfirmExtra {
        label: t("app.quit.keepInTray"),
        run: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| answer_quit(cx, "tray")),
        on_cancel: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| answer_quit(cx, "cancel")),
    };
    store::open_extra_confirm(stores, confirm, extra);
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
    store::open_confirm(stores, confirm);
}

// Reads the installed games again and checks each one, or only the given ones, for an update.
fn refresh_installed(cx: &mut Cx<'_>, only: Option<Vec<GameId>>, at_startup: bool) {
    list_games(cx, move |cx, _, games| {
        let Some(games) = games else {
            return;
        };
        store::apply_listed(cx.stores, &games);
        if at_startup {
            tell_unfinished_switches(cx.stores);
        }
        let installed = cx.stores.games.installed.clone();
        for id in installed.into_iter().filter(|id| only.as_ref().is_none_or(|only| only.contains(id))) {
            check_game_update(cx, id, false, move |cx, _, update| {
                if let Ok(update) = update {
                    store::set_update(cx.stores, id, update.available, Some(update.versions));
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
            store::seed_running(cx.stores, epoch, ids);
            store::sync_live(cx);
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
                store::game_started(cx.stores, id);
            }
        }
        Route::GameStopped => {
            if let Some(target) = stopped_target(&game_stopped(p)) {
                store::game_stopped(cx.stores, target);
            }
            store::update(cx);
            store::try_auto_update(cx);
        }
        Route::LaunchFailed => {
            let (id, reason) = game_launch_failed(p);
            if let Ok(known) = id.parse::<GameId>() {
                store::launch_failed(cx.stores, known);
            }
            tell_launch_failed(cx.stores, &id, &reason);
            store::try_auto_update(cx);
        }
        _ => {
            let id = id_of(p);
            if let Ok(known) = id.parse::<GameId>() {
                store::set_launching(cx.stores, known, false, false);
            }
            tell_launch_waiting(cx.stores, &id, &string(&p["reason"]));
        }
    }
    store::sync_live(cx);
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

// Marks a known game as having an update, or only a pre-download, with the versions the event reports.
fn game_update(stores: &mut Stores, p: &Value) {
    let Some((id, available, versions)) = update_available(p) else {
        return;
    };
    if let Ok(id) = id.parse::<GameId>() {
        store::set_update(stores, id, available, Some(versions));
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
    store::show_detected(cx, known);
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
            store::add_history(cx, &QueueJob { kind: kind.clone(), ..job.clone() });
        }
        job_notice(cx.stores, job, &kind);
    }
    if !finished.is_empty() {
        let games = finished.iter().filter_map(|job| job.game_id.parse().ok()).collect();
        refresh_installed(cx, Some(games), false);
        store::try_auto_update(cx);
    }
    store::sync_sampler(cx);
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
    store::set_power_save(cx.stores, on);
    store::sync_live(cx);
    if !on && std::mem::take(&mut cx.stores.media.missed) {
        store::refresh_media(cx);
    }
}

// Ends power saving after a restore and, when due, reads the queue, installs and running games again.
fn restored(cx: &mut Cx<'_>) {
    power_save(cx, false);
    super::actions::shown(cx);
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
        ModsNoticeKind::GameUpdated => {
            (NotifType::Info, tv("app.modsNotice.gameUpdatedTitle", &game()), t("app.modsNotice.gameUpdatedText"))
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
    if let Some(item) = p.get("item").and_then(as_media_item) {
        store::edit_media(cx, |media| media.insert(item));
        return;
    }
    if let Some(path) = p["path"].as_str().filter(|_| name == "overlay-capture-deleted") {
        store::edit_media(cx, |media| media.remove(path));
        return;
    }
    if cx.stores.ui.power_save {
        cx.stores.media.missed = true;
    } else {
        store::refresh_media(cx);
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

// ------------ App Notices ------------
// The notifications the launcher window pops for finished downloads and jobs, finished or failed shader compiles,
// and recorded shader sessions: which type, title and text each one has, and the button it offers.

// Returns the text for a job kind's own string, or the general one when the kind has none.
fn kind_text(key: &str, fallback: &str, game: &str, kind: &str) -> String {
    let vars = [("game", Arg::Text(game.to_string())), ("kind", Arg::Text(kind.to_string()))];
    tv(if has(key) { key } else { fallback }, &vars)
}

// Returns a known game's name, or the words for the game when the id is unknown.
pub fn game_or_the_game(id: &str) -> String {
    id.parse::<GameId>().map_or_else(|()| t("app.theGame"), |id| game(id).name.to_string())
}

// ------------ Job Notices ------------
// An uninstall or move that left files behind warns and offers the leftover folder.
// A failed repair or clean-up that needs an update offers it, any other failure offers the Downloads page.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobAction {
    OpenFolder(GameId),
    Update(GameId),
    OpenDownloads,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobNotice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub key: Option<String>,
    pub action: Option<JobAction>,
    pub target: Target,
}

// Builds the notice for a finished or failed job, or nothing while the job still runs.
pub fn job_notice_of(job: &QueueJob, kind: &str) -> Option<JobNotice> {
    let name = game_meta(Some(&job.game_id)).name;
    let game = job.game_id.parse::<GameId>().ok();
    let message = job.message.clone().filter(|message| !message.is_empty());
    match job.phase.as_str() {
        "done" => {
            let leftovers = job.warning && (kind == "uninstall" || kind == "move");
            let playable = matches!(kind, "install" | "update");
            let text = message.unwrap_or_else(|| {
                kind_text(&format!("app.jobDone.text.{kind}"), "app.jobDone.textOther", &name, kind)
            });
            let freed = |text: String| {
                let vars = [("text", Arg::Text(text)), ("size", Arg::Text(fmt_bytes(job.freed_bytes)))];
                tv("app.jobDone.freed", &vars).trim().to_string()
            };
            let text = match (job.freed_bytes > 0.0, kind) {
                (false, _) => text,
                (true, "cleanup") => freed(String::new()),
                (true, _) => freed(text),
            };
            Some(JobNotice {
                kind: if job.warning { NotifType::Warning } else { NotifType::Success },
                title: kind_text(&format!("app.jobDone.title.{kind}"), "app.jobDone.titleOther", &name, kind),
                text,
                key: Some(job_key(&job.game_id)),
                action: game.filter(|_| leftovers).map(JobAction::OpenFolder),
                target: Target { view: if playable { View::Home } else { View::Downloads }, game },
            })
        }
        "error" => {
            let needs_update =
                matches!(kind, "repair" | "cleanup") && job.error_code.as_deref() == Some("repairNeedsUpdate");
            let update = game.filter(|_| needs_update).map(JobAction::Update);
            Some(JobNotice {
                kind: NotifType::Error,
                title: kind_text(&format!("app.jobFailed.title.{kind}"), "app.jobFailed.titleOther", &name, kind),
                text: job.error.clone().filter(|error| !error.is_empty()).unwrap_or_else(|| t("common.genericError")),
                key: Some(job_key(&job.game_id)),
                action: Some(update.unwrap_or(JobAction::OpenDownloads)),
                target: Target { view: View::Downloads, game },
            })
        }
        _ => None,
    }
}

// Returns the button label and action for a job notice's offered action.
fn action_run(action: &JobAction) -> (String, Run) {
    match *action {
        JobAction::OpenFolder(id) => {
            (t("common.openFolder"), Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| open_leftover_folder(cx, id)))
        }
        JobAction::Update(id) => {
            (t("common.update"), Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| download_enqueue(cx, id, None)))
        }
        JobAction::OpenDownloads => (
            t("app.openDownloads"),
            Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| store::set_view(cx, View::Downloads)),
        ),
    }
}

// Pushes the notice for a finished or failed job with its button, if the job has ended.
pub fn job_notice(stores: &mut Stores, job: &QueueJob, kind: &str) {
    let Some(made) = job_notice_of(job, kind) else {
        return;
    };
    let target = made.target;
    let mut notice = Notice::new(made.kind, made.title, made.text).key(made.key).target(target.view, target.game);
    if let Some(action) = &made.action {
        let (label, run) = action_run(action);
        notice = notice.action(label, run);
    }
    notify(stores, notice);
}

// ------------ Shader Notices ------------
// A failed compile is an error and a failed compile before a launch is a warning, both keyed to the game.
// A recorded session also tells how many pipelines the game built before the recorder attached.

// Returns the notification key that ties a shader failure to its game.
fn shader_failed_key(game_id: &str) -> String {
    format!("shader-failed:{game_id}")
}

// Returns the string key that explains why a game cannot be compiled, or the general one.
fn reason_key(code: Option<&str>) -> &'static str {
    match code {
        Some("notDirectX") => "app.shaderUnsupported.notDirectX",
        Some("needsRecording") => "app.shaderUnsupported.needsRecording",
        Some("gpu") => "app.shaderUnsupported.gpu",
        Some("notInstalled") => "app.shaderUnsupported.notInstalled",
        Some("cacheOff") => "app.shaderUnsupported.cacheOff",
        Some("cacheMissing") => "app.shaderUnsupported.cacheMissing",
        _ => "app.shaderUnsupported.other",
    }
}

// Pushes the notice for a failed compile or scan, a failed pre-launch compile or an unsupported game.
pub fn shader_finished_notice(stores: &mut Stores, item: &ShaderFinishedItem, notice: FinishedNotice) {
    let vars = [("game", Arg::Text(game_or_the_game(&item.game_id)))];
    let title = match notice {
        FinishedNotice::Unsupported => "app.shaderUnsupported.title",
        FinishedNotice::Prelaunch => "app.shaderLaunchFailed.title",
        FinishedNotice::Failed if item.kind == Some(ShaderJobKind::Scan) => "app.shaderScanFailed.title",
        FinishedNotice::Failed => "app.shaderCompileFailed.title",
    };
    let text = match notice {
        FinishedNotice::Unsupported => tv(reason_key(item.code.as_deref()), &vars),
        FinishedNotice::Failed | FinishedNotice::Prelaunch => t(failure_key(item.code.as_deref())),
    };
    let kind = if notice == FinishedNotice::Failed { NotifType::Error } else { NotifType::Warning };
    notify(stores, Notice::new(kind, tv(title, &vars), text).key(Some(shader_failed_key(&item.game_id))));
}

// Returns the notice type and text for a recorded shader session by its status.
fn recorded_text(rec: &ShaderRecorded, vars: &[(&str, Arg)]) -> (NotifType, String) {
    let said = |key: &str| tv(key, vars);
    match rec.status {
        ShaderRecordedStatus::Modded => (NotifType::Info, said("app.shaderRecorded.modded")),
        ShaderRecordedStatus::Missing => (NotifType::Warning, said("app.shaderRecorded.missing")),
        ShaderRecordedStatus::Unchecked => (NotifType::Warning, said("app.shaderRecorded.unchecked")),
        ShaderRecordedStatus::AntiCheat => (NotifType::Warning, said("app.shaderRecorded.antiCheat")),
        ShaderRecordedStatus::KeptOut => (NotifType::Warning, said("app.shaderRecorded.keptOut")),
        ShaderRecordedStatus::Stopped => (NotifType::Info, said("app.shaderRecorded.stopped")),
        ShaderRecordedStatus::Full => (NotifType::Info, said("app.shaderRecorded.full")),
        ShaderRecordedStatus::NoPipelines => (NotifType::Warning, said("app.shaderRecorded.noPipelines")),
        ShaderRecordedStatus::NothingNew | ShaderRecordedStatus::TooShort => {
            (NotifType::Info, said("app.shaderRecorded.none"))
        }
        ShaderRecordedStatus::Recorded => {
            let mut counted = vec![("count", Arg::Number(rec.added)), ("n", Arg::Text(fmt_count(rec.added)))];
            counted.extend(vars.iter().cloned());
            let added = tv("app.shaderRecorded.added", &counted);
            if rec.error.as_deref().is_some_and(|error| !error.is_empty()) {
                (NotifType::Warning, format!("{added} {}", t("app.shaderRecorded.stoppedEarly")))
            } else {
                (NotifType::Success, added)
            }
        }
        ShaderRecordedStatus::NotHooked => {
            let api = api_label(rec.api.as_deref().unwrap_or_default()).or_else(|| api_label("dx11"));
            let mut named = vars.to_vec();
            named.push(("api", Arg::Text(api.unwrap_or_default().to_string())));
            (NotifType::Warning, tv("app.shaderRecorded.notHooked", &named))
        }
        ShaderRecordedStatus::HelperExited
        | ShaderRecordedStatus::Failed
        | ShaderRecordedStatus::NotStarted
        | ShaderRecordedStatus::NotAttached => {
            let key = if rec.attached { "app.shaderRecorded.failedInGame" } else { "app.shaderRecorded.noAttach" };
            (NotifType::Warning, said(key))
        }
    }
}

// Pushes the notice for a recorded shader session, saying nothing for one too short to judge.
pub fn shader_recorded_notice(stores: &mut Stores, rec: &ShaderRecorded) {
    if rec.status == ShaderRecordedStatus::TooShort {
        return;
    }
    let vars = [("game", Arg::Text(game_or_the_game(&rec.game_id)))];
    let title = match rec.status {
        ShaderRecordedStatus::AntiCheat | ShaderRecordedStatus::KeptOut => {
            tv("app.shaderRecorded.turnedOffTitle", &vars)
        }
        ShaderRecordedStatus::HelperExited
        | ShaderRecordedStatus::Failed
        | ShaderRecordedStatus::NotStarted
        | ShaderRecordedStatus::NotAttached => tv("app.shaderRecorded.failedTitle", &vars),
        _ => tv("app.shaderRecorded.title", &vars),
    };
    let (kind, mut text) = recorded_text(rec, &vars);
    let early = rec.before_recorder;
    if early > 0.0 {
        let counted = [("count", Arg::Number(early)), ("n", Arg::Text(fmt_count(early)))];
        text = format!("{text} {}", tv("app.shaderRecorded.missedEarly", &counted));
    }
    notify(stores, Notice::new(kind, title, text));
}

// ------------ Hotkey Helpers ------------
// Turns a key press into a shortcut like "Ctrl+Shift+P" for the shortcut pickers, rejects what cannot be a global
// shortcut, draws a shortcut's keys, and keeps the overlay's own shortcuts paused while a picker listens.

const KEEP_ALIVE: Duration = Duration::from_secs(8);
const CAP_GAP: f32 = 5.0;

// ------------ Reading A Key ------------
// Modifier and lock keys never make a shortcut on their own.
// Letters and digits go by their place on a US board when the layout types something else, then named keys.

const MODIFIERS: [u16; 14] = [
    VK_CONTROL,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_MENU,
    VK_LMENU,
    VK_RMENU,
    VK_SHIFT,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
    VK_CAPITAL,
    VK_NUMLOCK,
    VK_SCROLL,
];

const NAMED: [(u16, &str); 14] = [
    (VK_SPACE, "Space"),
    (VK_TAB, "Tab"),
    (VK_INSERT, "Insert"),
    (VK_DELETE, "Delete"),
    (VK_HOME, "Home"),
    (VK_END, "End"),
    (VK_PRIOR, "PageUp"),
    (VK_NEXT, "PageDown"),
    (VK_UP, "ArrowUp"),
    (VK_DOWN, "ArrowDown"),
    (VK_LEFT, "ArrowLeft"),
    (VK_RIGHT, "ArrowRight"),
    (VK_RETURN, "Enter"),
    (VK_BACK, "Backspace"),
];

const LETTER_ROWS: [(u16, &str); 3] = [(0x10, "QWERTYUIOP"), (0x1E, "ASDFGHJKL"), (0x2C, "ZXCVBNM")];
const DIGIT_ROW: (u16, &str) = (0x02, "1234567890");

// Tells whether a key is a modifier or lock key, which never makes a shortcut alone.
fn modifier(key: &Key) -> bool {
    MODIFIERS.contains(&key.vk)
}

// Returns the character at a scan code's place in a keyboard row, or nothing outside the row.
fn at_place(scan: u16, (first, row): (u16, &str)) -> Option<char> {
    row.chars().nth(usize::from(scan.checked_sub(first)?))
}

// Returns the name of a function key from F1 to F24, or nothing for other keys.
fn function_key(vk: u16) -> Option<String> {
    (VK_F1..=VK_F24).contains(&vk).then(|| format!("F{}", vk - VK_F1 + 1))
}

// Returns a key's shortcut name: a letter, function key, letter or digit by place, or a named key.
fn key_name(key: &Key) -> Option<String> {
    if let Some(letter) = u8::try_from(key.vk).ok().filter(u8::is_ascii_uppercase) {
        return Some(char::from(letter).to_string());
    }
    if let Some(name) = function_key(key.vk) {
        return Some(name);
    }
    let placed = LETTER_ROWS.iter().find_map(|row| at_place(key.scan, *row)).or_else(|| at_place(key.scan, DIGIT_ROW));
    if let Some(found) = placed {
        return Some(found.to_string());
    }
    NAMED.iter().find(|(vk, _)| *vk == key.vk).map(|(_, name)| name.to_string())
}

// Returns the shortcut a key press makes, or nothing unless a modifier is held or it is a function key.
pub fn accelerator_of(key: &Key) -> Option<String> {
    if modifier(key) {
        return None;
    }
    let name = key_name(key)?;
    let held = [(key.mods.ctrl, "Ctrl"), (key.mods.alt, "Alt"), (key.mods.shift, "Shift"), (key.mods.win, "Win")];
    let mut parts: Vec<&str> = held.iter().filter(|(on, _)| *on).map(|(_, part)| *part).collect();
    if parts.is_empty() && function_key(key.vk).is_none() {
        return None;
    }
    parts.push(&name);
    Some(parts.join("+"))
}

// Returns the hint for a key press that cannot be a shortcut, quiet for modifier keys alone.
pub fn capture_hint(key: &Key) -> Option<String> {
    if modifier(key) {
        return None;
    }
    let held = key.mods.ctrl || key.mods.alt || key.mods.shift || key.mods.win;
    Some(t(if held { "actions.shortcut.blockedKey" } else { "actions.shortcut.needsModifier" }))
}

// ------------ Writing A Shortcut ------------
// A shortcut split into its keys at every plus sign that is not the last character, so "Ctrl++" is Ctrl and the
// plus key, and the keys joined with spaced plus signs.

// Splits a shortcut into its keys at each plus sign, keeping a final plus as the plus key.
fn accelerator_keys(accelerator: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut start = 0;
    let mut chars = accelerator.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '+' && chars.peek().is_some() {
            keys.push(&accelerator[start..at]);
            start = at + c.len_utf8();
        }
    }
    keys.push(&accelerator[start..]);
    keys.into_iter().map(str::trim).filter(|key| !key.is_empty()).map(str::to_string).collect()
}

// Returns a shortcut with spaced plus signs between its keys.
pub fn spaced_accelerator(accelerator: &str) -> String {
    accelerator_keys(accelerator).join(" + ")
}

// ------------ Keys ------------
// A shortcut drawn as key caps, each with a thicker bottom edge, 5 px apart as the overlay settings row sets them; the
// overlay's compact form is one small monospaced pill.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeysProps {
    pub accelerator: String,
    pub compact: bool,
}

pub struct Keys {
    pub node: NodeId,
    parts: Vec<NodeId>,
    props: Option<KeysProps>,
}

impl Keys {
    // Places a shortcut's keys under a parent node, waiting to draw until a scene is there.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: KeysProps) -> Keys {
        let Some(scene) = cx.scene() else {
            return Keys { node: parent, parts: Vec::new(), props: Some(props) };
        };
        let node = scene.add(parent, plain_box());
        let mut keys = Keys { node, parts: Vec::new(), props: None };
        keys.dress(scene, props);
        keys
    }

    // Draws the shortcut again only when its text or compact form changed.
    pub fn set(&mut self, cx: &mut Cx, props: KeysProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the shortcut as one small pill when compact, else as a row of key caps.
    fn dress(&mut self, scene: &mut Scene, props: KeysProps) {
        for part in self.parts.drain(..) {
            scene.remove(part);
        }
        if props.compact {
            scene.set_content(self.node, Content::Box(plate(white(0.09), None, RADIUS_TINY)));
            scene.set_style(self.node, Style { padding: pad(7.0, 3.0), shrink: 0.0, ..flow() });
            let mut look = label(&spaced_accelerator(&props.accelerator), super::mono(10.5, 400), white(0.72));
            (look.tabular, look.line_height) = (true, LineHeight::Times(1.5));
            let text = scene.add(self.node, Content::Text(look));
            scene.set_style(text, flow());
            self.parts.push(text);
        } else {
            scene.set_content(self.node, Content::Box(BoxLook::default()));
            let style = Style { direction: Direction::Row, align: Align::Center, gap: (CAP_GAP, 0.0), ..flow() };
            scene.set_style(self.node, style);
            for key in accelerator_keys(&props.accelerator) {
                self.parts.push(cap(scene, self.node, &key));
            }
        }
        self.props = Some(props);
    }
}

// Draws one key cap with its thicker bottom edge and returns its node.
fn cap(scene: &mut Scene, parent: NodeId, key: &str) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.08), Some((white(0.2), false)), RADIUS_SMALL)));
    let style = Style {
        size: (Dim::Auto, Dim::Px(24.0)),
        min: (Dim::Px(26.0), Dim::Auto),
        padding: Edges { top: 1.0, right: 8.0, bottom: 2.0, left: 8.0 },
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    let edge = scene.add(node, Content::Box(BoxLook { fill: Fill::Solid(white(0.2)), ..BoxLook::default() }));
    let inset = Edges { top: Dim::Auto, right: Dim::Px(3.0), bottom: Dim::Px(1.0), left: Dim::Px(3.0) };
    scene.set_style(
        edge,
        Style { position: Position::Absolute, inset, size: (Dim::Auto, Dim::Px(1.0)), ..Style::default() },
    );
    scene.set_input(edge, Input { hit: Hit::None, ..Input::default() });
    let mut look = label(key, super::sans(12.0, 600), white(1.0));
    look.line_height = LineHeight::Times(1.0);
    let text = scene.add(node, Content::Text(look));
    scene.set_style(text, flow());
    node
}

// ------------ Shortcut Capture ------------
// While a picker listens it gets every key of its window, and the overlay's shortcuts stay paused, renewed every 8 s.
// Ending, losing the window focus and removing the picker always resume the overlay's shortcuts.

#[derive(Default)]
pub struct ShortcutCapture {
    capturing: Option<String>,
    serial: Rc<Cell<u32>>,
}

impl ShortcutCapture {
    // Returns the id of the picker that is listening, or nothing when none is.
    pub fn capturing(&self) -> Option<&str> {
        self.capturing.as_deref()
    }

    // Starts a picker listening, taking every key of the window and pausing the overlay's shortcuts.
    pub fn start(&mut self, cx: &mut Cx, id: &str) {
        self.capturing = Some(id.to_string());
        if let Some(scene) = cx.scene() {
            peebify_ui::focus::capture_keys(scene, true);
        }
        suspend_overlay_hotkeys(cx, true);
        let serial = self.bump();
        keep_alive(cx, self.serial.clone(), serial);
    }

    // Stops listening, gives the keys back to the window and resumes the overlay's shortcuts.
    pub fn end(&mut self, cx: &mut Cx) {
        self.capturing = None;
        if let Some(scene) = cx.scene() {
            peebify_ui::focus::capture_keys(scene, false);
        }
        self.bump();
        suspend_overlay_hotkeys(cx, false);
    }

    // Handles a key while listening, ending on Escape or on a usable shortcut, which it returns.
    pub fn key(&mut self, cx: &mut Cx, key: &Key) -> Option<String> {
        if self.capturing.is_none() || !key.down {
            return None;
        }
        if key.vk == VK_ESCAPE {
            self.end(cx);
            return None;
        }
        let accelerator = accelerator_of(key)?;
        self.end(cx);
        Some(accelerator)
    }

    // Stops any listening as the picker goes away, so the overlay's shortcuts always resume.
    pub fn remove(mut self, cx: &mut Cx) {
        self.end(cx);
    }

    // Moves on to a new listening turn so older keep-alive timers stop renewing the pause.
    fn bump(&self) -> u32 {
        let next = self.serial.get().wrapping_add(1);
        self.serial.set(next);
        next
    }
}

// Renews the overlay shortcut pause every 8 seconds for as long as the same listening turn lasts.
fn keep_alive(cx: &mut Cx, serial: Rc<Cell<u32>>, mine: u32) {
    cx.after(KEEP_ALIVE, move |cx, _| {
        if serial.get() == mine {
            suspend_overlay_hotkeys(cx, true);
            keep_alive(cx, serial, mine);
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_ui::event::Mods;
    use serde_json::json;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F13, VK_F9, VK_NUMPAD1, VK_OEM_3, VK_OEM_COMMA};

    use crate::views::data::ResourceQuality;
    use crate::views::ipc::{ShaderHeld, ShaderOutcome};

    use super::*;

    // ------------ App Events Tests ------------
    // The route table, a job turning finished, shader compiles told once, the stop and restore rules, and the
    // notifications the events push.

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
        assert_eq!(route_of(crate::backend::system::window::QUIT_ASK_EVENT), Some(Route::QuitAsk));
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
        let resumes = |n: &crate::views::store::Notification| {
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
        let Some(store::Modal::Confirm(asked)) = &stores.modal.modal else {
            panic!("no dialog opened");
        };
        assert_eq!((asked.message.as_str(), asked.cancel_label.clone()), ("The file was damaged.", Some(None)));
        assert_eq!(asked.confirm_label, Some(t("common.ok")));
    }

    #[test]
    fn the_quit_prompt_words_each_risky_job_and_offers_the_tray() {
        for kind in ["move", "uninstall", "unpack", "patch", "repair"] {
            let key = quit_warning_key(kind).expect(kind);
            assert!(has(key), "{key}");
        }
        assert_eq!(quit_warning_key("download"), None);
        let moving = quit_warning("move", Some("wuwa"));
        assert_eq!(moving, tv("app.quit.move", &[("name", Arg::Text(wuwa()))]));
        assert!(moving.contains(&wuwa()), "{moving}");
        assert_eq!(quit_warning("something", None), tv("app.quit.other", &[("name", Arg::Text(t("app.theGame")))]));
        let mut stores = Stores::default();
        ask_quit(&mut stores, &serde_json::json!({ "kind": "repair", "gameId": "wuwa" }));
        let Some(store::Modal::Confirm(asked)) = &stores.modal.modal else {
            panic!("no quit prompt opened");
        };
        assert_eq!((asked.title.clone(), asked.danger), (t("app.quit.title"), true));
        assert_eq!(asked.confirm_label, Some(t("app.quit.quitAnyway")));
        assert_eq!(asked.message, tv("app.quit.repair", &[("name", Arg::Text(wuwa()))]));
        assert_eq!(stores.modal.extra.as_ref().map(|extra| extra.label.clone()), Some(t("app.quit.keepInTray")));
        let again = asked.clone();
        store::open_confirm(&mut stores, again);
        assert!(stores.modal.extra.is_none(), "another dialog drops the second choice");
    }

    #[test]
    fn a_fold_wait_is_keyed_to_its_game() {
        let mut stores = Stores::default();
        tell_fold_waits(&mut stores, "wuwa");
        let note = &stores.notifications.items[0];
        assert_eq!(note.key.as_deref(), Some("shader-fold-waits:wuwa"));
        assert_eq!(note.title, tv("app.shaderFoldWaits.title", &named(wuwa())));
    }

    // ------------ Hotkey Helpers Tests ------------
    // hotkeys.test.ts: function keys alone and other keys with a modifier, the plus key kept as a key, quiet hints for
    // modifier and lock keys, the two hints; then letters and digits by their place, named keys and the key split.

    fn press(vk: u16, scan: u16, mods: Mods) -> Key {
        Key { vk, scan, down: true, mods, ..Key::default() }
    }

    fn bare(vk: u16, scan: u16) -> Key {
        press(vk, scan, Mods::default())
    }

    const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false, win: false };

    #[test]
    fn takes_function_keys_alone_and_other_keys_with_a_modifier() {
        assert_eq!(accelerator_of(&bare(VK_F9, 0x43)).as_deref(), Some("F9"));
        let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(u16::from(b'K'), 0x25, ctrl_shift)).as_deref(), Some("Ctrl+Shift+K"));
        assert_eq!(accelerator_of(&bare(u16::from(b'K'), 0x25)), None);
    }

    #[test]
    fn keeps_the_plus_key_as_a_key_of_its_own() {
        assert_eq!(spaced_accelerator("Ctrl+Shift+S"), "Ctrl + Shift + S");
        assert_eq!(spaced_accelerator("Ctrl++"), "Ctrl + +");
    }

    #[test]
    fn stays_quiet_while_a_modifier_or_lock_key_is_held() {
        let held = [
            (VK_CONTROL, 0x1D),
            (VK_MENU, 0x38),
            (VK_RMENU, 0x38),
            (VK_SHIFT, 0x2A),
            (VK_LWIN, 0x5B),
            (VK_CAPITAL, 0x3A),
            (VK_NUMLOCK, 0x45),
            (VK_SCROLL, 0x46),
        ];
        for (vk, scan) in held {
            assert_eq!(accelerator_of(&bare(vk, scan)), None, "{vk:#x}");
            assert_eq!(capture_hint(&bare(vk, scan)), None, "{vk:#x}");
            assert_eq!(capture_hint(&press(vk, scan, CTRL)), None, "{vk:#x}");
        }
    }

    #[test]
    fn asks_for_a_modifier_when_a_bare_key_is_pressed() {
        let hint = capture_hint(&bare(u16::from(b'K'), 0x25));
        assert_eq!(hint.as_deref(), Some("Add Ctrl, Alt or Shift, or use a function key."));
    }

    #[test]
    fn says_the_key_itself_is_unusable_when_a_modifier_was_already_held() {
        let backquote = press(VK_OEM_3, 0x29, CTRL);
        assert_eq!(accelerator_of(&backquote), None);
        assert!(capture_hint(&backquote).is_some_and(|hint| hint.starts_with("That key cannot be used")));
    }

    #[test]
    fn letters_and_digits_go_by_their_place_and_named_keys_by_name() {
        assert_eq!(accelerator_of(&press(VK_OEM_COMMA, 0x32, CTRL)).as_deref(), Some("Ctrl+M"));
        assert_eq!(accelerator_of(&press(u16::from(b'1'), 0x02, CTRL)).as_deref(), Some("Ctrl+1"));
        assert_eq!(accelerator_of(&press(0xDE, 0x0B, CTRL)).as_deref(), Some("Ctrl+0"));
        assert_eq!(accelerator_of(&press(VK_NUMPAD1, 0x4F, CTRL)), None);
        let alt = Mods { alt: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(VK_NEXT, 0x51, alt)).as_deref(), Some("Alt+PageDown"));
        assert_eq!(accelerator_of(&press(VK_SPACE, 0x39, CTRL)).as_deref(), Some("Ctrl+Space"));
        assert_eq!(accelerator_of(&press(VK_BACK, 0x0E, CTRL)).as_deref(), Some("Ctrl+Backspace"));
        let win = Mods { win: true, shift: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(VK_F13, 0x64, win)).as_deref(), Some("Shift+Win+F13"));
        assert_eq!(accelerator_of(&bare(VK_F24, 0x76)).as_deref(), Some("F24"));
        assert_eq!(accelerator_of(&bare(VK_RETURN, 0x1C)), None);
    }

    #[test]
    fn a_shortcut_splits_at_every_plus_but_the_last_character() {
        assert_eq!(accelerator_keys("+"), ["+"]);
        assert_eq!(accelerator_keys("++"), ["+"]);
        assert_eq!(accelerator_keys(" Ctrl + Alt + Delete "), ["Ctrl", "Alt", "Delete"]);
        assert!(accelerator_keys("").is_empty());
        assert_eq!(spaced_accelerator("F10"), "F10");
    }
}

#[cfg(test)]
mod app_notices_tests {
    use super::*;

    // ------------ App Notices Tests ------------
    // The notifications pushed for finished and failed jobs, finished or failed shader compiles, and recorded sessions.

    fn game() -> String {
        game_meta(Some("wuwa")).name
    }

    fn named(name: &str) -> Vec<(&'static str, Arg)> {
        vec![("game", Arg::Text(name.to_string()))]
    }

    fn job(phase: &str, change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let mut job = QueueJob {
            id: "j1".to_string(),
            game_id: "wuwa".to_string(),
            kind: "install".to_string(),
            phase: phase.to_string(),
            ..QueueJob::default()
        };
        change(&mut job);
        job
    }

    fn only(stores: &Stores) -> &crate::views::store::Notification {
        assert_eq!(stores.notifications.items.len(), 1);
        &stores.notifications.items[0]
    }

    #[test]
    fn tells_that_the_job_finished_by_its_kind() {
        let made = job_notice_of(&job("done", |_| {}), "update").unwrap();
        assert_eq!(made.kind, NotifType::Success);
        assert_eq!(made.title, tv("app.jobDone.title.update", &named(&game())));
        assert_eq!(made.text, t("app.jobDone.text.update"));
        assert_eq!(made.action, None);
    }

    #[test]
    fn uses_the_backends_message_when_it_sends_one() {
        let made = job_notice_of(&job("done", |j| j.message = Some("Moved to D:/Games.".to_string())), "move").unwrap();
        assert_eq!(made.kind, NotifType::Success);
        assert_eq!(made.title, tv("app.jobDone.title.move", &named(&game())));
        assert_eq!(made.text, "Moved to D:/Games.");
    }

    #[test]
    fn falls_back_to_general_wording_for_a_kind_with_no_strings_of_its_own() {
        let made = job_notice_of(&job("done", |_| {}), "preload").unwrap();
        assert_eq!(made.title, tv("app.jobDone.titleOther", &named(&game())));
        assert_eq!(made.text, tv("app.jobDone.textOther", &[("kind", Arg::Text("preload".to_string()))]));
    }

    #[test]
    fn names_an_unknown_game_by_its_id() {
        let made = job_notice_of(&job("done", |j| j.game_id = "mystery".to_string()), "install").unwrap();
        assert_eq!(made.title, tv("app.jobDone.title.install", &named("mystery")));
    }

    #[test]
    fn warns_offering_the_leftover_folder_when_an_uninstall_or_move_left_files_behind() {
        let mut stores = Stores::default();
        let left = job("done", |j| {
            j.warning = true;
            j.message = Some("Some files were in use.".to_string());
        });
        job_notice(&mut stores, &left, "uninstall");
        let note = only(&stores);
        assert_eq!((note.kind, note.text.as_str()), (NotifType::Warning, "Some files were in use."));
        assert_eq!(note.action.as_ref().map(|action| action.label.clone()), Some(t("common.openFolder")));
        assert_eq!(job_notice_of(&left, "uninstall").unwrap().action, Some(JobAction::OpenFolder(GameId::Wuwa)));
        assert!(stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn says_how_much_space_a_finished_job_freed() {
        let freed = job_notice_of(&job("done", |j| j.freed_bytes = 4096.0), "update").unwrap();
        let text = tv("app.jobDone.text.update", &named(&game()));
        assert_eq!(freed.text, format!("{text} Freed {} of old files.", fmt_bytes(4096.0)));
        assert_eq!(job_notice_of(&job("done", |_| {}), "update").unwrap().text, text);
    }

    #[test]
    fn warns_with_no_folder_to_open_for_other_kinds() {
        let made = job_notice_of(&job("done", |j| j.warning = true), "install").unwrap();
        assert_eq!((made.kind, made.action), (NotifType::Warning, None));
    }

    #[test]
    fn says_nothing_for_a_job_still_running() {
        let mut stores = Stores::default();
        job_notice(&mut stores, &job("downloading", |_| {}), "install");
        job_notice(&mut stores, &job("finalizing", |_| {}), "cleanup");
        assert!(stores.notifications.items.is_empty());
        assert!(!stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn a_cleanup_tells_what_it_freed_or_that_the_files_are_tidy() {
        let freed = job_notice_of(&job("done", |j| j.freed_bytes = 4096.0), "cleanup").unwrap();
        assert_eq!(freed.kind, NotifType::Success);
        assert_eq!(freed.title, tv("app.jobDone.title.cleanup", &named(&game())));
        assert_eq!(freed.text, format!("Freed {} of old files.", fmt_bytes(4096.0)));
        let tidy = job_notice_of(&job("done", |_| {}), "cleanup").unwrap();
        assert_eq!(tidy.text, format!("Nothing to clean up. {}'s files are tidy.", game()));
        let failed = job_notice_of(&job("error", |j| j.error = Some("Offline.".to_string())), "cleanup").unwrap();
        assert_eq!((failed.kind, failed.text.as_str()), (NotifType::Error, "Offline."));
        assert_eq!(failed.title, tv("app.jobFailed.title.cleanup", &named(&game())));
        assert_eq!(failed.action, Some(JobAction::OpenDownloads));
        let behind = job("error", |j| j.error_code = Some("repairNeedsUpdate".to_string()));
        assert_eq!(job_notice_of(&behind, "cleanup").unwrap().action, Some(JobAction::Update(GameId::Wuwa)));
    }

    #[test]
    fn tells_the_error_keyed_to_the_game_and_offers_the_downloads_page() {
        let mut stores = Stores::default();
        job_notice(&mut stores, &job("error", |j| j.error = Some("Disk full.".to_string())), "install");
        let note = only(&stores);
        assert_eq!(note.kind, NotifType::Error);
        assert_eq!(note.title, tv("app.jobFailed.title.install", &named(&game())));
        assert_eq!(note.text, "Disk full.");
        assert_eq!(note.key.as_deref(), Some(job_key("wuwa").as_str()));
        assert_eq!(note.action.as_ref().map(|action| action.label.clone()), Some(t("app.openDownloads")));
    }

    #[test]
    fn uses_the_general_error_text_and_title_when_there_are_none_of_its_own() {
        let made = job_notice_of(&job("error", |_| {}), "preload").unwrap();
        let vars = [("game", Arg::Text(game())), ("kind", Arg::Text("preload".to_string()))];
        assert_eq!(made.title, tv("app.jobFailed.titleOther", &vars));
        assert_eq!(made.text, t("common.genericError"));
    }

    #[test]
    fn offers_the_update_when_a_repair_needs_the_game_updated_first() {
        let needs = job("error", |j| {
            j.kind = "repair".to_string();
            j.error = Some("Update first.".to_string());
            j.error_code = Some("repairNeedsUpdate".to_string());
        });
        let made = job_notice_of(&needs, "repair").unwrap();
        assert_eq!((made.kind, made.text.as_str()), (NotifType::Error, "Update first."));
        assert_eq!(made.title, tv("app.jobFailed.title.repair", &named(&game())));
        assert_eq!(made.key, Some(job_key("wuwa")));
        assert_eq!(made.action, Some(JobAction::Update(GameId::Wuwa)));
        assert_eq!(action_run(&JobAction::Update(GameId::Wuwa)).0, t("common.update"));
    }

    #[test]
    fn offers_the_downloads_page_when_a_repair_failed_for_another_reason() {
        let failed = job("error", |j| {
            j.kind = "repair".to_string();
            j.error = Some("Disk full.".to_string());
        });
        assert_eq!(job_notice_of(&failed, "repair").unwrap().action, Some(JobAction::OpenDownloads));
    }

    fn finished(change: impl FnOnce(&mut ShaderFinishedItem)) -> ShaderFinishedItem {
        let mut item = ShaderFinishedItem {
            game_id: "wuwa".to_string(),
            kind: Some(ShaderJobKind::Compile),
            ..ShaderFinishedItem::default()
        };
        change(&mut item);
        item
    }

    fn recorded(change: impl FnOnce(&mut ShaderRecorded)) -> ShaderRecorded {
        let mut rec = ShaderRecorded {
            game_id: "wuwa".to_string(),
            attached: true,
            status: ShaderRecordedStatus::Recorded,
            ..ShaderRecorded::default()
        };
        change(&mut rec);
        rec
    }

    fn rows(stores: &Stores) -> Vec<(NotifType, String, String)> {
        stores.notifications.items.iter().map(|n| (n.kind, n.title.clone(), n.text.clone())).collect()
    }

    fn counted(n: f64) -> Vec<(&'static str, Arg)> {
        vec![("count", Arg::Number(n)), ("n", Arg::Text(fmt_count(n))), ("game", Arg::Text(game()))]
    }

    #[test]
    fn tells_a_failed_compile_as_an_error_with_its_failure_text() {
        let mut stores = Stores::default();
        let item = finished(|i| i.code = Some("driverCrashed".to_string()));
        shader_finished_notice(&mut stores, &item, FinishedNotice::Failed);
        let note = only(&stores);
        assert_eq!(note.kind, NotifType::Error);
        assert_eq!(note.key.as_deref(), Some("shader-failed:wuwa"));
        assert_eq!(note.title, tv("app.shaderCompileFailed.title", &named(&game())));
        assert_eq!(note.text, t("shaders.failure.driverCrashed"));
    }

    #[test]
    fn tells_a_failed_scan_by_its_own_title_with_the_general_failure_for_an_unknown_code() {
        let mut stores = Stores::default();
        let item = finished(|i| {
            i.kind = Some(ShaderJobKind::Scan);
            i.code = Some("somethingNew".to_string());
        });
        shader_finished_notice(&mut stores, &item, FinishedNotice::Failed);
        let note = only(&stores);
        assert_eq!(note.kind, NotifType::Error);
        assert_eq!(note.title, tv("app.shaderScanFailed.title", &named(&game())));
        assert_eq!(note.text, t("shaders.failure.other"));
    }

    #[test]
    fn warns_when_the_compile_before_a_launch_failed() {
        let mut stores = Stores::default();
        let item = finished(|i| {
            i.prelaunch = true;
            i.code = Some("compilerStart".to_string());
        });
        shader_finished_notice(&mut stores, &item, FinishedNotice::Prelaunch);
        let note = only(&stores);
        assert_eq!((note.kind, note.key.as_deref()), (NotifType::Warning, Some("shader-failed:wuwa")));
        assert_eq!(note.title, tv("app.shaderLaunchFailed.title", &named(&game())));
        assert_eq!(note.text, t("shaders.failure.compilerStart"));
    }

    #[test]
    fn warns_why_a_game_cant_be_compiled_or_in_general_for_a_reason_it_doesnt_know() {
        let mut stores = Stores::default();
        let unsupported = |id: &str, code: Option<&str>| {
            finished(|i| {
                i.game_id = id.to_string();
                i.code = code.map(str::to_string);
            })
        };
        shader_finished_notice(&mut stores, &unsupported("wuwa", Some("notDirectX")), FinishedNotice::Unsupported);
        shader_finished_notice(&mut stores, &unsupported("zzz", Some("other-thing")), FinishedNotice::Unsupported);
        shader_finished_notice(&mut stores, &unsupported("hsr", None), FinishedNotice::Unsupported);
        let row = |id: &str, key: &str| {
            let vars = named(&game_meta(Some(id)).name);
            (NotifType::Warning, tv("app.shaderUnsupported.title", &vars), tv(key, &vars))
        };
        assert_eq!(
            rows(&stores),
            [
                row("hsr", "app.shaderUnsupported.other"),
                row("zzz", "app.shaderUnsupported.other"),
                row("wuwa", "app.shaderUnsupported.notDirectX"),
            ]
        );
    }

    #[test]
    fn calls_an_unknown_game_the_game() {
        let mut stores = Stores::default();
        shader_finished_notice(&mut stores, &finished(|i| i.game_id = "mystery".to_string()), FinishedNotice::Failed);
        assert_eq!(only(&stores).title, tv("app.shaderCompileFailed.title", &named(&t("app.theGame"))));
    }

    #[test]
    fn tells_how_many_shaders_a_recording_added() {
        let mut stores = Stores::default();
        shader_recorded_notice(&mut stores, &recorded(|r| r.added = 1.0));
        let note = only(&stores);
        assert_eq!(note.kind, NotifType::Success);
        assert_eq!(note.title, tv("app.shaderRecorded.title", &named(&game())));
        assert_eq!(note.text, tv("app.shaderRecorded.added", &counted(1.0)));
        assert_eq!(note.text, format!("Recorded 1 new shader from {}.", game()));
    }

    #[test]
    fn warns_when_the_recording_stopped_early() {
        let mut stores = Stores::default();
        shader_recorded_notice(
            &mut stores,
            &recorded(|r| {
                r.added = 3.0;
                r.error = Some("Pipe closed.".to_string());
            }),
        );
        let note = only(&stores);
        assert_eq!(note.kind, NotifType::Warning);
        let added = tv("app.shaderRecorded.added", &counted(3.0));
        assert_eq!(note.text, format!("{added} {}", t("app.shaderRecorded.stoppedEarly")));
    }

    #[test]
    fn adds_how_many_pipelines_came_before_the_recorder_attached() {
        let mut stores = Stores::default();
        shader_recorded_notice(
            &mut stores,
            &recorded(|r| {
                r.status = ShaderRecordedStatus::NothingNew;
                r.before_recorder = 2.0;
            }),
        );
        let missed = tv("app.shaderRecorded.missedEarly", &[("count", Arg::Number(2.0)), ("n", Arg::Text("2".into()))]);
        assert_eq!(only(&stores).text, format!("{} {missed}", tv("app.shaderRecorded.none", &named(&game()))));
    }

    #[test]
    fn tells_each_status_with_its_own_type_and_text() {
        let cases = [
            (ShaderRecordedStatus::Modded, NotifType::Info, "app.shaderRecorded.modded"),
            (ShaderRecordedStatus::Missing, NotifType::Warning, "app.shaderRecorded.missing"),
            (ShaderRecordedStatus::Unchecked, NotifType::Warning, "app.shaderRecorded.unchecked"),
            (ShaderRecordedStatus::Stopped, NotifType::Info, "app.shaderRecorded.stopped"),
            (ShaderRecordedStatus::Full, NotifType::Info, "app.shaderRecorded.full"),
            (ShaderRecordedStatus::NoPipelines, NotifType::Warning, "app.shaderRecorded.noPipelines"),
            (ShaderRecordedStatus::NothingNew, NotifType::Info, "app.shaderRecorded.none"),
        ];
        let title = tv("app.shaderRecorded.title", &named(&game()));
        for (status, kind, key) in cases {
            let mut stores = Stores::default();
            shader_recorded_notice(&mut stores, &recorded(|r| r.status = status));
            assert_eq!(rows(&stores), [(kind, title.clone(), tv(key, &named(&game())))], "{status:?}");
        }
    }

    #[test]
    fn a_launch_too_short_to_judge_tells_nothing() {
        let mut stores = Stores::default();
        shader_recorded_notice(&mut stores, &recorded(|r| r.status = ShaderRecordedStatus::TooShort));
        assert!(rows(&stores).is_empty());
        assert_eq!("too-short".parse::<ShaderRecordedStatus>(), Ok(ShaderRecordedStatus::TooShort));
    }

    #[test]
    fn tells_that_recording_was_turned_off_for_new_anti_cheat_files() {
        let mut stores = Stores::default();
        shader_recorded_notice(&mut stores, &recorded(|r| r.status = ShaderRecordedStatus::AntiCheat));
        let vars = named(&game());
        assert_eq!(
            rows(&stores),
            [(
                NotifType::Warning,
                tv("app.shaderRecorded.turnedOffTitle", &vars),
                tv("app.shaderRecorded.antiCheat", &vars)
            )]
        );
    }

    #[test]
    fn names_the_graphics_api_a_game_never_used_directx_11_when_unknown() {
        let mut stores = Stores::default();
        shader_recorded_notice(
            &mut stores,
            &recorded(|r| {
                r.status = ShaderRecordedStatus::NotHooked;
                r.api = Some("vulkan".to_string());
            }),
        );
        shader_recorded_notice(
            &mut stores,
            &recorded(|r| {
                r.game_id = "zzz".to_string();
                r.status = ShaderRecordedStatus::NotHooked;
            }),
        );
        let texts: Vec<String> = rows(&stores).into_iter().map(|(_, _, text)| text).collect();
        let hooked = |id: &str, api: &str| {
            let vars = [("game", Arg::Text(game_meta(Some(id)).name)), ("api", Arg::Text(api.to_string()))];
            tv("app.shaderRecorded.notHooked", &vars)
        };
        assert_eq!(texts, [hooked("zzz", "DirectX 11"), hooked("wuwa", "Vulkan")]);
    }

    #[test]
    fn warns_that_the_recorder_failed_in_the_game_or_never_attached() {
        let mut stores = Stores::default();
        shader_recorded_notice(&mut stores, &recorded(|r| r.status = ShaderRecordedStatus::HelperExited));
        shader_recorded_notice(
            &mut stores,
            &recorded(|r| {
                r.game_id = "zzz".to_string();
                r.status = ShaderRecordedStatus::NotAttached;
                r.attached = false;
            }),
        );
        let kinds: Vec<(NotifType, String)> = rows(&stores).into_iter().map(|(kind, _, text)| (kind, text)).collect();
        assert_eq!(
            kinds,
            [
                (NotifType::Warning, tv("app.shaderRecorded.noAttach", &named(&game_meta(Some("zzz")).name))),
                (NotifType::Warning, tv("app.shaderRecorded.failedInGame", &named(&game()))),
            ]
        );
        let titles: Vec<String> = rows(&stores).into_iter().map(|(_, title, _)| title).collect();
        assert!(titles.iter().all(|title| title.starts_with("Recording failed for")), "{titles:?}");
    }

    #[test]
    fn a_game_that_keeps_the_recorder_out_says_recording_was_turned_off() {
        let mut stores = Stores::default();
        shader_recorded_notice(&mut stores, &recorded(|r| r.status = ShaderRecordedStatus::KeptOut));
        let shown: Vec<(NotifType, String, String)> = rows(&stores);
        assert_eq!(
            shown,
            [(
                NotifType::Warning,
                tv("app.shaderRecorded.turnedOffTitle", &named(&game())),
                tv("app.shaderRecorded.keptOut", &named(&game())),
            )]
        );
    }
}
