// ------------ Games Bridge ------------
// Typed calls and readers for games and launching, the download queue and where a job failure becomes a
// notification, the news panel and game upkeep, and everything the install dialog needs.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::i18n::t;
use super::ipc::{get_config_values, id_of, parse, string, truthy, PendingInstall};
use super::rpc::{self, surface_failure, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{GameId, ResourceQuality};
use crate::views::store::notifications_store::{job_failure_key, Notice, NotifType};
use crate::views::store::queue_store::{OnQueued, WatchId};
use crate::views::store::{Changed, Stores};

// ------------ Games and Launching ------------
// Listing games, launching them, and the events for a game starting, stopping, failing to launch, or having an update
// available.

#[derive(Clone, Debug, PartialEq)]
pub struct GameInfo {
    pub id: GameId,
    pub installed: bool,
    pub pending_install: Option<PendingInstall>,
    pub quality_switch: Option<ResourceQuality>,
}

// Lists the config keys every game's entry in the game list is read from.
fn list_keys() -> Vec<String> {
    let fields = ["gamePath", "pendingInstall", "qualitySwitch", "resourceQuality"];
    GameId::ALL.iter().flat_map(|id| fields.map(|field| format!("games.{}.{field}", id.as_str()))).collect()
}

// Reads each game's installed state, pending install and quality switch from config values.
pub fn game_infos(cfg: &Map<String, Value>) -> Vec<GameInfo> {
    let quality = |v: Option<&Value>| v.and_then(Value::as_str).and_then(|q| q.parse::<ResourceQuality>().ok());
    GameId::ALL
        .into_iter()
        .map(|id| {
            let field = |name: &str| cfg.get(&format!("games.{}.{name}", id.as_str()));
            let switch_to = quality(field("qualitySwitch"));
            let chosen = quality(field("resourceQuality"));
            let pending = field("pendingInstall").filter(|p| p.get("path").is_some_and(truthy));
            GameInfo {
                id,
                installed: field("gamePath").is_some_and(truthy),
                quality_switch: switch_to.filter(|target| chosen.is_none_or(|chosen| chosen == *target)),
                pending_install: pending.map(|p| PendingInstall {
                    path: p
                        .get("path")
                        .map(|path| path.as_str().map_or_else(|| path.to_string(), str::to_string))
                        .unwrap_or_default(),
                    version_type: p.get("versionType").filter(|v| truthy(v)).map_or_else(
                        || "default".to_string(),
                        |v| v.as_str().map_or_else(|| v.to_string(), str::to_string),
                    ),
                }),
            }
        })
        .collect()
}

// Reads every game's entry for the game list, handing the caller none when the read fails.
pub fn list_games(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameInfo>>) + 'static) {
    get_config_values(cx, list_keys(), move |cx, screens, cfg| then(cx, screens, cfg.map(|cfg| game_infos(&cfg))));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Launched {
    pub accepted: bool,
    pub via_steam: bool,
}

// Launches the game and tells the caller whether it was accepted and whether Steam runs it.
pub fn launch_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Launched) + 'static) {
    rpc::action(cx, Some("actions.failed.launch"), "launch-game", vec![json!(id.as_str())], move |cx, screens, r| {
        let accepted = r.ok();
        let via_steam = accepted && r.get::<bool>("viaSteam") == Some(true);
        then(cx, screens, Launched { accepted, via_steam });
    });
}

// Returns which of the given games are running, or none when the reply has no list.
pub fn running_ids(reply: Option<&Reply>, ids: &[GameId]) -> Option<Vec<GameId>> {
    let running = reply?.value().get("runningIds")?.as_array()?;
    let running: Vec<String> =
        running.iter().map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_string)).collect();
    Some(ids.iter().copied().filter(|id| running.iter().any(|on| on == id.as_str())).collect())
}

// Asks which of the given games are running and hands them to the caller.
pub fn get_running_game_ids(
    cx: &mut Cx<'_>,
    ids: Vec<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameId>>) + 'static,
) {
    rpc::read(cx, "get-running-game", vec![], move |cx, screens, reply| {
        then(cx, screens, running_ids(reply.as_ref(), &ids));
    });
}

// Reads the id of the game that just started.
pub fn game_started(p: &Value) -> String {
    id_of(p)
}

// Reads the id of the game that just stopped.
pub fn game_stopped(p: &Value) -> String {
    id_of(p)
}

// Reads the game id and reason of a launch that failed.
pub fn game_launch_failed(p: &Value) -> (String, String) {
    (id_of(p), string(&p["reason"]))
}

// Reads the game id, error and message of mods that failed to load.
pub fn mods_load_failed(p: &Value) -> (String, String, String) {
    (string(&p["gameId"]), string(&p["error"]), string(&p["message"]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModsNoticeKind {
    Tidied,
    Settings,
    CustomLauncher,
    Unconfirmed,
    Restarted { mods: bool, fps: bool },
}

// Reads a mods notice into its kind, game id and message, or none when there is nothing to tell.
pub fn mods_notice(p: &Value) -> Option<(ModsNoticeKind, String, String)> {
    let message = p.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
    let flag = |name: &str| p.get(name).and_then(Value::as_bool).unwrap_or(false);
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some("customLauncher") => ModsNoticeKind::CustomLauncher,
        Some("unconfirmed") => ModsNoticeKind::Unconfirmed,
        Some("restarted") => ModsNoticeKind::Restarted { mods: flag("mods"), fps: flag("fps") },
        Some("settings") if !message.is_empty() => ModsNoticeKind::Settings,
        _ if !message.is_empty() => ModsNoticeKind::Tidied,
        _ => return None,
    };
    Some((kind, id_of(p), message))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameUpdateVersions {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
}

// Reads the current and latest versions from an update reply or event.
pub fn update_versions(r: &Value) -> GameUpdateVersions {
    let version = |name: &str| r.get(name).and_then(Value::as_str).map(str::to_string);
    GameUpdateVersions { current_version: version("currentVersion"), latest_version: version("latestVersion") }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameUpdate {
    pub available: bool,
    pub versions: GameUpdateVersions,
}

// Reads an update check into whether one is available and its versions, or an error.
pub fn game_update(reply: &Reply) -> Result<GameUpdate, String> {
    if reply.failed() || reply.value().is_null() {
        return Err(reply.error_or("ipc.updateServerNoAnswer"));
    }
    let available = reply.value().get("updateAvailable").is_some_and(truthy);
    Ok(GameUpdate { available, versions: update_versions(reply.value()) })
}

// Checks the game for an update, forcing a fresh check when asked, and hands the result back.
pub fn check_game_update(
    cx: &mut Cx<'_>,
    id: GameId,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<GameUpdate, String>) + 'static,
) {
    rpc::call(cx, "check-for-updates", vec![json!(id.as_str()), json!(force)], move |cx, screens, reply| {
        then(cx, screens, game_update(&reply));
    });
}

// Reads an update available event into the game id and versions, or none without an id.
pub fn update_available(p: &Value) -> Option<(String, GameUpdateVersions)> {
    let id = p.get("gameId").filter(|id| truthy(id))?;
    Some((id.as_str().map_or_else(|| id.to_string(), str::to_string), update_versions(p)))
}

// ------------ Download Queue ------------
// The queue's jobs, pausing, resuming, prioritising or cancelling one, and a job failure told once: by the queue when
// the job reached it, else by the call's own reply.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct QueueJob {
    pub id: String,
    pub game_id: String,
    pub kind: String,
    pub base_kind: Option<String>,
    pub phase: String,
    pub total: f64,
    pub downloaded: f64,
    pub percent: f64,
    pub speed: f64,
    pub network_speed: f64,
    pub disk_speed: f64,
    pub eta_secs: f64,
    pub paused: bool,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub message: Option<String>,
    pub warning: bool,
    pub parked: bool,
    pub waiting_network: bool,
    pub held_for_game: bool,
    pub checking: bool,
    pub freed_bytes: f64,
    pub freed_files: f64,
}

impl QueueJob {
    // Returns the job's base kind, or its own kind when it has none.
    pub fn base_kind_or_kind(&self) -> &str {
        self.base_kind.as_deref().filter(|kind| !kind.is_empty()).unwrap_or(&self.kind)
    }
}

// Reads the queue's jobs from a queue state reply or event, skipping malformed ones.
pub fn queue_state(p: &Value) -> Vec<QueueJob> {
    let jobs = p.get("jobs").and_then(Value::as_array).into_iter().flatten();
    jobs.filter(|job| job.is_object()).map(parse).collect()
}

// Reads the download queue's jobs, giving an empty list when the read fails.
pub fn download_state(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<QueueJob>) + 'static) {
    rpc::read(cx, "get-download-queue-state", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| queue_state(reply.value())).unwrap_or_default());
    });
}

// Puts the jobs in the queue store and runs the callbacks of watched jobs that just appeared.
pub fn apply_queue_jobs(cx: &mut Cx<'_>, screens: &mut Screens, jobs: Vec<QueueJob>) {
    let set = cx.stores.queue.set_jobs(jobs);
    if set.changed {
        cx.stores.changed.insert(Changed::QUEUE);
    }
    for on_queued in set.queued {
        on_queued(cx, screens);
    }
}

pub const ENDED_PHASES: [&str; 4] = ["done", "cancelled", "deferred", "error"];

pub const STARTS_DOWNLOAD: &[&str] = &["install", "update"];

// Watches the queue for a job of the given kinds for the game, so its failure is told once.
pub fn watch_queued_job(
    stores: &mut Stores,
    game_id: &str,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
) -> WatchId {
    stores.queue.watch(game_id, kinds, on_queued)
}

// Tells a job's failure, only logging it when the queue already reported the job.
pub fn report_job_failure(stores: &mut Stores, label: &str, game_id: &str, detail: Option<&str>, queued: bool) {
    if queued {
        log::warn!("[action] {label}: {}", detail.unwrap_or("(no detail)"));
    } else {
        surface_failure(stores, Some(label), label, detail, Some(job_failure_key(game_id)));
    }
}

struct QueuedJob {
    game_id: String,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
}

// Starts a queued job and reports its failure unless the queue took it or it was cancelled.
fn queued_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    job: QueuedJob,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    let watch = watch_queued_job(cx.stores, &job.game_id, job.kinds, job.on_queued);
    let game_id = job.game_id;
    rpc::call(cx, channel, args, move |cx, screens, reply| {
        let taken = cx.stores.queue.stop(watch);
        if reply.failed() && !reply.cancelled() {
            report_job_failure(cx.stores, label, &game_id, reply.error().as_deref(), taken);
        }
        then(cx, screens, reply);
    });
}

// Describes an install or update job the queue should watch for the game.
fn download_job(game_id: &str, on_queued: Option<OnQueued>) -> QueuedJob {
    QueuedJob { game_id: game_id.to_string(), kinds: STARTS_DOWNLOAD, on_queued }
}

// Queues the game's download into its default folder.
pub fn download_enqueue(cx: &mut Cx<'_>, id: GameId, on_queued: Option<OnQueued>) {
    let args = vec![json!({ "gameId": id.as_str(), "versionType": "default" })];
    let job = download_job(id.as_str(), on_queued);
    queued_action(cx, "actions.failed.download", "start-download", job, args, |_, _, _| {});
}

// Sends the repair or download command matching the job's kind, reporting a failure.
fn job_call(cx: &mut Cx<'_>, label: &'static str, job: &QueueJob, repair: &'static str, download: &'static str) {
    let (channel, arg) = if job.kind == "repair" { (repair, &job.game_id) } else { (download, &job.id) };
    rpc::action(cx, Some(label), channel, vec![json!(arg)], |_, _, _| {});
}

// Pauses the job, whether a repair or a download.
pub fn pause_job(cx: &mut Cx<'_>, job: &QueueJob) {
    job_call(cx, "actions.failed.pause", job, "pause-repair", "pause-download");
}

// Resumes the job, whether a repair or a download.
pub fn resume_job(cx: &mut Cx<'_>, job: &QueueJob) {
    job_call(cx, "actions.failed.resume", job, "resume-repair", "resume-download");
}

// Lets the game's job keep running while the game is being played.
pub fn keep_going_while_playing(cx: &mut Cx<'_>, job: &QueueJob) {
    let args = vec![json!(job.game_id)];
    rpc::action(cx, Some("actions.failed.keepGoing"), "keep-going-while-playing", args, |_, _, _| {});
}

// Moves a download to the front and tells the player which job was put back.
pub fn prioritize_download(cx: &mut Cx<'_>, id: &str) {
    let label = Some("actions.failed.prioritizeDownload");
    rpc::action(cx, label, "prioritize-download", vec![json!(id)], |cx, _, reply| {
        if let Some(deferred) = reply.get::<String>("deferred").filter(|deferred| !deferred.is_empty()) {
            let notice = Notice::new(NotifType::Info, t("ipc.upNext"), deferred);
            cx.stores.notifications.push(notice, super::hooks::now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// Returns the cancel command for a job's kind, a download's by default.
pub fn cancel_channel(kind: &str) -> &'static str {
    match kind {
        "repair" => "cancel-repair",
        "cleanup" => "cancel-cleanup",
        "move" => "cancel-move",
        _ => "cancel-download",
    }
}

// Cancels the job with the command its kind needs.
pub fn download_cancel(cx: &mut Cx<'_>, id: &str, kind: &str) {
    rpc::action(cx, Some("actions.failed.cancel"), cancel_channel(kind), vec![json!(id)], |_, _, _| {});
}

// ------------ News and Maintenance ------------
// The news panel and game links, the active game, wiping launcher data, and game upkeep: repair, clean-up, move,
// uninstall.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct NewsEntry {
    pub content: String,
    pub time: String,
    pub jump_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct NewsSlide {
    pub url: Option<String>,
    pub jump_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsList {
    pub contents: Vec<NewsEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsGuidance {
    pub notice: Option<NewsList>,
    pub news: Option<NewsList>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsData {
    pub guidance: Option<NewsGuidance>,
    pub slideshow: Vec<NewsSlide>,
}

#[derive(Default)]
struct ActiveGame {
    wanted: Option<String>,
    sending: bool,
}

impl ActiveGame {
    // Records the wanted active game and returns it when no send is already running.
    fn want(&mut self, id: &str) -> Option<String> {
        self.wanted = Some(id.to_string());
        if self.sending {
            return None;
        }
        self.sending = true;
        self.wanted.clone()
    }

    // Returns the newer wanted game after a send, or none once the backend has caught up.
    fn sent(&mut self, sent: &str) -> Option<String> {
        match &self.wanted {
            Some(wanted) if wanted != sent => Some(wanted.clone()),
            _ => {
                self.sending = false;
                None
            }
        }
    }
}

// Tells the backend which game is active, sending only the latest choice after a running send.
pub fn apply_active_game(cx: &mut Cx<'_>, id: GameId) {
    if let Some(first) = cx.ui.slot::<ActiveGame>().want(id.as_str()) {
        send_active_game(cx, first);
    }
}

// Sends the active game and follows up with any game chosen while it was sending.
fn send_active_game(cx: &mut Cx<'_>, id: String) {
    let args = vec![json!(id)];
    rpc::action(cx, Some("actions.failed.switchGame"), "set-active-game", args, move |cx, _, _| {
        if let Some(next) = cx.ui.slot::<ActiveGame>().sent(&id) {
            send_active_game(cx, next);
        }
    });
}

// Reads the game's news panel data, handing the caller none when the read fails.
pub fn get_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    rpc::read(cx, "get-news-data", vec![json!(id.as_str())], move |cx, screens, outer| {
        then(cx, screens, outer.map(|outer| parse(&outer.value()["data"])));
    });
}

// Reads the game's last saved news panel data, or none when nothing is saved.
pub fn get_saved_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!({ "saved": true })];
    rpc::read(cx, "get-news-data", args, move |cx, screens, outer| {
        let data = outer.map(Reply::into_value).and_then(|outer| outer.get("data").filter(|d| !d.is_null()).cloned());
        then(cx, screens, data.map(|data| parse(&data)));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Social {
    pub platform: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CommunityTool {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameLinks {
    pub socials: Vec<Social>,
    pub community_tools: Vec<CommunityTool>,
}

// Reads every game's social and community tool links, empty when the read fails.
pub fn get_game_links(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<String, GameLinks>) + 'static,
) {
    rpc::read(cx, "get-game-links", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(&reply.value()["links"])).unwrap_or_default());
    });
}

// Sends a command, reporting a failure, and tells the caller whether it worked.
fn ok_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    rpc::action(cx, Some(label), channel, args, move |cx, screens, reply| then(cx, screens, reply.ok()));
}

// Opens the launcher's logs folder.
pub fn open_logs_folder(cx: &mut Cx<'_>) {
    ok_action(cx, "actions.failed.openLogsFolder", "open-logs-folder", vec![], |_, _, _| {});
}

// Wipes the launcher's own data and tells the caller whether it worked.
pub fn wipe_launcher_data(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_action(cx, "actions.failed.wipeLauncherData", "wipe-launcher-data", vec![], then);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairMode {
    Quick,
    Full,
}

#[derive(Default)]
struct RepairModes(HashMap<GameId, RepairMode>);

// Returns whether the game's last repair this session was quick or full, if any.
pub fn last_repair_mode(cx: &mut Cx<'_>, id: GameId) -> Option<RepairMode> {
    cx.ui.slot::<RepairModes>().0.get(&id).copied()
}

// Starts a quick or full repair of the game and remembers which one was chosen.
pub fn repair_game(
    cx: &mut Cx<'_>,
    id: GameId,
    quick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    cx.ui.slot::<RepairModes>().0.insert(id, if quick { RepairMode::Quick } else { RepairMode::Full });
    let channel = if quick { "start-quick-repair" } else { "start-repair" };
    ok_action(cx, "actions.failed.repair", channel, vec![json!(id.as_str())], then);
}

// Queues a clean-up of files that do not belong to the game.
pub fn clean_game_files(cx: &mut Cx<'_>, id: GameId) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["cleanup"], on_queued: None };
    queued_action(cx, "actions.failed.cleanGameFiles", "clean-game-files", job, vec![json!(id.as_str())], |_, _, _| {});
}

// Queues moving the game to another folder.
pub fn move_game(cx: &mut Cx<'_>, id: GameId) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["move"], on_queued: None };
    queued_action(cx, "actions.failed.moveGame", "move-game-location", job, vec![json!(id.as_str())], |_, _, _| {});
}

// Queues uninstalling the game and tells the caller whether it was accepted.
pub fn uninstall_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["uninstall"], on_queued: None };
    let args = vec![json!(id.as_str())];
    queued_action(cx, "actions.failed.uninstall", "uninstall-game", job, args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Opens the folder an uninstall left behind for the game.
pub fn open_leftover_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openFolder", "open-leftover-folder", vec![json!(id.as_str())], |_, _, _| {});
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskSpace {
    pub free: f64,
    pub total: f64,
    pub path: Option<String>,
}

// Reads a disk space reply, treating missing or invalid sizes as zero.
pub fn disk_space(r: &Value) -> DiskSpace {
    let bytes = |name: &str| r.get(name).and_then(Value::as_f64).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(0.0);
    DiskSpace {
        free: bytes("free"),
        total: bytes("total"),
        path: r.get("path").and_then(Value::as_str).map(str::to_string),
    }
}

// Reads the free and total space of the drive holding a path, or none when the read fails.
pub fn get_disk_space(
    cx: &mut Cx<'_>,
    path: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DiskSpace>) + 'static,
) {
    rpc::read(cx, "get-disk-space", vec![json!(path)], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| disk_space(reply.value())));
    });
}

// ------------ Install Flow ------------
// Everything the install dialog needs: disk space, default paths, size preview, content packs, starting or resuming a
// download, and finding a game that is already installed.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModsStorage {
    pub bytes: f64,
    pub installed: f64,
    pub enabled: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShadersStorage {
    pub bytes: f64,
    pub cache_bytes: f64,
    pub windows_bytes: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct MediaStorage {
    pub bytes: f64,
    pub screenshots: f64,
    pub clips: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameStorage {
    pub game_path: String,
    pub game_bytes: f64,
    pub mods: Option<ModsStorage>,
    pub shaders: Option<ShadersStorage>,
    pub media: MediaStorage,
    pub drive: String,
    pub free: Option<f64>,
    pub total: Option<f64>,
    pub unknown_files: Option<f64>,
    pub unknown_bytes: Option<f64>,
}

// Reads how much space the game, its mods, shaders and captures take, or none on failure.
pub fn get_game_storage(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameStorage>) + 'static,
) {
    rpc::read(cx, "get-game-storage", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct InstallPathHealth {
    pub path: String,
    pub too_deep: bool,
    pub not_writable: bool,
    pub missing: bool,
    pub message: String,
}

// Reads an install folder check, falling back to a healthy empty one when missing.
pub fn install_path_health(raw: Option<&Value>) -> InstallPathHealth {
    raw.map(parse).unwrap_or_default()
}

// Checks whether the game's install folder is too deep, missing or not writable.
pub fn get_install_path_health(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallPathHealth) + 'static,
) {
    rpc::read(cx, "get-install-path-health", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, install_path_health(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct DefaultInstallPath {
    pub path: String,
    pub max_root_length: f64,
    pub folder_name: Option<String>,
}

// Reads the suggested install folder, or none when the reply has no path.
pub fn default_install_path(r: &Value) -> Option<DefaultInstallPath> {
    let path = r.get("path").and_then(Value::as_str).filter(|path| !path.is_empty())?;
    Some(DefaultInstallPath {
        path: path.to_string(),
        max_root_length: r.get("maxRootLength").and_then(Value::as_f64).unwrap_or(0.0),
        folder_name: r.get("folderName").and_then(Value::as_str).map(str::to_string),
    })
}

// Reads the suggested install folder for the game, or none when there is none.
pub fn get_default_install_path(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DefaultInstallPath>) + 'static,
) {
    rpc::read(cx, "get-default-install-path", vec![json!({ "gameId": id.as_str() })], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| default_install_path(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct InstallPreviewPart {
    pub key: String,
    pub label: String,
    pub bytes: f64,
    pub files: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct InstallPreview {
    pub game_id: String,
    pub version: Option<String>,
    pub download_bytes: Option<f64>,
    pub install_bytes: Option<f64>,
    pub required_bytes: Option<f64>,
    pub file_count: Option<f64>,
    pub approximate: bool,
    pub parts: Vec<InstallPreviewPart>,
    pub not_supported: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallPreviewResult {
    pub preview: Option<InstallPreview>,
    pub error: Option<String>,
}

// Reads an install size preview, filling in the game id, or the error when it failed.
pub fn install_preview(id: GameId, reply: &Reply) -> InstallPreviewResult {
    if reply.failed() || reply.value().is_null() {
        if let Some(error) = reply.error() {
            log::warn!("[read] get-install-preview failed: {error}");
        }
        return InstallPreviewResult { preview: None, error: reply.error() };
    }
    let mut preview: InstallPreview = parse(reply.value());
    if preview.game_id.is_empty() {
        preview.game_id = id.as_str().to_string();
    }
    InstallPreviewResult { preview: Some(preview), error: None }
}

// Asks the server for the game's download and install sizes and hands the result back.
pub fn get_install_preview(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallPreviewResult) + 'static,
) {
    rpc::call(cx, "get-install-preview", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, install_preview(id, &reply));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContentPack {
    pub tag: String,
    pub language: Option<String>,
    pub bytes: f64,
    pub files: f64,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentPackList {
    pub supported: bool,
    pub packs: Vec<ContentPack>,
    pub error: bool,
}

// Reads the game's content packs, telling a failed read from a game without packs.
pub fn content_packs(raw: Option<&Value>) -> ContentPackList {
    let Some(raw) = raw else {
        return ContentPackList { supported: true, packs: Vec::new(), error: true };
    };
    if !raw.get("supported").is_some_and(truthy) {
        return ContentPackList { supported: false, packs: Vec::new(), error: false };
    }
    let packs = raw.get("packs").filter(|packs| packs.is_array()).map(parse).unwrap_or_default();
    ContentPackList { supported: true, packs, error: false }
}

// Reads the game's optional content packs and which are selected.
pub fn get_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ContentPackList) + 'static,
) {
    rpc::read(cx, "get-content-packs", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, content_packs(reply.as_ref().map(Reply::value)));
    });
}

// Saves the content packs chosen for the game and tells the caller whether it was saved.
pub fn set_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    tags: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(format!("games.{}.contentTags", id.as_str())), json!(tags)];
    rpc::action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
        then(cx, screens, !reply.failed());
    });
}

// Opens a folder picker for the install folder and hands back the path, or none when cancelled.
pub fn select_install_directory(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    rpc::read(cx, "select-install-directory", vec![], move |cx, screens, reply| {
        let picked = reply.filter(|reply| reply.get::<bool>("canceled") != Some(true));
        then(cx, screens, picked.and_then(|reply| reply.get::<String>("path")).filter(|path| !path.is_empty()));
    });
}

// Queues the game's install into the chosen folder.
pub fn start_download(cx: &mut Cx<'_>, install_path: &str, id: GameId, on_queued: Option<OnQueued>) {
    let args = vec![json!({ "installPath": install_path, "versionType": "default", "gameId": id.as_str() })];
    let job = download_job(id.as_str(), on_queued);
    queued_action(cx, "actions.failed.install", "start-download", job, args, |_, _, _| {});
}

// Queues an install that was started but not finished again, into its saved folder.
pub fn resume_install(cx: &mut Cx<'_>, id: GameId, pending: &PendingInstall) {
    let wire = json!({ "installPath": pending.path, "versionType": pending.version_type, "gameId": id.as_str() });
    let job = download_job(id.as_str(), None);
    queued_action(cx, "actions.failed.resumeInstall", "start-download", job, vec![wire], |_, _, _| {});
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocateResult {
    pub ok: bool,
    pub path: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
}

// Reads a locate reply into the found path, or why nothing was found.
pub fn located(reply: &Reply) -> LocateResult {
    match reply.get::<String>("path").filter(|path| reply.ok() && !path.is_empty()) {
        Some(path) => LocateResult { ok: true, path: Some(path), ..LocateResult::default() },
        None => LocateResult { ok: false, path: None, error: reply.error(), cancelled: reply.cancelled() },
    }
}

// Runs a locate command for the game and hands the result to the caller.
fn locate(
    cx: &mut Cx<'_>,
    channel: &'static str,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    rpc::call(cx, channel, vec![json!(id.as_str())], move |cx, screens, reply| then(cx, screens, located(&reply)));
}

// Lets the player browse to an existing install of the game.
pub fn locate_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    locate(cx, "browse-game-path", id, then);
}

// Looks for the game in its usual install folder without asking the player.
pub fn detect_default_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    locate(cx, "detect-default-game-path", id, then);
}

// Opens the game's install folder.
pub fn open_game_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openGameFolder", "open-game-folder", vec![json!(id.as_str())], |_, _, _| {});
}

// Opens the game's screenshots folder.
pub fn open_screenshot_folder(cx: &mut Cx<'_>, id: GameId) {
    let args = vec![json!(id.as_str())];
    ok_action(cx, "actions.failed.openScreenshotsFolder", "open-screenshot-folder", args, |_, _, _| {});
}

// ------------ Tests ------------
// The game list and its quality-switch rule, running games, update checks, queue jobs, a failed queued job told once,
// the active game's coalescing, and the install readers' defaults.

#[cfg(test)]
mod tests;
