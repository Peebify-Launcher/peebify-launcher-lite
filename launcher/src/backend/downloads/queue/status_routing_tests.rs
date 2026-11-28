// ------------ Queue Tests ------------
// Covers how status updates are routed and how the queue picks the next job.

use super::*;
use super::board::{closing_update, done_message, merge_pending, resolve, source_of, Board};

fn live(running: Option<u64>, kind: Option<&str>) -> Live {
    Live {
        running,
        kind: kind.map(str::to_string),
    }
}

fn board() -> Board {
    Board {
        jobs: Vec::new(),
        emitted: Vec::new(),
        ended: Vec::new(),
    }
}

fn send(
    board: &mut Board,
    source: &str,
    update: impl Into<Update>,
    payload: Value,
    live: &Live,
) -> Option<Job> {
    board
        .apply("wuwa", source, &update.into(), &payload, live)
        .map(|(job, _)| job)
}

fn fresh(source: &str, update: impl Into<Update>, live_kind: Option<&str>) -> Job {
    resolve(None, "wuwa", source, &update.into(), &json!({}), live_kind)
}

#[test]
fn phases_use_the_names_the_ui_reads() {
    let names: Vec<&str> = [
        Phase::Queued,
        Phase::Downloading,
        Phase::Scanning,
        Phase::Verifying,
        Phase::Patching,
        Phase::Repairing,
        Phase::Extracting,
        Phase::Finalizing,
        Phase::Moving,
        Phase::Done,
        Phase::Cancelled,
        Phase::Deferred,
        Phase::Error,
    ]
    .into_iter()
    .map(Phase::as_str)
    .collect();
    assert_eq!(
        names,
        [
            "queued",
            "downloading",
            "scanning",
            "verifying",
            "patching",
            "repairing",
            "extracting",
            "finalizing",
            "moving",
            "done",
            "cancelled",
            "deferred",
            "error"
        ]
    );
    assert!(Phase::Done.is_terminal() && Phase::Cancelled.is_terminal());
    assert!(Phase::Error.is_terminal() && !Phase::Queued.is_terminal());
    assert!(Phase::Deferred.is_terminal() && !Phase::Moving.is_terminal());
}

#[test]
fn a_failure_word_in_the_status_never_ends_the_job() {
    let mut b = board();
    let running = live(Some(3), Some("update"));
    send(
        &mut b,
        "download-progress",
        Phase::Downloading,
        json!({ "status": "Downloading Patch 1.2" }),
        &running,
    );
    let job = send(
        &mut b,
        "download-progress",
        Phase::Scanning,
        json!({ "status": "Patch download failed, switching to a full download..." }),
        &running,
    )
    .expect("event accepted");
    assert_eq!(job.phase, Phase::Scanning);
    assert_eq!((job.kind.as_str(), job.base.as_str()), ("update", "update"));
    assert!(job.error.is_none());
    assert_eq!(b.jobs.len(), 1, "the job stays on the board");

    let job = send(
        &mut b,
        "download-progress",
        Phase::Downloading,
        json!({ "status": "Error correction failed, cancelled and completed" }),
        &running,
    )
    .expect("event accepted");
    assert_eq!(job.phase, Phase::Downloading);
    assert_eq!(job.base, "update");
}

#[test]
fn a_cancelled_cleanup_ends_as_cancelled_under_its_own_kind() {
    let mut b = board();
    let running = live(Some(4), Some("cleanup"));
    let finalizing = send(
        &mut b,
        "download-progress",
        Phase::Finalizing,
        json!({ "status": super::super::engine::status::CLEANING_UP }),
        &running,
    )
    .expect("event accepted");
    assert_eq!((finalizing.kind.as_str(), finalizing.base.as_str()), ("cleanup", "cleanup"));
    let (job, snaps) = b
        .apply(
            "wuwa",
            "download-progress",
            &Phase::Cancelled.into(),
            &json!({ "status": "Cancelled", "error": "Clean-up aborted" }),
            &running,
        )
        .expect("event accepted");
    assert_eq!(job.phase, Phase::Cancelled);
    assert!(job.error.is_none());
    assert_eq!(snaps[0]["jobs"][0]["phase"], json!("cancelled"));
    assert_eq!(snaps[0]["jobs"][0]["kind"], json!("cleanup"));
    assert_eq!(snaps[1]["jobs"], json!([]));
    assert_eq!(outcome_of(&json!({ "success": false, "cancelled": true })), "cancelled");
}

#[test]
fn a_repair_scan_shows_as_verifying() {
    let mut b = board();
    let job = send(
        &mut b,
        "repair-progress",
        super::super::engine::SCAN_PHASE,
        json!({ "status": super::super::engine::status::VALIDATING }),
        &live(Some(5), Some("repair")),
    )
    .expect("event accepted");
    assert_eq!(job.phase.as_str(), "verifying");
    assert_eq!((job.kind.as_str(), job.base.as_str()), ("repair", "repair"));
}

#[test]
fn a_paused_job_keeps_its_stage_and_a_resume_goes_on_in_it() {
    let mut b = board();
    let running = live(Some(6), Some("update"));
    send(
        &mut b,
        "download-progress",
        Phase::Scanning,
        json!({ "status": "Checking existing files..." }),
        &running,
    );
    let paused = send(
        &mut b,
        "download-progress",
        Update::new(Phase::Downloading).paused(true),
        json!({ "status": "Paused" }),
        &running,
    )
    .expect("event accepted");
    assert_eq!((paused.phase, paused.paused), (Phase::Scanning, true));
    let resumed = send(
        &mut b,
        "download-progress",
        Update::new(Phase::Downloading).resumed(),
        json!({ "status": "Downloading..." }),
        &running,
    )
    .expect("event accepted");
    assert_eq!((resumed.phase, resumed.paused), (Phase::Scanning, false));
    let next = send(
        &mut b,
        "download-progress",
        Phase::Downloading,
        json!({}),
        &running,
    )
    .expect("event accepted");
    assert_eq!(next.phase, Phase::Downloading);

    let mut r = board();
    let repair = live(Some(7), Some("repair"));
    send(&mut r, "repair-progress", Phase::Verifying, json!({}), &repair);
    let resumed = send(
        &mut r,
        "repair-progress",
        Update::new(Phase::Repairing).resumed(),
        json!({}),
        &repair,
    )
    .expect("event accepted");
    assert_eq!(resumed.phase, Phase::Verifying);
}

#[test]
fn a_pause_keeps_the_activity_kind_and_a_new_job_takes_the_phase_sent() {
    let verifying = fresh(
        "download-progress",
        Update::new(Phase::Verifying).kind("verify"),
        Some("install"),
    );
    let paused = resolve(
        Some(&verifying),
        "wuwa",
        "download-progress",
        &Update::new(Phase::Downloading).paused(true),
        &json!({}),
        Some("install"),
    );
    assert_eq!(
        (paused.phase, paused.kind.as_str(), paused.base.as_str()),
        (Phase::Verifying, "verify", "install")
    );
    let queued = fresh("download-progress", Phase::Queued, Some("install"));
    let first = resolve(
        Some(&queued),
        "wuwa",
        "download-progress",
        &Update::new(Phase::Downloading).paused(true),
        &json!({}),
        Some("install"),
    );
    assert_eq!((first.phase, first.paused), (Phase::Downloading, true));
    let ended = resolve(
        Some(&paused),
        "wuwa",
        "download-progress",
        &Update::new(Phase::Cancelled).paused(true),
        &json!({}),
        Some("install"),
    );
    assert_eq!((ended.phase, ended.paused), (Phase::Cancelled, false));
}

#[test]
fn a_lost_connection_flags_the_job_without_changing_its_phase() {
    let job = fresh(
        "download-progress",
        Update::new(Phase::Downloading).waiting_network(true),
        None,
    );
    assert!(job.waiting_network);
    assert_eq!(job.phase, Phase::Downloading);
    let job = fresh(
        "repair-progress",
        Update::new(Phase::Repairing).waiting_network(true),
        None,
    );
    assert!(job.waiting_network);
    assert!(
        !fresh(
            "download-progress",
            Update::new(Phase::Downloading)
                .waiting_network(true)
                .paused(true),
            None
        )
        .waiting_network
    );
    assert!(
        !fresh(
            "download-progress",
            Update::new(Phase::Error).waiting_network(true),
            None
        )
        .waiting_network
    );
    assert!(!fresh("download-progress", Phase::Downloading, None).waiting_network);
}

#[test]
fn only_a_finished_job_carries_its_message() {
    let payload = json!({ "message": "  Cleared 2 leftover update folders.  " });
    assert_eq!(
        done_message(&payload, Phase::Done).as_deref(),
        Some("Cleared 2 leftover update folders.")
    );
    assert_eq!(done_message(&payload, Phase::Repairing), None);
    assert_eq!(done_message(&payload, Phase::Error), None);
    assert_eq!(done_message(&json!({ "message": " " }), Phase::Done), None);
    assert_eq!(done_message(&json!({}), Phase::Done), None);
}

#[test]
fn only_a_finished_job_carries_a_warning() {
    let done = fresh("move-progress", Update::new(Phase::Done).warning(true), None);
    assert!(done.warning);
    assert_eq!(done.kind, "move");
    assert!(!fresh("move-progress", Phase::Done, None).warning);
    assert!(
        !fresh(
            "move-progress",
            Update::new(Phase::Downloading).warning(true),
            None
        )
        .warning
    );
}

#[test]
fn a_failed_job_carries_its_error() {
    let job = resolve(
        None,
        "wuwa",
        "download-progress",
        &Phase::Error.into(),
        &json!({ "error": "Disk full." }),
        None,
    );
    assert_eq!(job.error.as_deref(), Some("Disk full."));
    assert_eq!(
        fresh("download-progress", Phase::Error, None).error.as_deref(),
        Some("Operation failed")
    );
    assert!(fresh("download-progress", Phase::Cancelled, None)
        .error
        .is_none());
}

#[test]
fn a_failed_job_carries_its_error_code_next_to_the_text() {
    let payload = json!({ "error": "Update first.", "errorCode": "repairNeedsUpdate" });
    let failed = resolve(None, "wuwa", "repair-progress", &Phase::Error.into(), &payload, None);
    assert_eq!(failed.error.as_deref(), Some("Update first."));
    assert_eq!(failed.error_code.as_deref(), Some("repairNeedsUpdate"));
    let snapshot = failed.to_json();
    assert_eq!(snapshot["errorCode"], json!("repairNeedsUpdate"));
    assert_eq!(snapshot["error"], json!("Update first."));
    let running = resolve(None, "wuwa", "repair-progress", &Phase::Repairing.into(), &payload, None);
    assert!(running.error_code.is_none());
    let plain = resolve(None, "wuwa", "repair-progress", &Phase::Error.into(), &json!({ "error": "Disk full.", "errorCode": null }), None);
    assert_eq!(plain.to_json()["errorCode"], Value::Null);
}

#[test]
fn the_base_kind_comes_from_the_queue_and_outlasts_a_verify_stage() {
    let checking = fresh("download-progress", Phase::Scanning, Some("update"));
    assert_eq!(
        (checking.kind.as_str(), checking.base.as_str()),
        ("update", "update")
    );
    let verifying = resolve(
        Some(&checking),
        "wuwa",
        "download-progress",
        &Update::new(Phase::Verifying).kind("verify"),
        &json!({}),
        Some("update"),
    );
    assert_eq!(
        (verifying.kind.as_str(), verifying.base.as_str()),
        ("verify", "update")
    );
    let snapshot = verifying.to_json();
    assert_eq!(snapshot["kind"], json!("verify"));
    assert_eq!(snapshot["baseKind"], json!("update"));
    let done = resolve(
        Some(&verifying),
        "wuwa",
        "download-progress",
        &Phase::Done.into(),
        &json!({}),
        None,
    );
    assert_eq!((done.kind.as_str(), done.base.as_str()), ("update", "update"));

    let verify = fresh(
        "download-progress",
        Update::new(Phase::Verifying).kind("verify"),
        Some("verify"),
    );
    assert_eq!((verify.kind.as_str(), verify.base.as_str()), ("verify", "verify"));
    let queued = fresh(
        "download-progress",
        Update::new(Phase::Queued).kind("update"),
        None,
    );
    assert_eq!(queued.base, "update");
    let unknown = fresh("download-progress", Phase::Downloading, None);
    assert_eq!((unknown.kind.as_str(), unknown.base.as_str()), ("install", "install"));
    let repair = fresh(
        "repair-progress",
        Update::new(Phase::Repairing).kind("verify"),
        Some("update"),
    );
    assert_eq!((repair.kind.as_str(), repair.base.as_str()), ("repair", "repair"));
}

#[test]
fn late_worker_events_cannot_bring_back_an_ended_job() {
    let mut b = board();
    let running = live(Some(7), Some("verify"));
    assert!(send(&mut b, "download-progress", Phase::Verifying, json!({}), &running).is_some());
    assert!(send(&mut b, "download-progress", Phase::Cancelled, json!({}), &running).is_some());
    assert!(b.jobs.is_empty());

    assert!(send(&mut b, "download-progress", Phase::Verifying, json!({}), &running).is_none());
    assert!(send(
        &mut b,
        "download-progress",
        Phase::Verifying,
        json!({}),
        &live(None, None)
    )
    .is_none());
    assert!(b.jobs.is_empty(), "no ghost job is left behind");

    assert!(send(
        &mut b,
        "uninstall-progress",
        Phase::Downloading,
        json!({}),
        &live(None, None)
    )
    .is_some());
    let outside = live(None, None);
    assert!(send(&mut b, "uninstall-progress", Phase::Done, json!({}), &outside).is_some());

    assert!(send(
        &mut b,
        "download-progress",
        Phase::Downloading,
        json!({}),
        &live(Some(8), Some("update"))
    )
    .is_some());
    assert!(b.ended.is_empty());
    assert_eq!(b.jobs[0].base, "update");
}

#[test]
fn a_job_that_ends_without_a_final_event_is_closed() {
    let mut b = board();
    merge_pending(&mut b.jobs, &[("wuwa".to_string(), "cleanup".to_string())], &[]);
    let meta = JobMeta {
        id: 9,
        game_id: "wuwa".to_string(),
        op_type: "cleanup".to_string(),
        kind: "cleanup".to_string(),
        was_paused: false,
    };
    assert!(b.needs_closing("wuwa", 9));
    let (update, payload) = closing_update(
        &meta,
        &json!({ "success": false, "error": "No install manifest found." }),
    );
    assert_eq!(update.phase(), Phase::Error);
    let (job, _) = b
        .apply(
            "wuwa",
            source_of(&meta.op_type),
            &update,
            &payload,
            &live(Some(9), Some("cleanup")),
        )
        .expect("event accepted");
    assert_eq!(job.error.as_deref(), Some("No install manifest found."));
    assert_eq!(job.kind, "cleanup");
    assert!(b.jobs.is_empty());
    assert!(!b.needs_closing("wuwa", 9));

    merge_pending(&mut b.jobs, &[("wuwa".to_string(), "update".to_string())], &[]);
    assert!(!b.needs_closing("wuwa", 9));

    let ok = closing_update(&meta, &json!({ "success": true })).0;
    assert_eq!(ok.phase(), Phase::Done);
    let stopped = closing_update(&meta, &json!({ "success": false, "cancelled": true })).0;
    assert_eq!(stopped.phase(), Phase::Cancelled);
    let deferred = json!({ "success": false, "deferredBusy": "A game is running." });
    assert_eq!(closing_update(&meta, &deferred).0.phase(), Phase::Deferred);
    assert_eq!(source_of("repair"), "repair-progress");
    assert_eq!(source_of("move"), "move-progress");
    assert_eq!(source_of("download"), "download-progress");
}

fn meta(id: u64, game_id: &str, op_type: &str) -> JobMeta {
    JobMeta {
        id,
        game_id: game_id.to_string(),
        op_type: op_type.to_string(),
        kind: op_type.to_string(),
        was_paused: false,
    }
}

fn pending(id: u64, game_id: &str, op_type: &str) -> PendingJob {
    PendingJob {
        meta: meta(id, game_id, op_type),
        run: Box::pin(async { Value::Null }),
        tx: oneshot::channel().0,
    }
}

fn state(pending: Vec<PendingJob>, parked: Vec<JobMeta>) -> QueueState {
    QueueState {
        seq: 0,
        current: None,
        pending,
        parked,
    }
}

#[test]
fn a_parked_job_resumes_before_fresh_pending_jobs() {
    let s = state(vec![pending(2, "zzz", "download")], vec![meta(1, "wuwa", "download")]);
    assert!(matches!(s.pick_next(false), Pick::Resume(0)));
    assert!(matches!(s.pick_next(true), Pick::Fresh(0)));
}

#[test]
fn a_pending_job_never_runs_beside_its_own_parked_download() {
    let s = state(
        vec![pending(2, "wuwa", "move"), pending(3, "zzz", "download")],
        vec![meta(1, "genshin", "download"), meta(4, "wuwa", "download")],
    );
    assert!(matches!(s.pick_next(true), Pick::Resume(1)));
    assert!(matches!(s.pick_next(false), Pick::Resume(1)));
    let free = state(
        vec![pending(3, "zzz", "download"), pending(2, "wuwa", "move")],
        vec![meta(4, "wuwa", "download")],
    );
    assert!(matches!(free.pick_next(true), Pick::Fresh(0)));
    assert!(matches!(free.pick_next(false), Pick::Resume(0)));
}

#[test]
fn the_job_parked_last_resumes_first() {
    let s = state(
        Vec::new(),
        vec![meta(1, "a", "download"), meta(2, "b", "download")],
    );
    assert!(matches!(s.pick_next(false), Pick::Resume(1)));
}

#[test]
fn only_the_job_that_was_paused_is_parked() {
    let mut s = state(Vec::new(), Vec::new());
    s.current = Some(meta(5, "b", "download"));
    assert!(!s.park(4, false));
    assert_eq!(s.current.as_ref().map(|m| m.id), Some(5));
    assert!(s.parked.is_empty());
    assert!(s.park(5, true));
    assert!(s.current.is_none());
    assert!(s.parked[0].was_paused);
    assert!(!s.park(5, false), "nothing is current any more");
}

#[test]
fn a_deferred_update_ends_as_deferred_not_cancelled() {
    let mut b = board();
    merge_pending(&mut b.jobs, &[("wuwa".to_string(), "update".to_string())], &[]);
    let (job, snaps) = b
        .apply(
            "wuwa",
            "download-progress",
            &Phase::Deferred.into(),
            &json!({ "status": "Deferred", "percentage": 0 }),
            &live(Some(10), Some("update")),
        )
        .expect("event accepted");
    assert_eq!(job.phase, Phase::Deferred);
    assert!(job.error.is_none());
    assert_eq!(snaps[0]["jobs"][0]["phase"], json!("deferred"));
    assert_eq!(snaps[1]["jobs"], json!([]));
}

#[test]
fn an_empty_queue_is_idle_and_pending_runs_in_order() {
    assert!(matches!(state(Vec::new(), Vec::new()).pick_next(false), Pick::Idle));
    let s = state(vec![pending(1, "a", "download"), pending(2, "b", "cleanup")], Vec::new());
    assert!(matches!(s.pick_next(false), Pick::Fresh(0)));
}

#[test]
fn launch_blockers_are_the_games_own_file_changing_ops() {
    let mut s = state(
        vec![pending(2, "zzz", "cleanup"), pending(3, "wuwa", "move")],
        vec![meta(1, "genshin", "download")],
    );
    s.current = Some(meta(4, "hsr", "repair"));
    assert_eq!(s.launch_blocker("genshin"), Some("download"));
    assert_eq!(s.launch_blocker("wuwa"), Some("move"));
    assert_eq!(s.launch_blocker("hsr"), Some("repair"));
    assert_eq!(s.launch_blocker("zzz"), None);
    assert_eq!(s.launch_blocker("bd2"), None);
}

#[test]
fn download_checks_count_current_pending_and_parked() {
    let mut s = state(vec![pending(2, "zzz", "download")], vec![meta(1, "wuwa", "download")]);
    s.current = Some(meta(3, "genshin", "cleanup"));
    assert!(s.download_in_flight("wuwa"));
    assert!(!s.download_in_flight("zzz"));
    assert!(s.has_download_for("zzz"));
    assert!(!s.has_download_for("genshin"));
    s.current = Some(meta(5, "genshin", "download"));
    assert!(s.download_in_flight("genshin"));
}

fn job(phase: Phase, downloaded: f64) -> Job {
    Job {
        game_id: "wuwa".to_string(),
        kind: "update".to_string(),
        base: "update".to_string(),
        phase,
        total: 10.0 * GIB,
        downloaded,
        percent: 0.0,
        speed: 0.0,
        network_speed: 0.0,
        disk_speed: 0.0,
        eta_secs: 0.0,
        paused: false,
        error: None,
        error_code: None,
        message: None,
        warning: false,
        parked: false,
        waiting_network: false,
        held_for_game: false,
        checking: false,
        cleaned: [0.0; 4],
    }
}

#[test]
fn merged_snapshots_flag_parked_jobs_and_clear_the_flag_once_they_leave() {
    let mut jobs = vec![job(Phase::Downloading, 0.0)];
    merge_pending(
        &mut jobs,
        &[("zzz".to_string(), "install".to_string())],
        &["wuwa".to_string()],
    );
    assert_eq!(jobs.len(), 2);
    assert!(jobs[0].parked);
    assert_eq!(jobs[1].phase, Phase::Queued);
    assert!(!jobs[1].parked);
    assert_eq!(jobs[0].to_json()["parked"], json!(true));
    merge_pending(&mut jobs, &[], &[]);
    assert!(!jobs[0].parked);
    assert_eq!(jobs.len(), 2);
}

#[test]
fn throughput_logs_on_the_heartbeat_and_on_flips_only() {
    let t0 = Instant::now();
    let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
    assert!(t
        .observe(&job(Phase::Downloading, 100.0 * MIB), false, false, t0 + Duration::from_secs(30))
        .is_none());
    let (rate, elapsed) = t
        .observe(&job(Phase::Downloading, 600.0 * MIB), false, false, t0 + Duration::from_secs(60))
        .unwrap();
    assert_eq!(elapsed, Duration::from_secs(60));
    assert!((rate - 10.0).abs() < 1e-9);
    assert!(t
        .observe(&job(Phase::Downloading, 650.0 * MIB), false, true, t0 + Duration::from_secs(65))
        .is_some());
    assert!(t
        .observe(&job(Phase::Downloading, 700.0 * MIB), true, true, t0 + Duration::from_secs(70))
        .is_some());
}

#[test]
fn throughput_restarts_its_window_on_a_phase_change_and_counts_download_bytes_only() {
    let t0 = Instant::now();
    let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
    t.observe(&job(Phase::Downloading, 300.0 * MIB), false, false, t0 + Duration::from_secs(30));
    assert!(t
        .observe(&job(Phase::Verifying, 0.0), false, false, t0 + Duration::from_secs(40))
        .is_none());
    assert_eq!(t.since, t0 + Duration::from_secs(40));
    t.observe(&job(Phase::Verifying, 900.0 * MIB), false, false, t0 + Duration::from_secs(50));
    assert!((t.moved - 300.0 * MIB).abs() < 1e-6);
    assert_eq!(t.active, Duration::from_secs(40));
}

#[test]
fn throughput_logs_a_sharp_drop() {
    let t0 = Instant::now();
    let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
    t.observe(&job(Phase::Downloading, 6000.0 * MIB), false, false, t0 + Duration::from_secs(60))
        .expect("heartbeat line");
    let (rate, _) = t
        .observe(&job(Phase::Downloading, 6005.0 * MIB), false, false, t0 + Duration::from_secs(72))
        .expect("drop line");
    assert!(rate < 10.0);
}

#[test]
fn job_outcomes_read_the_result_fields() {
    assert_eq!(outcome_of(&json!({ "success": true })), "completed");
    assert_eq!(outcome_of(&json!({ "success": false, "cancelled": true })), "cancelled");
    assert_eq!(
        outcome_of(&json!({ "success": false, "error": "Disk full." })),
        "failed (Disk full)"
    );
    assert_eq!(outcome_of(&Value::Null), "finished");
    assert_eq!(
        outcome_of(&json!({ "success": false, "deferredBusy": "A game is running." })),
        "deferred"
    );
    assert_eq!(format_elapsed(Duration::from_secs(1384)), "23m04s");
    assert_eq!(format_elapsed(Duration::from_secs(3725)), "1h02m05s");
}
