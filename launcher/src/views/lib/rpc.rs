// ------------ RPC Calls ------------
// The lowest level calls into the backend: `call` is the plain call, `action` also tells about a failure, `read` is a
// quiet read. Each reply comes back in a views turn for the window that asked, or is dropped if it has closed.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;

use crate::backend::system::host::App;
use crate::views::app::{self, Cx, Screens};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{Changed, Stores};
use super::hooks::now_ms;
use super::i18n::t;

// ------------ Reply ------------
// One reply envelope: `{ success: true, ...fields }` or `{ success: false, error, cancelled? }`. A call the backend
// could not answer arrives as a failure with its message, or with no message when no handler took the channel.

#[derive(Clone, Debug, PartialEq)]
pub struct Reply(Value);

impl Reply {
    // Wraps a raw backend value as a reply.
    pub fn new(value: Value) -> Reply {
        Reply(value)
    }

    // Turns a call outcome into a reply, failing with its message or bare when no handler took it.
    fn from_outcome(channel: &str, outcome: Option<Result<Value, String>>) -> Reply {
        match outcome {
            Some(Ok(value)) => Reply(value),
            Some(Err(error)) => Reply(json!({ "success": false, "error": error })),
            None => {
                log::error!("[rpc] no backend handler took {channel}");
                Reply(json!({ "success": false }))
            }
        }
    }

    // Tells whether the reply says it succeeded.
    pub fn ok(&self) -> bool {
        self.0.get("success").and_then(Value::as_bool) == Some(true)
    }

    // Tells whether the reply says plainly that it failed.
    pub fn failed(&self) -> bool {
        self.0.get("success") == Some(&Value::Bool(false))
    }

    // Tells whether the reply says the action was cancelled.
    pub fn cancelled(&self) -> bool {
        self.0.get("cancelled").and_then(Value::as_bool) == Some(true)
    }

    // Returns the reply's error message, or none when it is missing or empty.
    pub fn error(&self) -> Option<String> {
        self.0.get("error").and_then(Value::as_str).filter(|error| !error.is_empty()).map(str::to_string)
    }

    // Reads one field of the reply as the wanted type, or none when it is missing or of another shape.
    pub fn get<T: DeserializeOwned>(&self, field: &str) -> Option<T> {
        self.0.get(field).and_then(|value| T::deserialize(value).ok())
    }

    // Returns the reply's raw value.
    pub fn value(&self) -> &Value {
        &self.0
    }

    // Gives up the reply's raw value.
    pub fn into_value(self) -> Value {
        self.0
    }

    // Returns the reply when it succeeded, or none otherwise.
    pub fn succeeded(self) -> Option<Reply> {
        self.ok().then_some(self)
    }

    // Returns the reply's error message, or the given fallback text when it has none.
    pub fn error_or(&self, err_key: &str) -> String {
        self.error().unwrap_or_else(|| t(err_key))
    }

    // Returns the reply when it succeeded, or else its error message or the fallback text.
    pub fn checked(self, err_key: &str) -> Result<Reply, String> {
        if self.ok() {
            Ok(self)
        } else {
            Err(self.error_or(err_key))
        }
    }

    // Tells whether a failure should be reported, which a cancelled one never is.
    fn tells(&self) -> bool {
        self.failed() && !self.cancelled()
    }

    // Passes the reply on for a quiet read unless it carries a success flag that is not true.
    fn readable(self) -> Option<Reply> {
        let refused = self.0.as_object().is_some_and(|reply| reply.contains_key("success")) && !self.ok();
        (!refused).then_some(self)
    }
}

// ------------ Failures ------------
// A failed action is logged; with a label it also shows an error notification, its text the backend's error or the
// generic one, folded with others of the same key.

// Logs a failed action and, when it has a label, shows an error notification for it.
pub fn surface_failure(
    stores: &mut Stores,
    label: Option<&str>,
    channel: &str,
    detail: Option<&str>,
    key: Option<String>,
) {
    log::warn!("[action] {}: {}", label.unwrap_or(channel), detail.unwrap_or("(no detail)"));
    let Some(label) = label else {
        return;
    };
    let text = detail.filter(|detail| !detail.is_empty()).map_or_else(|| t("common.genericError"), str::to_string);
    stores.notifications.push(Notice::new(NotifType::Error, t(label), text).key(key), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ The Backend Handle ------------
// Set once when the views start; every call runs `dispatch` against it on the backend's task runtime.

static APP: OnceLock<App> = OnceLock::new();

// Keeps the backend handle every call runs against, keeping the first one if set twice.
pub(crate) fn set_app(app: &App) {
    if APP.set(app.clone()).is_err() {
        log::warn!("the views' backend handle was set a second time; the first one stays");
    }
}

// ------------ Calls ------------
// A call keeps its `then` on the UI thread under its id while the backend works, so `then` need not be Send. A
// snapshot run answers from its fixture instead, on the held clock.

type Then = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, Reply)>;

#[derive(Default)]
struct Pending {
    last: u64,
    waiting: HashMap<u64, (WindowId, Then)>,
}

// Sends a call to the backend and runs the caller's follow-up with its reply in the asking window.
pub fn call(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    #[cfg(debug_assertions)]
    if let Some(answer) = super::snapshot::answer(channel, &args) {
        let pending = cx.ui.slot::<Pending>();
        pending.last += 1;
        let id = pending.last;
        pending.waiting.insert(id, (cx.window, Box::new(then)));
        if let Some(delay) = answer.delay {
            cx.ui.after(delay, move |ui| {
                arrive(ui, id, Reply::from_outcome(channel, answer.outcome));
                super::snapshot::follow(ui, answer.then);
            });
        }
        return;
    }
    let Some(app) = APP.get().cloned() else {
        log::warn!("[rpc] {channel} was called before the views started");
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, Reply::from_outcome(channel, None)));
        return;
    };
    let pending = cx.ui.slot::<Pending>();
    pending.last += 1;
    let id = pending.last;
    pending.waiting.insert(id, (cx.window, Box::new(then)));
    crate::backend::system::host::spawn(async move {
        let started = std::time::Instant::now();
        let outcome = crate::backend::dispatch(&app, channel, &args).await;
        if let Some(result) = &outcome {
            crate::backend::system::logger::record_rpc(channel, started.elapsed(), result);
        }
        let reply = Reply::from_outcome(channel, outcome);
        crate::backend::system::native::post(move |ui| arrive(ui, id, reply));
    });
}

// Hands a reply to the follow-up waiting under its id, dropping it when that window has closed.
fn arrive(ui: &mut Ui, id: u64, reply: Reply) {
    let Some((window, then)) = ui.slot::<Pending>().waiting.remove(&id) else {
        return;
    };
    app::with(ui, window, move |cx, screens| then(cx, screens, reply));
}

// Sends a call and reports a failure that was not cancelled before running the follow-up.
pub fn action(
    cx: &mut Cx<'_>,
    label: Option<&'static str>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    call(cx, channel, args, move |cx, screens, reply| {
        if reply.tells() {
            surface_failure(cx.stores, label, channel, reply.error().as_deref(), None);
        }
        then(cx, screens, reply);
    });
}

// Sends a quiet read, logging a failure and passing none instead of a refused reply.
pub fn read(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Reply>) + 'static,
) {
    call(cx, channel, args, move |cx, screens, reply| {
        let readable = reply.clone().readable();
        if readable.is_none() && !reply.cancelled() {
            log::warn!("[read] {channel} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
        then(cx, screens, readable);
    });
}

// ------------ Tests ------------
// The envelope rules every helper keeps: what counts as success, failure and a cancel, what a quiet read passes on,
// and when a failed action tells about itself.

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(value: Value) -> Reply {
        Reply::new(value)
    }

    fn errors(stores: &Stores) -> Vec<String> {
        stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).map(|n| n.text.clone()).collect()
    }

    #[test]
    fn act_keeps_a_successful_reply_and_drops_a_failed_one_telling_about_the_failure() {
        let good = reply(json!({ "success": true, "path": "C:/Mods" }));
        assert_eq!(good.clone().succeeded(), Some(good.clone()));
        assert_eq!(good.get::<String>("path").as_deref(), Some("C:/Mods"));
        let bad = reply(json!({ "success": false, "error": "Access denied." }));
        assert!(bad.tells());
        assert_eq!(bad.clone().succeeded(), None);
        let mut stores = Stores::default();
        surface_failure(
            &mut stores,
            Some("actions.failed.changeModsFolder"),
            "set-mods-path",
            bad.error().as_deref(),
            None,
        );
        assert_eq!(errors(&stores), ["Access denied."]);
        assert!(stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn act_treats_a_reply_without_success_as_a_failure_quietly() {
        let bare = reply(json!({ "path": "C:/Mods" }));
        assert!(!bare.tells());
        assert_eq!(bare.succeeded(), None);
    }

    #[test]
    fn ok_says_whether_it_worked_and_a_thrown_call_fails_with_its_message() {
        assert!(reply(json!({ "success": true })).ok());
        let thrown = Reply::from_outcome("delete-mod", Some(Err("Backend gone.".to_string())));
        assert!(!thrown.ok() && thrown.tells());
        assert_eq!(thrown.error().as_deref(), Some("Backend gone."));
        let unknown = Reply::from_outcome("no-such-channel", None);
        assert!(unknown.tells());
        assert_eq!(unknown.error(), None);
    }

    #[test]
    fn does_not_tell_about_a_cancelled_action_or_one_with_no_label() {
        let cancelled = reply(json!({ "success": false, "cancelled": true }));
        assert!(cancelled.cancelled() && !cancelled.tells());
        let mut stores = Stores::default();
        surface_failure(&mut stores, None, "set-overlay-hotkey", Some("Nope."), None);
        assert!(errors(&stores).is_empty());
        assert!(!stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn call_returns_the_reply_or_the_backends_error_or_the_fallback_text() {
        let good = reply(json!({ "success": true, "folder": "C:/Shots" })).checked("ipc.captures.readFailed");
        assert_eq!(good.ok().and_then(|r| r.get::<String>("folder")).as_deref(), Some("C:/Shots"));
        let bad = reply(json!({ "success": false, "error": "Disk unplugged." })).checked("ipc.captures.readFailed");
        assert_eq!(bad, Err("Disk unplugged.".to_string()));
        let empty = reply(Value::Null).checked("ipc.captures.readFailed");
        assert!(empty.as_ref().is_err_and(|error| !error.is_empty()));
        assert_eq!(empty, Err(t("ipc.captures.readFailed")));
    }

    #[test]
    fn call_gives_the_message_when_the_backend_call_fails() {
        let thrown = Reply::from_outcome("overlay-list-captures", Some(Err("Backend gone.".to_string())));
        assert_eq!(thrown.checked("ipc.captures.readFailed"), Err("Backend gone.".to_string()));
    }

    #[test]
    fn a_quiet_read_passes_success_and_replies_without_success_and_drops_failures() {
        assert!(reply(json!({ "success": true, "value": 1 })).readable().is_some());
        assert!(reply(json!({ "buildType": "beta" })).readable().is_some());
        assert!(reply(json!("plain")).readable().is_some());
        assert!(reply(json!({ "success": false, "error": "Config locked." })).readable().is_none());
        assert!(reply(json!({ "success": 0 })).readable().is_none());
        assert!(Reply::from_outcome("get-config", Some(Err("gone".to_string()))).readable().is_none());
    }

    #[test]
    fn a_failure_without_detail_shows_the_generic_text() {
        let mut stores = Stores::default();
        surface_failure(&mut stores, Some("actions.failed.deleteMod"), "delete-mod", Some(""), Some("k".to_string()));
        assert_eq!(errors(&stores), [t("common.genericError")]);
        assert_eq!(stores.notifications.items[0].title, t("actions.failed.deleteMod"));
        assert_eq!(stores.notifications.items[0].key.as_deref(), Some("k"));
    }
}
