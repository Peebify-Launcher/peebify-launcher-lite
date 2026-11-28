// ------------ Download Jobs ------------
// Rules for download queue jobs: whether one is still active, can be paused or cancelled, what to call it on screen,
// how to retry or cancel it, and how far along its stages it is.

use std::rc::Rc;

use super::i18n::{t, tv, Arg};
use super::ipc_games::{
    clean_game_files, download_cancel, download_enqueue, last_repair_mode, repair_game, resume_install, QueueJob,
    RepairMode, ENDED_PHASES,
};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game_meta, supports_quick_repair, GameId};
use crate::views::store::modal_store::{self, Confirm};

// ------------ Job Helpers ------------
// Is a job still active, can it be paused or cancelled, what to call it on screen, and how to retry it after a
// failure.

// Tells whether a queue job has not yet reached an ended phase.
pub fn is_active_job(job: &QueueJob) -> bool {
    !ENDED_PHASES.contains(&job.phase.as_str())
}

// Returns the string key for a job's working phase, or nothing for a phase without one.
fn phase_key(phase: &str) -> Option<&'static str> {
    match phase {
        "verifying" => Some("stages.phase.verifying"),
        "scanning" => Some("stages.phase.checking"),
        "downloading" => Some("stages.phase.downloading"),
        "patching" => Some("stages.phase.patching"),
        "extracting" => Some("stages.phase.extracting"),
        "finalizing" | "installing" | "validating" | "moving" => Some("stages.phase.finalizing"),
        "repairing" => Some("stages.phase.repairing"),
        _ => None,
    }
}

// Returns the phase text a job shows, with waiting, paused and held states ahead of its phase.
pub fn phase_label(job: &QueueJob) -> String {
    if job.parked {
        return t("stages.phase.waiting");
    }
    if job.paused {
        return t("stages.phase.paused");
    }
    if job.waiting_network {
        return t("stages.phase.waitingNetwork");
    }
    if job.held_for_game {
        return t("stages.phase.heldForGame");
    }
    if job.checking {
        return t("stages.phase.checking");
    }
    match job.phase.as_str() {
        "queued" => return t("stages.phase.queued"),
        "done" => return t("stages.phase.done"),
        "cancelled" => return t("stages.phase.cancelled"),
        "deferred" => return t("stages.phase.deferred"),
        "error" => return t("stages.phase.error"),
        _ => {}
    }
    match job.kind.as_str() {
        "move" if job.phase == "moving" => t("stages.phase.removingOldCopy"),
        "move" => t("stages.phase.transferring"),
        "uninstall" => t("stages.phase.removing"),
        "cleanup" => t("stages.phase.cleaningUp"),
        "verify" => t("stages.phase.verifying"),
        "repair" => match phase_key(&job.phase) {
            None | Some("stages.phase.downloading") => t("stages.phase.verifying"),
            Some(key) => t(key),
        },
        _ => phase_key(&job.phase).map_or_else(|| job.phase.clone(), t),
    }
}

// Tells whether a job kind downloads game files, meaning an install or an update.
fn is_download_kind(kind: &str) -> bool {
    kind == "install" || kind == "update"
}

// Tells whether a phase is past the point where a job can still pause, like extracting.
fn is_unpausable_phase(phase: &str) -> bool {
    phase == "extracting" || phase == "finalizing"
}

// Tells whether a download or repair job can pause now, never while extracting, finalizing or parked.
pub fn can_pause_job(job: &QueueJob) -> bool {
    (is_download_kind(&job.kind) || job.kind == "repair") && !is_unpausable_phase(&job.phase) && !job.parked
}

// Tells whether a job can be cancelled, which a move can no longer be once it removes the old copy.
pub fn can_cancel_job(job: &QueueJob) -> bool {
    is_download_kind(&job.kind)
        || job.kind == "repair"
        || job.kind == "cleanup"
        || (job.kind == "move" && job.phase != "moving")
}

// Tells whether an install or update is downloading right now and not paused.
pub fn is_job_downloading(job: &QueueJob) -> bool {
    is_download_kind(&job.kind) && job.phase == "downloading" && !job.paused
}

// Tells whether a job is in its patching phase.
pub fn is_patching(job: &QueueJob) -> bool {
    job.phase == "patching"
}

// Returns a copy of the job with its kind replaced.
pub fn with_kind(job: &QueueJob, kind: &str) -> QueueJob {
    QueueJob { kind: kind.to_string(), ..job.clone() }
}

// Returns the job the queue is working on, skipping queued, parked and ended ones.
pub fn current_job(jobs: &[QueueJob]) -> Option<&QueueJob> {
    jobs.iter().find(|job| is_active_job(job) && job.phase != "queued" && !job.parked)
}

// Tells whether starting a download or repair now would pause the job currently running.
pub fn start_now_pauses(current: Option<&QueueJob>, kind: Option<&str>) -> bool {
    match (current, kind) {
        (Some(current), Some(kind)) => {
            (is_download_kind(kind) || kind == "repair") && !is_unpausable_phase(&current.phase)
        }
        _ => false,
    }
}

// Tells whether a failed job of this kind offers a retry.
pub fn can_retry_kind(kind: &str) -> bool {
    is_download_kind(kind) || kind == "repair" || kind == "cleanup"
}

// Retries a failed job, repairing in its last mode, cleaning up, updating or resuming the install.
pub fn retry_job(cx: &mut Cx<'_>, game_id: &str, kind: &str) {
    let Ok(id) = game_id.parse::<GameId>() else {
        return;
    };
    if kind == "repair" {
        let quick =
            last_repair_mode(cx, id).map_or_else(|| supports_quick_repair(id), |mode| mode == RepairMode::Quick);
        repair_game(cx, id, quick, |_, _, _| {});
        return;
    }
    if kind == "cleanup" {
        clean_game_files(cx, id);
        return;
    }
    if !is_download_kind(kind) {
        return;
    }
    if cx.stores.games.installed.contains(&id) {
        download_enqueue(cx, id, None);
        return;
    }
    if let Some(pending) = cx.stores.games.pending_installs.get(&id).cloned() {
        resume_install(cx, id, &pending);
        return;
    }
    modal_store::open_install(cx, id);
}

// ------------ Job Stages ------------
// A patched update's download, patching and remaining download arrive as one Download stage percent.
// While the update patches, that Download stage is named Patch on screen.

pub struct JobStage {
    pub id: &'static str,
    label: &'static str,
    pub weight: f64,
}

impl JobStage {
    // Returns the stage's name in the current language.
    pub fn label(&self) -> String {
        t(self.label)
    }
}

// Builds a job stage from its id, label key and share of the overall percent.
const fn stage(id: &'static str, label: &'static str, weight: f64) -> JobStage {
    JobStage { id, label, weight }
}

static DOWNLOAD_STAGES: [JobStage; 3] = [
    stage("check", "stages.check", 18.0),
    stage("download", "common.download", 58.0),
    stage("finalize", "stages.finalize", 24.0),
];

static REPAIR_STAGES: [JobStage; 3] = [
    stage("scan", "stages.scan", 16.0),
    stage("verify", "stages.verify", 46.0),
    stage("replace", "stages.replace", 38.0),
];

static MOVE_STAGES: [JobStage; 1] = [stage("transfer", "stages.transfer", 100.0)];

static CLEANUP_STAGES: [JobStage; 1] = [stage("cleanup", "stages.cleanup", 100.0)];

static REMOVE_STAGES: [JobStage; 1] = [stage("remove", "common.remove", 100.0)];

// Returns the stages a job of this kind goes through, the download stages by default.
pub fn stages_for(kind: &str) -> &'static [JobStage] {
    match kind {
        "repair" => &REPAIR_STAGES,
        "move" => &MOVE_STAGES,
        "cleanup" => &CLEANUP_STAGES,
        "uninstall" => &REMOVE_STAGES,
        _ => &DOWNLOAD_STAGES,
    }
}

// Returns the stage ids a phase can belong to, in the order to look for them.
fn phase_stages(phase: &str) -> &'static [&'static str] {
    match phase {
        "scanning" => &["check", "verify"],
        "downloading" | "patching" => &["download", "transfer"],
        "repairing" => &["replace", "finalize"],
        "verifying" | "validating" => &["verify", "finalize"],
        "extracting" | "installing" => &["finalize", "replace"],
        "finalizing" => &["finalize"],
        "moving" => &["transfer", "finalize"],
        _ => &[],
    }
}

const PREPARING_STAGES: [&str; 3] = ["check", "download", "transfer"];

// Returns the index of a job's current stage, minus one while queued and the count once done.
pub fn stage_index_for(job: &QueueJob, stages: &[JobStage]) -> isize {
    match job.phase.as_str() {
        "queued" => return -1,
        "done" => return stages.len() as isize,
        _ => {}
    }
    let preparing = job.phase == "downloading" && job.total <= 0.0 && job.percent <= 0.0;
    let candidates: &[&str] = if preparing { &PREPARING_STAGES } else { phase_stages(&job.phase) };
    candidates.iter().find_map(|id| stages.iter().position(|stage| stage.id == *id)).map_or(0, |index| index as isize)
}

// Returns a stage's name for a job, calling the download stage Patch while it patches.
pub fn stage_label(job: &QueueJob, stage: &JobStage) -> String {
    match stage.id {
        "download" if is_patching(job) => t("stages.patch"),
        _ => stage.label(),
    }
}

// Returns the job's percent within its current stage, held between 0 and 100.
pub fn stage_percent(job: &QueueJob) -> f64 {
    job.percent.clamp(0.0, 100.0)
}

// Returns how far along all its weighted stages a job is, as a percent.
pub fn overall_percent(job: &QueueJob, kind: &str) -> f64 {
    let stages = stages_for(kind);
    let index = stage_index_for(job, stages);
    if index < 0 {
        return 0.0;
    }
    let total: f64 = stages.iter().map(|stage| stage.weight).sum();
    if total <= 0.0 {
        return 0.0;
    }
    let index = index as usize;
    if index >= stages.len() {
        return 100.0;
    }
    let done: f64 = stages[..index].iter().map(|stage| stage.weight).sum();
    (done + stages[index].weight * stage_percent(job) / 100.0) / total * 100.0
}

// ------------ Cancel Job ------------
// Cancels a download or other queue job. Installs ask first, because cancelling throws away the files downloaded so
// far.

// Cancels a queue job, asking first for an install since that throws away its downloaded files.
pub fn request_cancel_job(cx: &mut Cx<'_>, job: &QueueJob) {
    let kind = job.base_kind_or_kind().to_string();
    if kind != "install" {
        download_cancel(cx, &job.id, &kind);
        return;
    }
    let (id, game) = (job.id.clone(), game_meta(Some(&job.game_id)).name);
    let confirm = Confirm {
        title: tv("actions.cancelInstall.title", &[("game", Arg::Text(game))]),
        message: t("actions.cancelInstall.message"),
        confirm_label: Some(t("actions.cancelInstall.confirm")),
        cancel_label: Some(Some(t("actions.cancelInstall.keep"))),
        danger: true,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| download_cancel(cx, &id, &kind)),
    };
    modal_store::open_confirm(cx.stores, confirm);
}

// ------------ Tests ------------
// A job's stages, phase labels and overall percent.

#[cfg(test)]
mod tests {
    use super::*;

    fn stage_job(kind: &str, phase: &str, percent: f64, total: f64) -> QueueJob {
        QueueJob {
            id: "j".to_string(),
            game_id: "g".to_string(),
            kind: kind.to_string(),
            phase: phase.to_string(),
            total,
            percent,
            ..QueueJob::default()
        }
    }

    fn job(change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let mut job = stage_job("install", "downloading", 40.0, 1000.0);
        job.downloaded = 400.0;
        change(&mut job);
        job
    }

    fn index_of(kind: &str, phase: &str) -> isize {
        stage_index_for(&stage_job(kind, phase, 0.0, 0.0), stages_for(kind))
    }

    #[test]
    fn a_cleanup_is_one_cancellable_stage_that_can_be_retried() {
        let cleaning = stage_job("cleanup", "finalizing", 0.0, 0.0);
        assert_eq!(phase_label(&cleaning), t("stages.phase.cleaningUp"));
        assert_eq!(stages_for("cleanup").iter().map(|stage| stage.id).collect::<Vec<_>>(), ["cleanup"]);
        assert_eq!((index_of("cleanup", "downloading"), index_of("cleanup", "finalizing")), (0, 0));
        assert_eq!(overall_percent(&stage_job("cleanup", "done", 100.0, 0.0), "cleanup"), 100.0);
        assert!(can_cancel_job(&cleaning) && !can_pause_job(&cleaning) && can_retry_kind("cleanup"));
        assert_eq!(phase_label(&stage_job("verify", "verifying", 0.0, 0.0)), t("stages.phase.verifying"));
    }

    #[test]
    fn says_a_job_held_for_a_running_game_is_paused_while_you_play() {
        assert_eq!(phase_label(&job(|j| j.held_for_game = true)), "Paused while you play");
        assert_eq!(
            phase_label(&job(|j| {
                j.held_for_game = true;
                j.paused = true;
            })),
            "Paused"
        );
    }

    #[test]
    fn keeps_a_repair_that_is_still_fetching_on_the_scan_stage() {
        assert_eq!(index_of("repair", "downloading"), 0);
        assert_eq!(index_of("repair", "validating"), 1);
        assert_eq!(index_of("repair", "verifying"), 1);
        assert_eq!(index_of("repair", "repairing"), 2);
    }

    #[test]
    fn maps_install_and_move_phases_to_their_own_stages() {
        assert_eq!(index_of("install", "scanning"), 0);
        assert_eq!(stage_index_for(&stage_job("install", "downloading", 0.0, 1024.0), stages_for("install")), 1);
        assert_eq!(index_of("install", "validating"), 2);
        assert_eq!(index_of("install", "extracting"), 2);
        assert_eq!(index_of("update", "finalizing"), 2);
        assert_eq!(phase_label(&stage_job("update", "finalizing", 0.0, 0.0)), "Finalizing");
        assert!(!can_pause_job(&stage_job("update", "finalizing", 0.0, 0.0)));
        assert_eq!(index_of("move", "downloading"), 0);
        assert_eq!(index_of("move", "moving"), 0);
    }

    #[test]
    fn handles_queued_and_done() {
        assert_eq!(index_of("repair", "queued"), -1);
        assert_eq!(index_of("repair", "done"), 3);
    }

    #[test]
    fn shows_a_downloads_check_as_its_own_stage_before_download() {
        let stages = stages_for("update");
        assert_eq!(stages.iter().map(|stage| stage.id).collect::<Vec<_>>(), ["check", "download", "finalize"]);
        assert_eq!(index_of("update", "scanning"), 0);
        assert_eq!(index_of("update", "downloading"), 0);
        assert_eq!(stage_index_for(&stage_job("update", "downloading", 0.0, 1024.0), stages), 1);
        assert_eq!(index_of("repair", "scanning"), 1);
        assert_eq!(index_of("cleanup", "scanning"), 0);
    }

    #[test]
    fn never_moves_a_repair_backwards_from_fetching_to_validating() {
        let fetching = overall_percent(&stage_job("repair", "downloading", 100.0, 0.0), "repair");
        let validating = overall_percent(&stage_job("repair", "validating", 0.0, 0.0), "repair");
        assert!(fetching <= validating);
    }

    #[test]
    fn starts_a_repairs_replace_stage_where_its_file_check_ended() {
        let checked = overall_percent(&stage_job("repair", "verifying", 100.0, 0.0), "repair");
        let replacing = overall_percent(&stage_job("repair", "repairing", 0.0, 0.0), "repair");
        assert!((replacing - checked).abs() < 1e-9);
        assert!(replacing < 100.0);
    }

    #[test]
    fn shows_patching_on_the_download_stage_and_lets_it_pause() {
        let patching = stage_job("update", "patching", 50.0, 2048.0);
        assert_eq!(phase_label(&patching), "Patching");
        assert_eq!(index_of("update", "patching"), 1);
        assert!(can_pause_job(&patching) && can_cancel_job(&patching));
        assert!(is_patching(&patching) && !is_job_downloading(&patching));
    }

    #[test]
    fn names_the_download_stage_patch_while_it_patches_and_says_when_it_checks() {
        let stages = stages_for("update");
        let label = |phase: &str, index: usize| stage_label(&stage_job("update", phase, 25.0, 2048.0), &stages[index]);
        assert_eq!((label("patching", 1), label("downloading", 1)), ("Patch".to_string(), t("common.download")));
        assert_eq!((label("patching", 0), label("patching", 2)), (t("stages.check"), t("stages.finalize")));
        let checking = QueueJob { checking: true, ..stage_job("update", "downloading", 20.0, 2048.0) };
        assert_eq!(phase_label(&checking), "Checking");
        assert_eq!(stage_index_for(&checking, stages), 1, "the check of a fetched round stays on the download stage");
        assert_eq!(phase_label(&QueueJob { paused: true, ..checking }), "Paused");
    }

    #[test]
    fn maps_the_engines_one_download_stage_percent_across_the_patch_rounds() {
        let rounds = [
            ("scanning", 100.0, 4096.0),
            ("downloading", 0.0, 1024.0),
            ("downloading", 25.0, 1024.0),
            ("downloading", 25.0, 1024.0),
            ("patching", 25.0, 2048.0),
            ("patching", 60.0, 2048.0),
            ("downloading", 60.0, 0.0),
            ("downloading", 80.0, 512.0),
            ("downloading", 100.0, 512.0),
            ("verifying", 30.0, 512.0),
            ("finalizing", 60.0, 0.0),
        ];
        let mut last = 0.0;
        for (phase, percent, total) in rounds {
            let job = stage_job("update", phase, percent, total);
            let now = overall_percent(&job, "update");
            assert!(now >= last, "{phase} {percent}: {now} after {last}");
            assert!(now < 100.0);
            last = now;
        }
        let patching = stage_job("update", "patching", 45.0, 2048.0);
        assert_eq!(stage_percent(&patching), 45.0);
        let downloading = stage_job("update", "downloading", 45.0, 2048.0);
        assert!((overall_percent(&patching, "update") - overall_percent(&downloading, "update")).abs() < 1e-9);
        assert_eq!(overall_percent(&stage_job("update", "done", 100.0, 0.0), "update"), 100.0);
    }

    #[test]
    fn restarts_a_refetch_after_a_failed_verify_on_the_download_stage() {
        let verified = overall_percent(&stage_job("update", "verifying", 30.0, 4096.0), "update");
        let refetch = overall_percent(&stage_job("update", "downloading", 0.0, 4096.0), "update");
        assert!(refetch < verified);
        assert_eq!(index_of("update", "downloading"), 0);
        assert_eq!(stage_index_for(&stage_job("update", "downloading", 0.0, 4096.0), stages_for("update")), 1);
    }

    #[test]
    fn counts_a_downloads_check_and_carries_on_from_it_into_the_download() {
        let checking = overall_percent(&stage_job("update", "scanning", 50.0, 1024.0), "update");
        let checked = overall_percent(&stage_job("update", "scanning", 100.0, 1024.0), "update");
        let started = overall_percent(&stage_job("update", "downloading", 0.0, 1024.0), "update");
        assert!(checking > 0.0);
        assert!((checked - started).abs() < 1e-9);
        assert!(started < 100.0);
        assert_eq!(stage_percent(&stage_job("update", "scanning", 90.0, 1024.0)), 90.0);
    }
}
