// ------------ Interface State ------------
// What the interface keeps between runs that is not a setting: the last game and the download history, in
// ui-state.json in the data folder. Wiping launcher data deletes it.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use serde_json::{Map, Value};

use super::{fs_util, host};

pub(crate) const FILE_NAME: &str = "ui-state.json";
const LIST_CAP: usize = 20;

#[derive(Clone, Copy)]
enum Shape {
    Text,
    KeepFirst,
}

const KEYS: [(&str, Shape); 2] = [("activeGame", Shape::Text), ("downloadHistory", Shape::KeepFirst)];

// Checks a value against its key's shape and caps lists at their limit, or refuses unknown keys.
fn fit(key: &str, value: Value) -> Option<Value> {
    let (_, shape) = KEYS.iter().find(|(name, _)| *name == key)?;
    match (shape, value) {
        (Shape::Text, Value::String(text)) => Some(Value::String(text)),
        (Shape::KeepFirst, Value::Array(mut items)) => {
            items.truncate(LIST_CAP);
            Some(Value::Array(items))
        }
        _ => None,
    }
}

// Reads the stored state, dropping keys that do not fit, and starts empty when the file is unreadable.
fn load(path: &Path) -> Map<String, Value> {
    match fs_util::read_json_store(path) {
        Ok(Some(Value::Object(stored))) => stored
            .into_iter()
            .filter_map(|(key, value)| fit(&key, value).map(|value| (key, value)))
            .collect(),
        Ok(_) => Map::new(),
        Err(e) => {
            log::warn!("[ui-state] {e}, so the interface starts from its defaults");
            Map::new()
        }
    }
}

// ------------ The Store ------------
// A change is kept in memory at once and marked unsaved; the file is written later, off the interface's thread.

struct Store {
    dir: Option<PathBuf>,
    values: Option<Map<String, Value>>,
    unsaved: bool,
}

impl Store {
    // Makes an empty store with no data folder yet.
    const fn new() -> Self {
        Self { dir: None, values: None, unsaved: false }
    }

    // Points the store at a data folder and forgets what was loaded from the old one.
    fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
        self.values = None;
        self.unsaved = false;
    }

    // Gives the state file's path, or nothing before the data folder is known.
    fn path(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(FILE_NAME))
    }

    // Gives the in-memory values, loading them from disk on first use.
    fn values(&mut self) -> &mut Map<String, Value> {
        let path = self.path();
        self.values
            .get_or_insert_with(|| path.map(|path| load(&path)).unwrap_or_default())
    }

    // Gives the stored value for a key, if any.
    fn get(&mut self, key: &str) -> Option<Value> {
        self.values().get(key).cloned()
    }

    // Stores a value in memory and tells whether a save is now needed, refusing wrong shapes.
    fn put(&mut self, key: &str, value: Value) -> Result<bool, String> {
        let value = fit(key, value)
            .ok_or_else(|| format!("{key} is not interface state, or its value has the wrong shape"))?;
        let values = self.values();
        if values.get(key) == Some(&value) {
            return Ok(false);
        }
        values.insert(key.to_string(), value);
        self.unsaved = self.dir.is_some();
        Ok(self.unsaved)
    }

    // Gives the file path and bytes to write when there are unsaved changes, clearing the mark.
    fn unsaved_file(&mut self) -> Option<(PathBuf, Vec<u8>)> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        let path = self.path()?;
        match serde_json::to_vec_pretty(self.values()) {
            Ok(bytes) => Some((path, bytes)),
            Err(e) => {
                log::warn!("[ui-state] Could not write the interface state: {e}");
                None
            }
        }
    }

    // Empties the state and deletes the state file and its leftover temporary copies.
    fn wipe(&mut self) {
        self.values = Some(Map::new());
        self.unsaved = false;
        let Some(dir) = &self.dir else {
            return;
        };
        let leftovers = format!("{FILE_NAME}.");
        let files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                name == FILE_NAME || name.starts_with(&leftovers)
            })
            .map(|entry| entry.path())
            .collect();
        for file in files {
            if let Err(e) = std::fs::remove_file(&file) {
                log::warn!("[ui-state] Could not delete {}: {e}", file.display());
            }
        }
    }
}

// Writes the state file atomically when there is something to write.
fn write(file: Option<(PathBuf, Vec<u8>)>) {
    if let Some((path, bytes)) = file {
        if let Err(e) = fs_util::write_atomic(&path, &bytes) {
            log::warn!("[ui-state] Could not keep the interface state: {e}");
        }
    }
}

// ------------ Saving ------------
// One write is queued at a time on the backend's blocking pool and takes whatever is newest when it runs; the exit
// writes what is left before the launcher ends.

static STORE: Mutex<Store> = Mutex::new(Store::new());
static WRITING: Mutex<()> = Mutex::new(());
static QUEUED: AtomicBool = AtomicBool::new(false);

// Runs the queued save and lets the next change queue another.
fn write_queued() {
    QUEUED.store(false, Ordering::SeqCst);
    flush();
}

// Sets the data folder the interface state lives in.
pub fn set_dir(dir: PathBuf) {
    STORE.lock().set_dir(dir);
}

// Gives the saved interface value for a key, if any.
pub fn get(key: &str) -> Option<Value> {
    STORE.lock().get(key)
}

// Keeps a value and queues one background save when it changed.
pub fn put(key: &str, value: Value) {
    match STORE.lock().put(key, value) {
        Ok(true) if !QUEUED.swap(true, Ordering::SeqCst) => {
            host::spawn_blocking(write_queued);
        }
        Ok(_) => {}
        Err(e) => log::warn!("[ui-state] Could not keep {key}: {e}"),
    }
}

// Writes any unsaved interface state now, one writer at a time.
pub fn flush() {
    let _turn = WRITING.lock();
    let file = STORE.lock().unsaved_file();
    write(file);
}

// Clears all interface state from memory and disk.
pub fn wipe() {
    let _turn = WRITING.lock();
    STORE.lock().wipe();
    log::info!("[ui-state] Interface state cleared");
}

// ------------ Interface State Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;
    use crate::backend::system::fs_util::TempDir;
    use super::*;

    fn store_in(dir: &TempDir) -> Store {
        let mut store = Store::new();
        store.set_dir(dir.path().to_path_buf());
        store
    }

    fn put_and_save(store: &mut Store, key: &str, value: Value) {
        store.put(key, value).unwrap();
        write(store.unsaved_file());
    }

    fn on_disk(dir: &TempDir) -> Value {
        serde_json::from_slice(&std::fs::read(dir.path().join(FILE_NAME)).unwrap()).unwrap()
    }

    #[test]
    fn a_put_is_saved_and_read_back_by_the_next_run() {
        let dir = TempDir::new("ui-state-roundtrip");
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeGame"), None);
        put_and_save(&mut store, "activeGame", json!("zzz"));
        assert_eq!(on_disk(&dir), json!({ "activeGame": "zzz" }));
        assert!(!dir.path().join(format!("{FILE_NAME}.tmp")).exists());

        let mut next = store_in(&dir);
        assert_eq!(next.get("activeGame"), Some(json!("zzz")));
        put_and_save(&mut next, "activeGame", json!("wuwa"));
        assert_eq!(store_in(&dir).get("activeGame"), Some(json!("wuwa")));
    }

    #[test]
    fn a_put_stays_in_memory_until_it_is_written_and_is_written_once() {
        let dir = TempDir::new("ui-state-unsaved");
        let mut store = store_in(&dir);
        assert_eq!(store.put("activeGame", json!("hsr")), Ok(true));
        assert_eq!(store.get("activeGame"), Some(json!("hsr")));
        assert!(!dir.path().join(FILE_NAME).exists());
        assert_eq!(store.put("activeGame", json!("hsr")), Ok(false));
        assert!(store.unsaved_file().is_some());
        assert!(store.unsaved_file().is_none());
        let mut memory_only = Store::new();
        assert_eq!(memory_only.put("activeGame", json!("hsr")), Ok(false));
        assert!(memory_only.unsaved_file().is_none());
    }

    #[test]
    fn unknown_keys_and_wrong_shapes_are_refused() {
        let dir = TempDir::new("ui-state-refused");
        let mut store = store_in(&dir);
        assert!(store.put("lastPage", json!("wuwa")).is_err());
        assert!(store.put("activeView", json!("mods")).is_err());
        assert!(store.put("activeGame", json!(["wuwa"])).is_err());
        assert!(store.put("downloadHistory", json!("x")).is_err());
        assert_eq!(store.get("lastPage"), None);
        assert!(store.unsaved_file().is_none());
        assert!(!dir.path().join(FILE_NAME).exists());
    }

    #[test]
    fn the_history_keeps_its_newest_twenty() {
        let dir = TempDir::new("ui-state-caps");
        let mut store = store_in(&dir);
        let numbers: Vec<Value> = (0..25).map(|n| json!(n)).collect();
        put_and_save(&mut store, "downloadHistory", Value::Array(numbers));

        let history = store.get("downloadHistory").unwrap();
        assert_eq!(history, Value::Array((0..20).map(|n| json!(n)).collect()));
        assert_eq!(on_disk(&dir)["downloadHistory"], history);
    }

    #[test]
    fn a_file_edited_by_hand_or_by_an_older_launcher_loses_unknown_keys_and_is_capped() {
        let dir = TempDir::new("ui-state-load");
        let long: Vec<String> = (0..30).map(|n| format!("job-{n}")).collect();
        dir.write(
            FILE_NAME,
            json!({ "activeView": "settings", "activeGame": 3, "junk": true, "downloadHistory": long })
                .to_string()
                .as_bytes(),
        );
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeView"), None);
        assert_eq!(store.get("activeGame"), None);
        assert_eq!(store.get("junk"), None);
        let history = store.get("downloadHistory").unwrap();
        assert_eq!(history.as_array().map(Vec::len), Some(20));
        assert_eq!(history[0], json!("job-0"));
        put_and_save(&mut store, "activeGame", json!("zzz"));
        assert!(on_disk(&dir).get("activeView").is_none());
    }

    #[test]
    fn a_damaged_file_starts_empty_and_is_replaced_on_the_next_write() {
        let dir = TempDir::new("ui-state-damaged");
        dir.write(FILE_NAME, b"{\"activeGame\":");
        let mut store = store_in(&dir);
        assert_eq!(store.get("activeGame"), None);
        put_and_save(&mut store, "activeGame", json!("wuwa"));
        assert_eq!(on_disk(&dir), json!({ "activeGame": "wuwa" }));
    }

    #[test]
    fn a_wipe_clears_memory_every_file_of_the_state_and_what_was_not_written_yet() {
        let dir = TempDir::new("ui-state-wipe");
        let mut store = store_in(&dir);
        put_and_save(&mut store, "activeGame", json!("wuwa"));
        store.put("downloadHistory", json!([1])).unwrap();
        dir.write(&format!("{FILE_NAME}.tmp"), b"{}");
        dir.write(&format!("{FILE_NAME}.corrupt-1"), b"{");
        dir.write("launcher-config.json", b"{}");

        store.wipe();
        assert!(store.unsaved_file().is_none());

        assert_eq!(store.get("activeGame"), None);
        let listing = || -> Vec<String> {
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        };
        let wanted = vec!["launcher-config.json".to_string()];
        let mut left = listing();
        for _ in 0..50 {
            if left == wanted {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            left = listing();
        }
        assert_eq!(left, wanted);
        assert_eq!(store_in(&dir).get("activeGame"), None);
    }

    #[test]
    fn without_a_folder_the_state_lives_in_memory_only() {
        let mut store = Store::new();
        store.put("activeGame", json!("zzz")).unwrap();
        assert_eq!(store.get("activeGame"), Some(json!("zzz")));
        store.wipe();
        assert_eq!(store.get("activeGame"), None);
    }
}
