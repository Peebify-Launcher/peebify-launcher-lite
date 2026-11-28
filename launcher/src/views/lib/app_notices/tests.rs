// ------------ App Notices Tests ------------
// The notifications pushed for finished and failed jobs, finished or failed shader compiles, and recorded sessions.

use super::*;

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

fn only(stores: &Stores) -> &crate::views::store::notifications_store::Notification {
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
    assert_eq!(note.key.as_deref(), Some(job_failure_key("wuwa").as_str()));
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
    assert_eq!(made.key, Some(job_failure_key("wuwa")));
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
        (ShaderRecordedStatus::Busy, NotifType::Info, "app.shaderRecorded.busy"),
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
}
