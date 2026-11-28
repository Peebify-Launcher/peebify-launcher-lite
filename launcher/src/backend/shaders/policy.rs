// ------------ Shader Policy ------------
// The shader switches of peebify.net's launcher policy: whether the recorder may run, everywhere or per game,
// and whether shaders are shared. Read at start, on reconnect and every hour, only while Peebify online content is on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::system::{api_config, http};

const SHADER_KEYS: [(&str, &str); 3] =
    [("features", "shaderRecorder"), ("shaders", "recorderBlocked"), ("shaders", "sharing")];
const REFRESH_EVERY: Duration = Duration::from_secs(60 * 60);

pub struct Policy {
    inner: RwLock<Option<Value>>,
    failure_logged: AtomicBool,
}

impl Policy {
    // Creates an empty policy, so every switch reads its fallback until the server answers.
    pub fn new() -> Arc<Self> {
        Arc::new(Self { inner: RwLock::new(None), failure_logged: AtomicBool::new(false) })
    }

    // Takes the shader switches of a new policy and tells whether they differ from the ones held.
    pub fn adopt(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let part = shader_part(&value);
        let mut guard = self.inner.write();
        if guard.as_ref() == Some(&part) {
            return false;
        }
        *guard = Some(part);
        true
    }

    // Reads one value from a section of the held policy, or nothing when it is missing.
    fn at<T>(&self, section: &str, key: &str, pick: impl Fn(&Value) -> Option<T>) -> Option<T> {
        self.inner.read().as_ref()?.get(section)?.get(key).and_then(pick)
    }

    // Tells whether the shader recorder may run for a game, unless turned off everywhere or for that game.
    pub fn shader_recorder(&self, game_id: &str) -> bool {
        let blocked = self
            .at("shaders", "recorderBlocked", |v| v.as_array().cloned())
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(game_id)));
        self.at("features", "shaderRecorder", Value::as_bool).unwrap_or(true) && !blocked
    }

    // Tells whether the server allows shader sharing, which it does unless turned off.
    pub fn shader_sharing(&self) -> bool {
        self.at("shaders", "sharing", Value::as_bool).unwrap_or(true)
    }
}

// Copies only the shader switches out of a full launcher policy.
fn shader_part(policy: &Value) -> Value {
    let mut part = json!({ "features": {}, "shaders": {} });
    for (section, key) in SHADER_KEYS {
        if let Some(value) = policy.get(section).and_then(|s| s.get(key)) {
            part[section][key] = value.clone();
        }
    }
    part
}

// ------------ Refresh ------------
// Fetches {api origin}/launcher/policy.json and keeps its shader part; a failed fetch keeps the one before.

// Loads the launcher policy while online content is on and acts when its shader switches change.
pub(crate) async fn refresh(app: &App) {
    let Some(state) = app.try_backend() else {
        return;
    };
    if !http::is_online_cached() || !api_config::peebify_content_on(app) {
        return;
    }
    let url = format!("{}/launcher/policy.json", api_config::api_origin());
    match http::get_json(&url).await {
        Ok(value) if value.is_object() => {
            state.policy.failure_logged.store(false, Ordering::SeqCst);
            super::recorder::save_verdict(&state.user_data, &value);
            if state.policy.adopt(value) {
                log::info!("Adopted new shader switches from {url}.");
                super::recorder::policy_changed(app);
                super::cloud::settings_changed(app);
            }
        }
        Ok(_) => {
            state.policy.failure_logged.store(false, Ordering::SeqCst);
            log::warn!("The launcher policy from {url} is not a JSON object, so the previous one stays.");
        }
        Err(e) if !state.policy.failure_logged.swap(true, Ordering::SeqCst) => {
            log::warn!("Could not load the launcher policy: {e}")
        }
        Err(e) => log::info!("Could not load the launcher policy: {e}"),
    }
}

// Loads the launcher policy in the background.
pub(crate) fn spawn_refresh(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        refresh(&app).await;
    });
}

// Starts the background loop that loads the policy now and again every hour.
pub(crate) fn start(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            refresh(&app).await;
            tokio::time::sleep(REFRESH_EVERY).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_shader_switches_are_kept_and_they_default_to_on() {
        let policy = Policy::new();
        assert!(policy.shader_recorder("zzz"), "the recorder is on until the policy turns it off");
        assert!(policy.shader_sharing(), "sharing is on until the policy turns it off");
        assert!(policy.adopt(json!({
            "features": { "shaderRecorder": true, "clipRecording": false },
            "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false },
            "minimumVersion": "9.9.9"
        })));
        assert_eq!(
            *policy.inner.read(),
            Some(json!({ "features": { "shaderRecorder": true }, "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false } }))
        );
        assert!(!policy.shader_recorder("hsr") && policy.shader_recorder("zzz"));
        assert!(!policy.shader_sharing());
        assert!(policy.adopt(json!({ "features": { "shaderRecorder": false } })));
        assert!(!policy.shader_recorder("zzz") && policy.shader_sharing());
    }

    #[test]
    fn adopt_reports_only_a_change_to_the_shader_switches() {
        let policy = Policy::new();
        assert!(!policy.adopt(json!([1, 2])));
        assert!(policy.inner.read().is_none());
        assert!(policy.adopt(json!({ "shaders": { "sharing": true } })));
        assert!(!policy.adopt(json!({ "shaders": { "sharing": true }, "minimumVersion": "4.9.1" })));
        assert!(policy.adopt(json!({ "shaders": { "sharing": false } })));
    }
}
