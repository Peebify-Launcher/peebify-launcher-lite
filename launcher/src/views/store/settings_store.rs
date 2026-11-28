// ------------ Settings Store ------------
// The launcher's settings values, shown at once, saved to the backend and rolled back if saving fails.
// A new language marks its own bit, and a new Interface size closes the pop-outs before the window rescales.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{customization_store, library_store, mods_store, Changed, Seq, Stores};
use crate::views::app::Cx;
use crate::views::data::settings_defaults::{default_value, SETTINGS_DEFAULTS};
use crate::views::lib::format::TimeFormat;
use crate::views::lib::i18n;
use crate::views::lib::ipc::{get_settings, set_setting};
use crate::views::lib::scale_transition;

const LANGUAGE: &str = "language";
const UI_SCALE: &str = "uiScale";

// Returns the setting key a change event names, or nothing when it names none.
pub fn changed_setting_key(payload: &Value) -> Option<&str> {
    payload.get("key").and_then(Value::as_str).filter(|key| !key.is_empty())
}

// Tells whether a change event concerns the launcher settings rather than a game's own settings.
pub fn change_touches_settings(payload: &Value) -> bool {
    changed_setting_key(payload).is_none_or(|key| !key.contains('.') || key.starts_with("behavior."))
}

// ------------ The Store ------------
// A failed save rolls back only while it is the newest write and its value still shows.
// A read merges only keys with no write waiting or saved since it began, and repeat asks rerun it once.

pub struct SettingsStore {
    pub values: HashMap<String, String>,
    pub hydrated: bool,
    seq: Seq<String>,
    confirmed: HashMap<String, String>,
    written: HashSet<String>,
    hydrating: bool,
    rerun: bool,
}

impl Default for SettingsStore {
    // Starts with every setting at its default value, before the first read.
    fn default() -> SettingsStore {
        SettingsStore {
            values: SETTINGS_DEFAULTS.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
            hydrated: false,
            seq: Seq::default(),
            confirmed: HashMap::new(),
            written: HashSet::new(),
            hydrating: false,
            rerun: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulled {
    Done { changed: bool },
    Again { changed: bool },
}

impl SettingsStore {
    // Returns a setting's shown value, or an empty string when it has none.
    pub fn value(&self, id: &str) -> &str {
        self.values.get(id).map_or("", String::as_str)
    }

    // Returns the clock format the time format setting asks for.
    pub fn time_format(&self) -> TimeFormat {
        TimeFormat::parse(self.value("timeFormat"))
    }

    // Shows a new value at once and returns the write's number.
    pub fn begin_write(&mut self, id: &str, value: &str) -> u64 {
        self.values.insert(id.to_string(), value.to_string());
        self.seq.begin(id.to_string())
    }

    // Settles a save reply, rolling a failed newest write back, and tells whether the shown value changed.
    pub fn settle_write(&mut self, id: &str, value: &str, n: u64, saved: bool) -> bool {
        let newest = self.seq.settle(&id.to_string(), n);
        if saved {
            self.written.insert(id.to_string());
            if self.seq.confirm(id.to_string(), n) {
                self.confirmed.insert(id.to_string(), value.to_string());
            }
            return false;
        }
        if !newest || self.values.get(id).map(String::as_str) != Some(value) {
            return false;
        }
        match self.confirmed.get(id).cloned().or_else(|| default_value(id).map(str::to_string)) {
            Some(back) => self.values.insert(id.to_string(), back),
            None => self.values.remove(id),
        };
        true
    }

    // Starts a read of the settings, or marks one more run and returns false while one is running.
    pub fn begin_pull(&mut self) -> bool {
        if self.hydrating {
            self.rerun = true;
            return false;
        }
        self.hydrating = true;
        self.rerun = false;
        self.written.clear();
        true
    }

    // Merges a read's values without undoing newer writes, and says whether to read once more.
    pub fn pulled(&mut self, remote: HashMap<String, String>) -> Pulled {
        let mut changed = false;
        for (id, value) in remote {
            if self.written.contains(&id) {
                continue;
            }
            self.confirmed.insert(id.clone(), value.clone());
            if self.seq.pending(&id) || self.values.get(&id) == Some(&value) {
                continue;
            }
            self.values.insert(id, value);
            changed = true;
        }
        if self.rerun {
            self.rerun = false;
            self.written.clear();
            return Pulled::Again { changed };
        }
        self.hydrating = false;
        if !self.hydrated {
            self.hydrated = true;
            changed = true;
        }
        Pulled::Done { changed }
    }
}

// ------------ Language ------------
// After any change the store compares the language with what it was before it; the first read applies the language
// even when it did not change, as the web did when the store loaded.

struct Before {
    language: String,
}

// Notes the language before a change so the change can tell whether it moved.
fn before(stores: &Stores) -> Before {
    Before { language: stores.settings.value(LANGUAGE).to_string() }
}

// Applies the language when it changed, or on the first read, and refreshes the menu words.
fn after(cx: &mut Cx<'_>, was: Before, first_read: bool) {
    let language = cx.stores.settings.value(LANGUAGE).to_string();
    if (first_read || language != was.language) && i18n::set_language(&language) {
        cx.stores.changed.insert(Changed::LANGUAGE);
        peebify_ui::clipboard::set_menu_words(cx.ui, i18n::menu_words());
    }
}

// ------------ Saving and Reading ------------
// A value can show at once and be held back from the backend until its dropdown has poured back in, so a new
// Interface size rescales the window only once nothing is left sliding in the old one.

pub struct Held {
    id: String,
    value: String,
    n: u64,
    rescale: bool,
}

// Tells whether saving this value would change the Interface size.
pub fn rescales(stores: &Stores, id: &str, value: &str) -> bool {
    id == UI_SCALE && stores.settings.value(UI_SCALE) != value
}

// Shows a setting's new value and saves it to the backend straight away.
pub fn set(cx: &mut Cx<'_>, id: &str, value: &str) {
    let held = hold(cx, id, value);
    save(cx, held);
}

// Shows a setting's new value at once and returns it held, not yet saved to the backend.
pub fn hold(cx: &mut Cx<'_>, id: &str, value: &str) -> Held {
    let rescale = rescales(cx.stores, id, value);
    let was = before(cx.stores);
    let n = cx.stores.settings.begin_write(id, value);
    cx.stores.changed.insert(Changed::SETTINGS);
    after(cx, was, false);
    Held { id: id.to_string(), value: value.to_string(), n, rescale }
}

// Saves a held value to the backend, bracing for a rescale first, and rolls back if it fails.
pub fn save(cx: &mut Cx<'_>, held: Held) {
    let Held { id, value, n, rescale } = held;
    if rescale {
        scale_transition::brace(cx);
    }
    let (key, written) = (id.clone(), value.clone());
    set_setting(cx, &id, &value, move |cx, _, saved| {
        let was = before(cx.stores);
        if cx.stores.settings.settle_write(&key, &written, n, saved) {
            cx.stores.changed.insert(Changed::SETTINGS);
            after(cx, was, false);
        }
    });
}

// Reads the settings from the backend, or reruns the running read once it lands.
pub fn hydrate(cx: &mut Cx<'_>) {
    if cx.stores.settings.begin_pull() {
        pull(cx);
    }
}

// Reads the settings once and reads again when more reads were asked for meanwhile.
fn pull(cx: &mut Cx<'_>) {
    get_settings(cx, |cx, _, reply| {
        let was = before(cx.stores);
        let first_read = !cx.stores.settings.hydrated;
        let pulled = cx.stores.settings.pulled(reply.settings);
        let (Pulled::Done { changed } | Pulled::Again { changed }) = pulled;
        if changed {
            cx.stores.changed.insert(Changed::SETTINGS);
        }
        after(cx, was, first_read && cx.stores.settings.hydrated);
        if matches!(pulled, Pulled::Again { .. }) {
            pull(cx);
        }
    });
}

// Reloads the settings, mods switch, customization or library a backend change event touches.
pub fn settings_changed(cx: &mut Cx<'_>, payload: &Value) {
    let key = changed_setting_key(payload).map(str::to_string);
    if change_touches_settings(payload) {
        hydrate(cx);
    }
    if matches!(key.as_deref(), None | Some("modsEnabled" | "behavior.modsEnabled")) {
        mods_store::hydrate_master_enabled(cx);
    }
    match key.as_deref() {
        None => {
            customization_store::hydrate(cx, |_, _| {});
            library_store::hydrate(cx);
        }
        Some(key) if key.starts_with("games.") && key.ends_with(".voicePackLanguage") => {
            customization_store::hydrate(cx, |_, _| {});
        }
        Some(_) => {}
    }
}

// ------------ Tests ------------
// Writes and reads that overlap: a stale read or an older failed save never undoes a newer value.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    const KEY: &str = "timeFormat";

    fn remote(value: &str) -> HashMap<String, String> {
        HashMap::from([(KEY.to_string(), value.to_string())])
    }

    fn shown(store: &SettingsStore) -> &str {
        store.value(KEY)
    }

    #[test]
    fn keeps_a_written_value_when_a_stale_read_lands_during_the_write() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, true);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn keeps_a_written_value_when_a_read_from_before_the_write_lands_after_it() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, true);
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn shows_the_backends_value_when_a_write_fails_before_a_running_read_returns() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        assert!(store.settle_write(KEY, "12", n, false));
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_back_to_what_a_read_reported_during_the_write_when_the_write_then_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        let n = store.begin_write(KEY, "12");
        store.pulled(remote("24"));
        assert_eq!(shown(&store), "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn confirms_the_newest_write_when_two_successes_arrive_out_of_order() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        store.settle_write(KEY, "12", first, true);
        assert_eq!(shown(&store), "24");
        let third = store.begin_write(KEY, "system");
        store.settle_write(KEY, "system", third, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_write_twos_value_when_write_one_fails_after_write_two_succeeded() {
        let mut store = SettingsStore::default();
        let first = store.begin_write(KEY, "12");
        let second = store.begin_write(KEY, "24");
        store.settle_write(KEY, "24", second, true);
        assert!(!store.settle_write(KEY, "12", first, false));
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn rolls_a_failed_write_back_to_the_value_the_backend_last_confirmed() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn keeps_its_values_and_the_confirmed_value_when_a_read_fails() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        store.pulled(remote("24"));
        let before = store.values.clone();
        store.begin_pull();
        assert_eq!(store.pulled(HashMap::new()), Pulled::Done { changed: false });
        assert_eq!(store.values, before);
        let n = store.begin_write(KEY, "12");
        store.settle_write(KEY, "12", n, false);
        assert_eq!(shown(&store), "24");
    }

    #[test]
    fn changes_nothing_when_a_read_brings_nothing_new() {
        let mut store = SettingsStore::default();
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: true });
        store.begin_pull();
        assert_eq!(store.pulled(remote("24")), Pulled::Done { changed: false });
    }

    #[test]
    fn runs_once_more_after_a_running_read_when_asked_twice_during_it_never_overlapping() {
        let mut store = SettingsStore::default();
        assert!(store.begin_pull());
        assert!(!store.begin_pull());
        assert!(!store.begin_pull());
        assert_eq!(store.pulled(remote("24")), Pulled::Again { changed: true });
        assert!(!store.hydrated);
        assert_eq!(store.pulled(remote("12")), Pulled::Done { changed: true });
        assert!(store.hydrated && !store.hydrating);
        assert_eq!(shown(&store), "12");
    }

    #[test]
    fn a_failed_write_of_a_setting_with_no_default_and_no_read_takes_it_away() {
        let mut store = SettingsStore::default();
        let n = store.begin_write("someNewSetting", "on");
        store.settle_write("someNewSetting", "on", n, false);
        assert!(!store.values.contains_key("someNewSetting"));
        assert_eq!(store.value("timeFormat"), default_value("timeFormat").unwrap_or_default());
    }

    #[test]
    fn a_change_touches_the_settings_for_plain_and_behavior_keys_and_an_empty_payload() {
        assert!(change_touches_settings(&Value::Null));
        assert!(change_touches_settings(&json!({ "key": "" })));
        assert!(change_touches_settings(&json!({ "key": "language" })));
        assert!(change_touches_settings(&json!({ "key": "behavior.modsEnabled" })));
        assert!(!change_touches_settings(&json!({ "key": "games.wuwa.launchArgs" })));
        assert_eq!(changed_setting_key(&json!({ "key": "language" })), Some("language"));
        assert_eq!(changed_setting_key(&json!({ "key": 3 })), None);
    }

    #[test]
    fn only_a_new_interface_size_rescales() {
        let mut stores = Stores::default();
        assert!(rescales(&stores, UI_SCALE, "125"));
        assert!(!rescales(&stores, UI_SCALE, "100"));
        assert!(!rescales(&stores, KEY, "12"));
        stores.settings.begin_write(UI_SCALE, "125");
        assert!(!rescales(&stores, UI_SCALE, "125"));
        assert!(rescales(&stores, UI_SCALE, "100"));
    }

    #[test]
    fn the_time_format_reads_its_setting() {
        let mut store = SettingsStore::default();
        store.values.insert(KEY.to_string(), "12".to_string());
        assert_eq!(store.time_format(), TimeFormat::Twelve);
    }
}
