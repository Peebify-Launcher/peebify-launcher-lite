// ------------ Games Bridge Tests ------------
// Running games, the game list's quality-switch rule, update checks, queue jobs, a failed queued job told once
// whether the queue or the reply hears of it first, the active game's coalescing, and the install readers.

use super::*;
use crate::views::store::notifications_store::Notification;

fn reply(value: Value) -> Reply {
    Reply::new(value)
}

fn job(game_id: &str, kind: &str, phase: &str, error: Option<&str>) -> QueueJob {
    QueueJob {
        id: game_id.to_string(),
        game_id: game_id.to_string(),
        kind: kind.to_string(),
        base_kind: Some(kind.to_string()),
        phase: phase.to_string(),
        error: error.map(str::to_string),
        ..QueueJob::default()
    }
}

fn errors(stores: &Stores) -> Vec<&Notification> {
    stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).collect()
}

fn queue_notice(stores: &mut Stores, game_id: &str, error: &str) {
    let notice = Notice::new(NotifType::Error, "Genshin Impact update failed".to_string(), error.to_string())
        .key(Some(job_failure_key(game_id)));
    stores.notifications.push(notice, super::super::hooks::now_ms());
}

// ------------ Running Games ------------

#[test]
fn lists_running_games_when_the_backend_sends_running_ids() {
    let r = reply(json!({ "success": true, "running": true, "gameId": "wuwa", "runningIds": ["wuwa", "zzz"] }));
    let ids = [GameId::Genshin, GameId::Wuwa, GameId::Zzz];
    assert_eq!(running_ids(Some(&r), &ids), Some(vec![GameId::Wuwa, GameId::Zzz]));
}

#[test]
fn reports_no_answer_when_the_reply_has_no_running_ids() {
    let r = reply(json!({ "success": true, "running": false }));
    assert_eq!(running_ids(Some(&r), &[GameId::Genshin, GameId::Zzz]), None);
    assert_eq!(running_ids(None, &[GameId::Zzz]), None);
}

// ------------ Game List ------------

#[test]
fn a_quality_switch_counts_only_while_the_chosen_quality_is_unset_or_its_target() {
    let cfg: Map<String, Value> = [
        ("games.wuwa.gamePath", json!("D:/Games/WuWa")),
        ("games.wuwa.qualitySwitch", json!("uhd")),
        ("games.zzz.qualitySwitch", json!("uhd")),
        ("games.zzz.resourceQuality", json!("hd")),
        ("games.hsr.qualitySwitch", json!("sd")),
        ("games.hsr.resourceQuality", json!("sd")),
        ("games.genshin.pendingInstall", json!({ "path": "E:/Genshin" })),
        ("games.nte.pendingInstall", json!({ "path": "" })),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    let games = game_infos(&cfg);
    assert_eq!(games.len(), GameId::ALL.len());
    let of = |id: GameId| games.iter().find(|info| info.id == id).unwrap();
    assert!(of(GameId::Wuwa).installed && !of(GameId::Zzz).installed);
    assert_eq!(of(GameId::Wuwa).quality_switch, Some(ResourceQuality::Uhd));
    assert_eq!(of(GameId::Zzz).quality_switch, None);
    assert_eq!(of(GameId::Hsr).quality_switch, Some(ResourceQuality::Sd));
    let pending = PendingInstall { path: "E:/Genshin".to_string(), version_type: "default".to_string() };
    assert_eq!(of(GameId::Genshin).pending_install, Some(pending));
    assert_eq!(of(GameId::Nte).pending_install, None);
    assert_eq!(list_keys().len(), 4 * GameId::ALL.len());
}

// ------------ Updates And Events ------------

#[test]
fn an_update_check_reads_its_versions_or_its_error() {
    let found = game_update(&reply(
        json!({ "success": true, "updateAvailable": true, "currentVersion": "1.0", "latestVersion": 2 }),
    ));
    let versions = GameUpdateVersions { current_version: Some("1.0".to_string()), latest_version: None };
    assert_eq!(found, Ok(GameUpdate { available: true, versions }));
    assert_eq!(game_update(&reply(json!({ "success": false, "error": "Offline." }))), Err("Offline.".to_string()));
    assert_eq!(game_update(&reply(Value::Null)), Err(t("ipc.updateServerNoAnswer")));
    assert_eq!(game_update(&reply(json!({ "updateAvailable": 0 }))).map(|u| u.available), Ok(false));
}

#[test]
fn game_events_take_their_defaults() {
    assert_eq!(game_started(&json!({ "gameId": "wuwa", "pid": 4 })), "wuwa");
    assert_eq!(game_stopped(&Value::Null), "");
    assert_eq!(game_launch_failed(&json!({ "gameId": "zzz" })), ("zzz".to_string(), String::new()));
    assert_eq!(update_available(&json!({ "currentVersion": "1" })), None);
    assert_eq!(update_available(&json!({ "gameId": "zzz" })).map(|(id, _)| id).as_deref(), Some("zzz"));
    assert_eq!(mods_notice(&json!({ "kind": "settings" })), None);
    assert_eq!(
        mods_notice(&json!({ "kind": "settings", "message": "m" })),
        Some((ModsNoticeKind::Settings, String::new(), "m".to_string()))
    );
    assert_eq!(
        mods_notice(&json!({ "kind": "x", "message": "m" })).map(|(kind, ..)| kind),
        Some(ModsNoticeKind::Tidied)
    );
    assert_eq!(
        mods_notice(&json!({ "gameId": "wuwa", "kind": "customLauncher" })).map(|(kind, id, _)| (kind, id)),
        Some((ModsNoticeKind::CustomLauncher, "wuwa".to_string()))
    );
    assert_eq!(
        mods_notice(&json!({ "gameId": "genshin", "kind": "restarted", "fps": true })).map(|(kind, ..)| kind),
        Some(ModsNoticeKind::Restarted { mods: false, fps: true })
    );
    assert_eq!(mods_notice(&json!({ "kind": "unconfirmed" })).map(|(kind, ..)| kind), Some(ModsNoticeKind::Unconfirmed));
    assert_eq!(mods_load_failed(&json!({ "gameId": "wuwa", "error": "e" })).1, "e");
}

// ------------ Queue ------------

#[test]
fn queue_jobs_read_their_fields_and_skip_what_is_not_a_job() {
    let jobs = queue_state(
        &json!({ "jobs": [{ "id": "j1", "gameId": "wuwa", "kind": "update", "phase": "downloading", "etaSecs": 9, "error": null }, 4] }),
    );
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].eta_secs, jobs[0].base_kind_or_kind()), (9.0, "update"));
    assert!(queue_state(&json!({ "jobs": "none" })).is_empty());
    assert!(queue_state(&Value::Null).is_empty());
    let based = QueueJob { base_kind: Some("install".to_string()), ..job("zzz", "update", "queued", None) };
    assert_eq!(based.base_kind_or_kind(), "install");
}

#[test]
fn the_cancel_channel_follows_the_jobs_kind() {
    assert_eq!(cancel_channel("repair"), "cancel-repair");
    assert_eq!(cancel_channel("cleanup"), "cancel-cleanup");
    assert_eq!(cancel_channel("move"), "cancel-move");
    assert_eq!(cancel_channel("install"), "cancel-download");
    assert_eq!(cancel_channel("update"), "cancel-download");
    assert!(ENDED_PHASES.contains(&"deferred") && STARTS_DOWNLOAD == ["install", "update"]);
}

// ------------ A Failed Queued Job ------------

#[test]
fn is_told_once_by_the_queue_when_the_job_reached_the_queue() {
    let mut stores = Stores::default();
    stores.queue.set_jobs(Vec::new());
    let watch = watch_queued_job(&mut stores, "genshin", STARTS_DOWNLOAD, Some(Box::new(|_, _| {})));
    let mut queued = stores.queue.set_jobs(vec![job("genshin", "update", "queued", None)]).queued.len();
    queued += stores.queue.set_jobs(vec![job("genshin", "update", "downloading", None)]).queued.len();
    queued += stores.queue.set_jobs(vec![job("genshin", "update", "error", Some("Disk full."))]).queued.len();
    queue_notice(&mut stores, "genshin", "Disk full.");
    let taken = stores.queue.taken(watch);
    report_job_failure(&mut stores, "actions.failed.download", "genshin", Some("Download failed: Disk full."), taken);
    stores.queue.stop(watch);
    assert_eq!(queued, 1);
    assert_eq!(errors(&stores).len(), 1);
    assert_eq!(errors(&stores)[0].title, "Genshin Impact update failed");
}

#[test]
fn is_told_once_when_the_reply_arrives_before_the_queues_last_event() {
    let mut stores = Stores::default();
    report_job_failure(&mut stores, "actions.failed.moveGame", "genshin", Some("Move failed: Access denied."), false);
    queue_notice(&mut stores, "genshin", "Access denied.");
    assert_eq!(errors(&stores).len(), 1);
}

#[test]
fn is_told_by_the_reply_when_the_backend_refused_it_before_queueing() {
    let mut stores = Stores::default();
    let watch = watch_queued_job(&mut stores, "genshin", &["move"], Some(Box::new(|_, _| {})));
    let taken = stores.queue.stop(watch);
    report_job_failure(&mut stores, "actions.failed.moveGame", "genshin", Some("Close Genshin Impact first."), taken);
    assert!(!taken);
    assert_eq!(errors(&stores).len(), 1);
    assert_eq!(errors(&stores)[0].text, "Close Genshin Impact first.");
}

#[test]
fn does_not_take_a_job_of_that_kind_that_was_already_running_as_its_own() {
    let mut stores = Stores::default();
    stores.queue.set_jobs(vec![job("genshin", "move", "downloading", None)]);
    let watch = watch_queued_job(&mut stores, "genshin", &["move"], None);
    stores.queue.set_jobs(vec![job("genshin", "move", "downloading", None)]);
    stores.queue.set_jobs(vec![job("genshin", "move", "moving", None)]);
    assert!(!stores.queue.taken(watch));
    stores.queue.stop(watch);
}

#[test]
fn keeps_failures_of_different_games_apart() {
    let mut stores = Stores::default();
    report_job_failure(&mut stores, "actions.failed.download", "genshin", Some("Offline."), false);
    report_job_failure(&mut stores, "actions.failed.download", "hsr", Some("Server error."), false);
    assert_eq!(errors(&stores).len(), 2);
}

// ------------ Active Game ------------

#[test]
fn sends_only_the_latest_game_after_the_one_in_flight() {
    let mut active = ActiveGame::default();
    let mut sent = Vec::new();
    sent.extend(active.want("genshin"));
    sent.extend(active.want("wuwa"));
    sent.extend(active.want("zzz"));
    let next = active.sent("genshin");
    sent.extend(next.clone());
    assert_eq!(active.sent(&next.unwrap()), None);
    assert_eq!(sent, ["genshin", "zzz"]);
    assert_eq!(active.want("hsr").as_deref(), Some("hsr"));
}

// ------------ Install Readers ------------

#[test]
fn install_readers_take_the_web_defaults() {
    let storage: GameStorage = parse(&json!({ "gamePath": "D:/G", "gameBytes": 5, "mods": null }));
    assert_eq!((storage.game_path.as_str(), storage.mods, storage.free), ("D:/G", None, None));
    assert_eq!(storage.media, MediaStorage::default());
    let health = install_path_health(Some(&json!({ "tooDeep": true })));
    assert!(health.too_deep && !health.missing && health.path.is_empty());
    assert_eq!(install_path_health(None), InstallPathHealth::default());
    assert_eq!(default_install_path(&json!({ "path": "" })), None);
    let path = default_install_path(&json!({ "path": "D:/Games", "folderName": "WuWa" })).unwrap();
    assert_eq!((path.max_root_length, path.folder_name.as_deref()), (0.0, Some("WuWa")));
    assert_eq!(disk_space(&json!({ "free": 9, "total": null })), DiskSpace { free: 9.0, total: 0.0, path: None });
}

#[test]
fn content_packs_tell_a_failed_read_from_an_unsupported_game() {
    assert_eq!(content_packs(None), ContentPackList { supported: true, packs: Vec::new(), error: true });
    assert_eq!(
        content_packs(Some(&json!({ "packs": [] }))),
        ContentPackList { supported: false, packs: Vec::new(), error: false }
    );
    let listed =
        content_packs(Some(&json!({ "supported": true, "packs": [{ "tag": "ja", "bytes": 3, "selected": true }] })));
    assert_eq!((listed.packs.len(), listed.packs[0].selected, listed.error), (1, true, false));
}

#[test]
fn the_install_preview_keeps_its_game_and_an_error_drops_it() {
    let read = install_preview(
        GameId::Zzz,
        &reply(json!({ "success": true, "downloadBytes": 10, "parts": [{ "key": "base" }] })),
    );
    let preview = read.preview.unwrap();
    assert_eq!((preview.game_id.as_str(), preview.download_bytes, preview.install_bytes), ("zzz", Some(10.0), None));
    assert_eq!(preview.parts[0].key, "base");
    let failed = install_preview(GameId::Zzz, &reply(json!({ "success": false, "error": "Offline." })));
    assert_eq!(failed, InstallPreviewResult { preview: None, error: Some("Offline.".to_string()) });
}

#[test]
fn a_located_install_needs_success_and_a_path() {
    let found = located(&reply(json!({ "success": true, "path": "D:/G" })));
    assert_eq!((found.ok, found.path.as_deref()), (true, Some("D:/G")));
    let cancelled = located(&reply(json!({ "success": false, "cancelled": true })));
    assert_eq!((cancelled.ok, cancelled.cancelled, cancelled.error), (false, true, None));
    assert!(!located(&reply(json!({ "success": true }))).ok);
}

#[test]
fn news_reads_its_lists_and_slides() {
    let data: NewsData = parse(&json!({
        "guidance": { "news": { "contents": [{ "content": "Patch", "time": "03/15", "jumpUrl": "https://x" }] } },
        "slideshow": [{ "jumpUrl": "https://y" }],
    }));
    let news = data.guidance.and_then(|g| g.news).unwrap();
    assert_eq!(news.contents[0].jump_url, "https://x");
    assert_eq!(data.slideshow[0].url, None);
}
