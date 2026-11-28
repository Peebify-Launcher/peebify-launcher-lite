// ------------ App Notices ------------
// The notifications the launcher window pops for finished downloads and jobs, finished or failed shader compiles,
// and recorded shader sessions: which type, title and text each one has, and the button it offers.

use std::rc::Rc;

use super::format::fmt_bytes;
use super::hooks::now_ms;
use super::i18n::{has, t, tv, Arg};
use super::ipc_games::{download_enqueue, open_leftover_folder, QueueJob};
use super::ipc_shaders::{ShaderFinishedItem, ShaderJobKind, ShaderRecorded, ShaderRecordedStatus};
use super::shaders::{api_label, failure_key, fmt_count, FinishedNotice};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game, game_meta, GameId};
use crate::views::store::notifications_store::{job_failure_key, Notice, NotifType, Run};
use crate::views::store::ui_store::{self, View};
use crate::views::store::{Changed, Stores};

// Returns the text for a job kind's own string, or the general one when the kind has none.
fn kind_text(key: &str, fallback: &str, game: &str, kind: &str) -> String {
    let vars = [("game", Arg::Text(game.to_string())), ("kind", Arg::Text(kind.to_string()))];
    tv(if has(key) { key } else { fallback }, &vars)
}

// Returns a known game's name, or the words for the game when the id is unknown.
pub fn game_or_the_game(id: &str) -> String {
    id.parse::<GameId>().map_or_else(|()| t("app.theGame"), |id| game(id).name.to_string())
}

// Pushes a notification and marks the notification list as changed.
fn notify(stores: &mut Stores, notice: Notice) {
    stores.notifications.push(notice, now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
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
}

// Builds the notice for a finished or failed job, or nothing while the job still runs.
pub fn job_notice_of(job: &QueueJob, kind: &str) -> Option<JobNotice> {
    let name = game_meta(Some(&job.game_id)).name;
    let game = job.game_id.parse::<GameId>().ok();
    let message = job.message.clone().filter(|message| !message.is_empty());
    match job.phase.as_str() {
        "done" => {
            let leftovers = job.warning && (kind == "uninstall" || kind == "move");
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
                key: None,
                action: game.filter(|_| leftovers).map(JobAction::OpenFolder),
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
                key: Some(job_failure_key(&job.game_id)),
                action: Some(update.unwrap_or(JobAction::OpenDownloads)),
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
            Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| ui_store::set_view(cx, View::Downloads)),
        ),
    }
}

// Pushes the notice for a finished or failed job with its button, if the job has ended.
pub fn job_notice(stores: &mut Stores, job: &QueueJob, kind: &str) {
    let Some(made) = job_notice_of(job, kind) else {
        return;
    };
    let mut notice = Notice::new(made.kind, made.title, made.text).key(made.key);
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
        ShaderRecordedStatus::Busy => (NotifType::Info, said("app.shaderRecorded.busy")),
        ShaderRecordedStatus::Modded => (NotifType::Info, said("app.shaderRecorded.modded")),
        ShaderRecordedStatus::Missing => (NotifType::Warning, said("app.shaderRecorded.missing")),
        ShaderRecordedStatus::Unchecked => (NotifType::Warning, said("app.shaderRecorded.unchecked")),
        ShaderRecordedStatus::AntiCheat => (NotifType::Warning, said("app.shaderRecorded.antiCheat")),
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
        ShaderRecordedStatus::AntiCheat => tv("app.shaderRecorded.turnedOffTitle", &vars),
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

// ------------ Tests ------------
// The notifications pushed for finished and failed jobs, finished or failed shader compiles, and recorded sessions.

#[cfg(test)]
mod tests;
