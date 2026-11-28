// ------------ Launcher Update Bridge ------------
// The launcher's own update as the backend reports it: the update (or rollback) it has downloaded and checked, its
// release page, checking again, installing it now or on its own, and the events that announce or withdraw it.

use serde_json::{json, Value};

use super::i18n::t;
use super::ipc::{str_or_null, vocab};
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};

// ------------ Update ------------
// What the backend has ready, and the answer to installing it: a missing reply is a failure with the fallback text,
// a refused one a failure with its own error.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub url: String,
    pub is_downgrade: Option<bool>,
    pub rollback_allowed: Option<bool>,
}

// Reads an announced launcher update into its version, release page and downgrade flags.
pub fn update_info(p: &Value) -> UpdateInfo {
    let text = |name: &str| p.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    UpdateInfo {
        version: text("version"),
        current_version: text("currentVersion"),
        url: text("url"),
        is_downgrade: p.get("isDowngrade").and_then(Value::as_bool),
        rollback_allowed: p.get("rollbackAllowed").and_then(Value::as_bool),
    }
}

// Reads an updater reply as success, or as its error, using the fallback text when none.
pub fn updater_result(reply: &Reply, fallback: &str) -> Result<(), String> {
    if reply.value().is_null() {
        return Err(t(fallback));
    }
    if reply.failed() {
        return Err(reply.error_or(fallback));
    }
    Ok(())
}

// Asks the backend to install the ready update and restart, logging a failure.
fn updater_call(
    cx: &mut Cx<'_>,
    label: &'static str,
    auto: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    rpc::call(cx, "restart-and-install-update", vec![json!({ "auto": auto })], move |cx, screens, reply| {
        if reply.failed() {
            log::warn!("[action] {label} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
        then(cx, screens, reply);
    });
}

// Installs the ready launcher update and restarts, handing back the error if it could not.
pub fn updater_install_and_restart(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    updater_call(cx, "Update restart", false, move |cx, screens, reply| {
        then(cx, screens, updater_result(&reply, "ipc.restartFailed"));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub enum AutoInstall {
    Started,
    Deferred { exhausted: bool },
    Failed(Option<String>),
}

// Reads an automatic install reply as started, put off for now, or failed.
pub fn auto_install_result(reply: &Reply) -> AutoInstall {
    if reply.value().is_null() {
        return AutoInstall::Failed(None);
    }
    if reply.get::<bool>("exhausted") == Some(true) {
        return AutoInstall::Deferred { exhausted: true };
    }
    if reply.failed() {
        return AutoInstall::Failed(reply.error());
    }
    if reply.get::<bool>("deferred") == Some(true) {
        AutoInstall::Deferred { exhausted: false }
    } else {
        AutoInstall::Started
    }
}

// Installs the ready update on its own, which the backend may put off until later.
pub fn updater_auto_install(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, AutoInstall) + 'static) {
    updater_call(cx, "Automatic update install", true, move |cx, screens, reply| {
        then(cx, screens, auto_install_result(&reply));
    });
}

vocab!(UpdatePhase {
    #[default]
    Idle = "idle",
    Ready = "ready",
    Error = "error",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateSnapshot {
    pub state: UpdatePhase,
    pub version: Option<String>,
    pub url: Option<String>,
    pub is_downgrade: bool,
    pub error: Option<String>,
    pub auto_exhausted: bool,
}

// Reads the launcher update state, or none when its phase is missing or unknown.
pub fn update_snapshot(raw: Option<&Value>) -> Option<UpdateSnapshot> {
    let r = raw?;
    let state = r.get("state")?.as_str()?.parse().ok()?;
    Some(UpdateSnapshot {
        state,
        version: str_or_null(&r["version"]),
        url: str_or_null(&r["url"]),
        is_downgrade: r.get("isDowngrade") == Some(&Value::Bool(true)),
        error: str_or_null(&r["error"]),
        auto_exhausted: r.get("autoExhausted") == Some(&Value::Bool(true)),
    })
}

// Reads whether a launcher update is ready or failed, handing none when the read fails.
pub fn get_launcher_update_state(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<UpdateSnapshot>) + 'static,
) {
    rpc::read(cx, "get-launcher-update-state", vec![], move |cx, screens, reply| {
        then(cx, screens, update_snapshot(reply.as_ref().map(Reply::value)));
    });
}

// Asks the backend to check for a launcher update now and hands the result on.
pub fn check_launcher_update(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    let label = Some("actions.failed.updateCheck");
    rpc::action(cx, label, "check-launcher-update", vec![], move |cx, screens, reply| {
        then(cx, screens, updater_result(&reply, "ipc.updateCheckFailed"));
    });
}

// ------------ Tests ------------
// The install, automatic install and check readers, the state and the announced update.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_reply_fails_with_the_fallback_and_a_refused_one_with_its_error() {
        assert_eq!(updater_result(&Reply::new(Value::Null), "ipc.restartFailed"), Err(t("ipc.restartFailed")));
        let refused = Reply::new(json!({ "success": false, "error": "Busy." }));
        assert_eq!(updater_result(&refused, "ipc.restartFailed"), Err("Busy.".to_string()));
        let bare = Reply::new(json!({ "success": false }));
        assert_eq!(updater_result(&bare, "ipc.updateCheckFailed"), Err(t("ipc.updateCheckFailed")));
        assert_eq!(updater_result(&Reply::new(json!({ "success": true })), "ipc.restartFailed"), Ok(()));
    }

    #[test]
    fn an_automatic_install_starts_waits_or_fails() {
        let auto = |reply: Value| auto_install_result(&Reply::new(reply));
        assert_eq!(auto(Value::Null), AutoInstall::Failed(None));
        assert_eq!(auto(json!({ "success": false, "exhausted": true })), AutoInstall::Deferred { exhausted: true });
        assert_eq!(auto(json!({ "success": false, "error": "No." })), AutoInstall::Failed(Some("No.".to_string())));
        assert_eq!(auto(json!({ "success": true, "deferred": true })), AutoInstall::Deferred { exhausted: false });
        assert_eq!(auto(json!({ "success": true })), AutoInstall::Started);
    }

    #[test]
    fn the_state_needs_a_known_phase_and_keeps_the_release_page() {
        let raw = json!({ "state": "ready", "version": "5.3.3", "url": "https://github.com/x", "autoExhausted": true });
        let ready = update_snapshot(Some(&raw)).unwrap();
        assert_eq!((ready.state, ready.version.as_deref()), (UpdatePhase::Ready, Some("5.3.3")));
        assert_eq!(
            (ready.url.as_deref(), ready.auto_exhausted, ready.is_downgrade),
            (Some("https://github.com/x"), true, false)
        );
        assert_eq!(update_snapshot(Some(&json!({ "state": "downloading" }))), None);
        assert_eq!(update_snapshot(Some(&json!({ "version": "5.3.3" }))), None);
        assert_eq!(update_snapshot(None), None);
    }

    #[test]
    fn an_announced_update_reads_its_version_page_and_downgrade_flags() {
        let info = update_info(&json!({
            "version": "5.3.1", "currentVersion": "5.3.2", "url": "https://github.com/x", "isDowngrade": true,
        }));
        assert_eq!((info.version.as_str(), info.url.as_str()), ("5.3.1", "https://github.com/x"));
        assert_eq!((info.is_downgrade, info.rollback_allowed), (Some(true), None));
    }
}
