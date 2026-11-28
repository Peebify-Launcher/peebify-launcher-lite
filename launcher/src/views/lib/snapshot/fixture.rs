// ------------ Snapshot Fixture ------------
// The contract a snapshot run reads: scenes.json, the base layer and the named states merged over it, the macros a
// scene's steps expand from, and the answer every backend call gets from the merged replies.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};

// ------------ The Contract ------------
// Where everything is: scenes.json, the fixtures beside it, the media folder the {media} token names, and the web
// app's public folder that remote images are read from (a "media:" remote is read from the media folder).

pub struct Contract {
    pub scenes: Value,
    pub fixtures: PathBuf,
    pub media: PathBuf,
    pub public: Vec<PathBuf>,
}

impl Contract {
    // Reads scenes.json and works out the fixtures, media and public folders that sit around it.
    pub fn load(scenes_path: &Path) -> Result<Contract, String> {
        let scenes = read_json(scenes_path)?;
        let folder = scenes_path.parent().ok_or("scenes.json has no folder")?.to_path_buf();
        let fixtures = folder.join("fixtures");
        let media = fixtures.join("media");
        let public = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")];
        Ok(Contract { scenes, fixtures, media, public })
    }

    // Returns every scene the contract lists, or none when the list is missing.
    pub fn scene_list(&self) -> Vec<Value> {
        self.scenes.get("scenes").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    // Returns the scene with the given id, or nothing when no scene has it.
    pub fn scene(&self, id: &str) -> Option<Value> {
        self.scene_list().into_iter().find(|scene| scene.get("id").and_then(Value::as_str) == Some(id))
    }

    // Returns the media folder as a Windows path, the text the media token is replaced with.
    pub fn media_text(&self) -> String {
        self.media.to_string_lossy().replace('/', "\\")
    }

    // Merges the named states over the base layer, sorts its events by time and fills in the media path.
    pub fn merged(&self, states: &[String]) -> Result<Value, String> {
        let mut merged = read_json(&self.fixtures.join("base.json"))?;
        let mut applied = Vec::new();
        for state in states {
            self.apply(&mut merged, state, &mut applied)?;
        }
        if let Some(events) = merged.get_mut("events").and_then(Value::as_array_mut) {
            events.sort_by(|a, b| at(a).total_cmp(&at(b)));
        }
        Ok(with_media(merged, &self.media_text()))
    }

    // Layers one state over the merge after its parents, skipping a state that was already applied.
    fn apply(&self, merged: &mut Value, state: &str, applied: &mut Vec<String>) -> Result<(), String> {
        if applied.iter().any(|done| done == state) {
            return Ok(());
        }
        applied.push(state.to_string());
        let layer = read_json(&self.fixtures.join("states").join(format!("{state}.json")))?;
        for parent in layer.get("extends").and_then(Value::as_array).into_iter().flatten() {
            if let Some(parent) = parent.as_str() {
                self.apply(merged, parent, applied)?;
            }
        }
        layer_over(merged, &layer);
        Ok(())
    }

    // Reads a file from the first public folder that has it, or nothing when none does.
    pub fn public_file(&self, path: &str) -> Option<Vec<u8>> {
        let relative = path.trim_start_matches(['/', '\\']);
        self.public.iter().find_map(|root| std::fs::read(root.join(relative)).ok())
    }

    // Returns a scene's steps with every macro expanded and the media path filled in.
    pub fn steps(&self, scene: &Value) -> Vec<Value> {
        let steps = scene.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        self.expand(&steps, &mut out, 0);
        out.into_iter().map(|step| with_media(step, &self.media_text())).collect()
    }

    // Returns the strip trigger as an index into the expanded steps, or nothing for a scene without one.
    pub fn trigger(&self, scene: &Value) -> Option<usize> {
        let raw = scene.pointer("/strip/trigger").and_then(Value::as_u64)? as usize;
        let steps = scene.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut before = Vec::new();
        self.expand(&steps[..raw.min(steps.len())], &mut before, 0);
        Some(before.len())
    }

    // Expands macro steps into their bodies with arguments filled, at most eight levels deep.
    fn expand(&self, steps: &[Value], out: &mut Vec<Value>, depth: usize) {
        for step in steps {
            let macro_name = step.get("modal").and_then(Value::as_str).filter(|_| op(step) == "open");
            let Some(name) = macro_name.filter(|_| depth < 8) else {
                out.push(step.clone());
                continue;
            };
            let body = self.scenes.pointer(&format!("/macros/{name}/steps")).and_then(Value::as_array).cloned();
            let args = step.get("args").cloned().unwrap_or(Value::Null);
            let filled: Vec<Value> = body.unwrap_or_default().iter().map(|inner| fill(inner, &args)).collect();
            self.expand(&filled, out, depth + 1);
        }
    }
}

// Returns a step's operation name, or an empty string when it has none.
pub fn op(step: &Value) -> &str {
    step.get("do").and_then(Value::as_str).unwrap_or("")
}

// Reads a JSON file, skipping a byte order mark and naming the file in any error.
fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", path.display()))
}

// Returns an event's time in milliseconds, zero when it has none.
fn at(event: &Value) -> f64 {
    event.get("at").and_then(Value::as_f64).unwrap_or(0.0)
}

// Fills macro arguments into a value, keeping an argument's own type when it is the whole string.
fn fill(value: &Value, args: &Value) -> Value {
    match value {
        Value::String(text) => {
            if let Some(name) = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')) {
                if let Some(arg) = args.get(name) {
                    return arg.clone();
                }
            }
            let mut out = text.clone();
            for (name, arg) in args.as_object().into_iter().flatten() {
                let shown = arg.as_str().map_or_else(|| arg.to_string(), str::to_string);
                out = out.replace(&format!("${{{name}}}"), &shown);
            }
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| fill(item, args)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), fill(v, args))).collect()),
        other => other.clone(),
    }
}

// Replaces the media token in every string of a value with the media folder.
fn with_media(value: Value, media: &str) -> Value {
    match value {
        Value::String(text) if text.contains("{media}") => Value::String(text.replace("{media}", media)),
        Value::Array(items) => Value::Array(items.into_iter().map(|item| with_media(item, media)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, with_media(v, media))).collect()),
        other => other,
    }
}

// ------------ Layering ------------
// Objects merge key by key, everything else replaces, {"$delete": true} removes; replies prepend a newer $byArgs
// list; events and files concatenate.

// Tells whether a layer value asks for its key to be removed.
fn deleted(value: &Value) -> bool {
    value.get("$delete").and_then(Value::as_bool) == Some(true)
}

// Layers one state over the merge, with replies, events and files handled by their own rules.
fn layer_over(merged: &mut Value, layer: &Value) {
    let Some(layer) = layer.as_object() else {
        return;
    };
    for (key, value) in layer {
        match key.as_str() {
            "name" | "description" | "extends" => {}
            "replies" => {
                let replies = slot(merged, "replies");
                for (channel, rule) in value.as_object().into_iter().flatten() {
                    reply_over(replies, channel, rule);
                }
            }
            "events" | "files" => {
                let list = merged.as_object_mut().map(|map| map.entry(key.clone()).or_insert_with(|| json!([])));
                if let (Some(Value::Array(list)), Some(more)) = (list, value.as_array()) {
                    list.extend(more.iter().cloned());
                }
            }
            _ => object_over(merged, key, value),
        }
    }
}

// Returns the object under a key, making it an empty object first when it is not one.
fn slot<'a>(merged: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    if !merged.get(key).is_some_and(Value::is_object) {
        if let Some(map) = merged.as_object_mut() {
            map.insert(key.to_string(), json!({}));
        }
    }
    match merged.get_mut(key) {
        Some(Value::Object(map)) => map,
        _ => unreachable!("the slot was just made an object"),
    }
}

// Merges a value into an object key by key, replacing non-objects and removing deleted keys.
fn object_over(target: &mut Value, key: &str, value: &Value) {
    let Some(map) = target.as_object_mut() else {
        return;
    };
    if deleted(value) {
        map.remove(key);
        return;
    }
    match (map.get_mut(key), value) {
        (Some(old @ Value::Object(_)), Value::Object(new)) => {
            for (inner, inner_value) in new {
                object_over(old, inner, inner_value);
            }
        }
        _ => {
            map.insert(key.to_string(), value.clone());
        }
    }
}

// Layers a reply rule over a channel, putting a newer argument list first and keeping the old default.
fn reply_over(replies: &mut Map<String, Value>, channel: &str, rule: &Value) {
    if deleted(rule) {
        replies.remove(channel);
        return;
    }
    let Some(entries) = rule.get("$byArgs").and_then(Value::as_array) else {
        replies.insert(channel.to_string(), rule.clone());
        return;
    };
    let old = replies.remove(channel);
    let mut list = entries.clone();
    let mut fallback = None;
    if let Some(old) = old {
        match old.get("$byArgs").and_then(Value::as_array) {
            Some(kept) => {
                list.extend(kept.iter().cloned());
                fallback = old.get("$default").cloned();
            }
            None => fallback = Some(old),
        }
    }
    if let Some(given) = rule.get("$default") {
        fallback = Some(given.clone());
    }
    let mut made = Map::new();
    made.insert("$byArgs".to_string(), Value::Array(list));
    if let Some(fallback) = fallback {
        made.insert("$default".to_string(), fallback);
    }
    replies.insert(channel.to_string(), Value::Object(made));
}

// ------------ Answers ------------
// A call's rule: the first $byArgs entry whose arguments match as a prefix ("*" matches anything, even a missing
// argument), else $default; then $hold, $throw, $delayMs and $computed. A channel with no rule answers success.

pub struct Answer {
    pub outcome: Option<Result<Value, String>>,
    pub delay: Option<Duration>,
    pub then: Option<(String, Value)>,
    pub rule: String,
}

pub struct Fixture {
    pub merged: Value,
    pub config: Value,
}

impl Fixture {
    // Creates a fixture from the merged layers, taking its config as the live settings.
    pub fn new(merged: Value) -> Fixture {
        let config = merged.get("config").cloned().unwrap_or_else(|| json!({}));
        Fixture { merged, config }
    }

    // Answers a backend call from its reply rule, with plain success for a channel that has none.
    pub fn answer(&mut self, channel: &str, args: &[Value]) -> Answer {
        let Some(rule) = self.merged.pointer(&format!("/replies/{}", pointer_key(channel))).cloned() else {
            return Answer {
                outcome: Some(Ok(json!({ "success": true }))),
                delay: Some(Duration::ZERO),
                then: None,
                rule: "unmocked".to_string(),
            };
        };
        let (leaf, label) = match rule.get("$byArgs").and_then(Value::as_array) {
            Some(entries) => {
                let found = entries.iter().enumerate().find(|(_, entry)| {
                    entry.get("args").and_then(Value::as_array).is_some_and(|pattern| matches(pattern, args))
                });
                match (found, rule.get("$default")) {
                    (Some((index, entry)), _) => {
                        (entry.get("reply").cloned().unwrap_or(Value::Null), format!("byArgs[{index}]"))
                    }
                    (None, Some(fallback)) => (fallback.clone(), "default".to_string()),
                    (None, None) => {
                        return Answer { outcome: None, delay: Some(Duration::ZERO), then: None, rule: "none".into() }
                    }
                }
            }
            None => (rule, "plain".to_string()),
        };
        self.leaf(&leaf, args, label, Duration::ZERO)
    }

    // Turns a matched reply into an answer that holds, fails, waits or is computed from the config.
    fn leaf(&mut self, leaf: &Value, args: &[Value], label: String, delay: Duration) -> Answer {
        if leaf.get("$hold").and_then(Value::as_bool) == Some(true) {
            return Answer { outcome: None, delay: None, then: None, rule: format!("{label}:hold") };
        }
        if let Some(message) = leaf.get("$throw") {
            let text = message.as_str().map_or_else(|| message.to_string(), str::to_string);
            return Answer { outcome: Some(Err(text)), delay: Some(delay), then: None, rule: format!("{label}:throw") };
        }
        if let (Some(ms), Some(reply)) = (leaf.get("$delayMs").and_then(Value::as_f64), leaf.get("reply")) {
            let later = delay + Duration::from_millis(ms.max(0.0) as u64);
            return self.leaf(&reply.clone(), args, format!("{label}:delay"), later);
        }
        if let Some(name) = leaf.get("$computed").and_then(Value::as_str) {
            let (reply, then) = self.computed(name, args);
            return Answer { outcome: Some(Ok(reply)), delay: Some(delay), then, rule: format!("{label}:{name}") };
        }
        Answer { outcome: Some(Ok(leaf.clone())), delay: Some(delay), then: None, rule: label }
    }

    // Computes a reply from the live config, reading or writing it and naming any event to send after.
    fn computed(&mut self, name: &str, args: &[Value]) -> (Value, Option<(String, Value)>) {
        let first = args.first().cloned().unwrap_or(Value::Null);
        let second = args.get(1).cloned().unwrap_or(Value::Null);
        match name {
            "config.get" => match &first {
                Value::Array(keys) => {
                    let values: Map<String, Value> = keys
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|key| (key.to_string(), lookup(&self.config, key)))
                        .collect();
                    (json!({ "success": true, "values": values }), None)
                }
                _ => (json!({ "success": true, "value": lookup(&self.config, first.as_str().unwrap_or("")) }), None),
            },
            "config.set" => {
                let key = first.as_str().unwrap_or("").to_string();
                write(&mut self.config, &key, second);
                (json!({ "success": true }), Some(("settings-changed".into(), json!({ "key": key }))))
            }
            "config.settings" => {
                let mut settings = Map::new();
                for (key, value) in self.config.get("behavior").and_then(Value::as_object).into_iter().flatten() {
                    let text = match value {
                        Value::Bool(on) => on.to_string(),
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    settings.insert(key.clone(), Value::String(text));
                }
                let notice = self.merged.get("configNotice").cloned().unwrap_or(Value::Null);
                (json!({ "success": true, "settings": settings, "configNotice": notice }), None)
            }
            "config.setSetting" => {
                let key = first.as_str().unwrap_or("").to_string();
                write(&mut self.config, &format!("behavior.{key}"), second);
                let changed = json!({ "key": format!("behavior.{key}") });
                (json!({ "success": true }), Some(("settings-changed".into(), changed)))
            }
            "config.activeGame" => {
                write(&mut self.config, "behavior.activeGameId", first.clone());
                (json!({ "success": true, "activeGameId": first }), None)
            }
            _ => (json!({ "success": true }), None),
        }
    }

    // Returns the bytes listed for a remote image, read from the media or public folder.
    pub fn remote(&self, url: &str, contract: &Contract) -> Option<Arc<[u8]>> {
        let listed = self.merged.get("remote")?.get(url)?.as_str()?;
        if let Some(path) = listed.strip_prefix("media:") {
            return std::fs::read(contract.media.join(path.trim_start_matches(['/', '\\']))).ok().map(Arc::from);
        }
        let path = listed.strip_prefix("public:")?;
        contract.public_file(path).map(Arc::from)
    }
}

// Escapes a channel name for use as one part of a JSON pointer.
fn pointer_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

// Tells whether the call's arguments start with the pattern, where a star matches anything.
fn matches(pattern: &[Value], args: &[Value]) -> bool {
    pattern.iter().enumerate().all(|(index, wanted)| wanted.as_str() == Some("*") || args.get(index) == Some(wanted))
}

// Returns the config value at a dotted key, or null when any part is missing.
pub fn lookup(config: &Value, key: &str) -> Value {
    let mut at = config;
    for part in key.split('.').filter(|part| !part.is_empty()) {
        match at.get(part) {
            Some(next) => at = next,
            None => return Value::Null,
        }
    }
    at.clone()
}

// Writes a value at a dotted key in the config, making the missing objects on the way.
fn write(config: &mut Value, key: &str, value: Value) {
    let parts: Vec<&str> = key.split('.').filter(|part| !part.is_empty()).collect();
    let Some((last, path)) = parts.split_last() else {
        return;
    };
    let mut at = config;
    for part in path {
        if !at.get(*part).is_some_and(Value::is_object) {
            if let Some(map) = at.as_object_mut() {
                map.insert((*part).to_string(), json!({}));
            }
        }
        match at.get_mut(*part) {
            Some(next) => at = next,
            None => return,
        }
    }
    if let Some(map) = at.as_object_mut() {
        map.insert((*last).to_string(), value);
    }
}

// ------------ Snapshot Fixture Tests ------------
// The merge rules and the reply matching on small hand-made layers.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_by_args_list_comes_first_and_the_old_plain_reply_becomes_its_default() {
        let mut replies = Map::new();
        replies.insert("get-x".into(), json!({ "success": true, "v": 1 }));
        reply_over(&mut replies, "get-x", &json!({ "$byArgs": [{ "args": ["a"], "reply": { "v": 2 } }] }));
        reply_over(&mut replies, "get-x", &json!({ "$byArgs": [{ "args": ["*", 3], "reply": { "v": 3 } }] }));
        let mut fixture = Fixture::new(json!({ "replies": replies, "config": {} }));
        assert_eq!(fixture.answer("get-x", &[json!("b"), json!(3)]).outcome, Some(Ok(json!({ "v": 3 }))));
        assert_eq!(fixture.answer("get-x", &[json!("a")]).outcome, Some(Ok(json!({ "v": 2 }))));
        assert_eq!(fixture.answer("get-x", &[]).outcome, Some(Ok(json!({ "success": true, "v": 1 }))));
        assert_eq!(fixture.answer("nope", &[]).rule, "unmocked");
    }

    #[test]
    fn objects_merge_deleted_keys_go_and_events_concatenate() {
        let mut merged = json!({ "config": { "a": { "b": 1, "c": 2 } }, "events": [{ "at": 5 }] });
        layer_over(&mut merged, &json!({ "config": { "a": { "c": { "$delete": true }, "d": 4 } }, "events": [{ "at": 1 }] }));
        assert_eq!(merged["config"], json!({ "a": { "b": 1, "d": 4 } }));
        assert_eq!(merged["events"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn computed_settings_are_strings_and_a_set_writes_the_dotted_path() {
        let mut fixture = Fixture::new(json!({ "config": { "behavior": { "on": true, "n": 3, "s": "x" } }, "replies": {
            "get-settings": { "$computed": "config.settings" }, "set-config": { "$computed": "config.set" },
            "get-config": { "$computed": "config.get" } } }));
        let settings = fixture.answer("get-settings", &[]).outcome;
        assert_eq!(settings.and_then(Result::ok).map(|reply| reply["settings"].clone()), Some(json!({ "on": "true", "n": "3", "s": "x" })));
        let set = fixture.answer("set-config", &[json!("games.genshin.gamePath"), json!("D:\\G")]);
        assert_eq!(set.then.map(|(name, _)| name).as_deref(), Some("settings-changed"));
        let read = fixture.answer("get-config", &[json!("games.genshin.gamePath")]).outcome;
        assert_eq!(read.and_then(Result::ok).map(|reply| reply["value"].clone()), Some(json!("D:\\G")));
    }

    #[test]
    fn a_macro_argument_that_is_the_whole_string_keeps_its_type() {
        let args = json!({ "downgrade": true, "version": "5.3.0" });
        assert_eq!(fill(&json!("${downgrade}"), &args), json!(true));
        assert_eq!(fill(&json!("v${version}!"), &args), json!("v5.3.0!"));
    }
}
