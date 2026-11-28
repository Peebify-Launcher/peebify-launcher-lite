// ------------ Scanning the Mods Folder ------------
// Reads what is actually on disk, matches it with the library file, fixes ids and renamed folders, and
// measures folder sizes in the background so the list shows up quickly.
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use super::{
    claim_game, derived_mod_id, display_name_of, folder_mod_id, is_disabled_folder, library_root_key, load_library, mod_view_json,
    read_library, size_of_meta, stored_mod_id, write_library, LIBRARY_LOCK,
};

pub(super) struct Scan {
    pub(super) mods: Vec<Value>,
    pub(super) changed: bool,
    pub(super) unmeasured: Vec<String>,
    pub(super) unreadable: Option<String>,
}

// Lists the mod folders, telling whether the listing is complete enough to prune the library.
fn list_mod_folders(mods_dir: &Path) -> (Vec<String>, bool, Option<String>) {
    let entries = match std::fs::read_dir(mods_dir) {
        Ok(entries) => entries,
        Err(e) => {
            let missing = e.kind() == std::io::ErrorKind::NotFound;
            let variant_present = mods_dir.parent().is_some_and(Path::is_dir);
            let removed = missing && variant_present;
            if !removed {
                log::warn!(
                    "mods: cannot read {} ({e}), so the library is left as it is",
                    mods_dir.display()
                );
            }
            return (Vec::new(), removed, (!missing).then(|| e.to_string()));
        }
    };
    let mut complete = true;
    let mut folders = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                if entry.path().is_dir() {
                    folders.push(entry.file_name().to_string_lossy().to_string());
                }
            }
            Err(e) => {
                log::warn!(
                    "mods: an entry in {} could not be read ({e}), so nothing is pruned this time",
                    mods_dir.display()
                );
                complete = false;
            }
        }
    }
    (folders, complete, None)
}

// Tells whether a library entry holds only an id, a manual source and a size.
fn is_placeholder_entry(entry: &Value) -> bool {
    entry.as_object().is_some_and(|map| {
        map.keys()
            .all(|k| matches!(k.as_str(), "modId" | "source" | "sizeBytes"))
    }) && entry["source"]["kind"].as_str().unwrap_or("manual") == "manual"
}

// Moves the details of folders renamed outside Peebify to their new name when the match is unambiguous.
fn rekey_renamed(map: &mut serde_json::Map<String, Value>, folders: &[String]) -> bool {
    let present: std::collections::HashSet<&str> = folders.iter().map(String::as_str).collect();
    let orphans: Vec<String> = map
        .keys()
        .filter(|key| !present.contains(key.as_str()))
        .cloned()
        .collect();
    if orphans.is_empty() {
        return false;
    }
    let key = |folder: &str| display_name_of(folder).to_ascii_lowercase();
    let mut by_name: std::collections::HashMap<String, Vec<&String>> =
        std::collections::HashMap::new();
    for folder in folders {
        by_name.entry(key(folder)).or_default().push(folder);
    }
    let mut orphan_names: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for orphan in &orphans {
        *orphan_names.entry(key(orphan)).or_default() += 1;
    }
    let mut changed = false;
    for orphan in &orphans {
        let name = key(orphan);
        if orphan_names.get(&name) != Some(&1) {
            continue;
        }
        let Some(&[target]) = by_name.get(&name).map(Vec::as_slice) else {
            continue;
        };
        let orphan_id = stored_mod_id(map.get(orphan));
        if map.get(target).is_some_and(|entry| {
            !is_placeholder_entry(entry)
                || stored_mod_id(Some(entry)).is_some_and(|id| Some(id) != orphan_id)
        }) {
            continue;
        }
        if let Some(entry) = map.remove(orphan) {
            log::info!("mods: \"{orphan}\" was renamed to \"{target}\" outside Peebify, so its details moved with it");
            map.insert(target.clone(), entry);
            changed = true;
        }
    }
    changed
}

// Gives every mod folder a unique id, keeping stored and GameBanana ids first when two collide.
fn assign_unique_ids(
    game_id: &str,
    map: &mut serde_json::Map<String, Value>,
    folders: &[String],
    listed: bool,
) -> bool {
    let mut used: std::collections::HashSet<String> = if listed {
        std::collections::HashSet::new()
    } else {
        let present: std::collections::HashSet<&str> =
            folders.iter().map(String::as_str).collect();
        map.iter()
            .filter(|(folder, _)| !present.contains(folder.as_str()))
            .filter_map(|(_, meta)| stored_mod_id(Some(meta)).map(str::to_string))
            .collect()
    };
    let mut order: Vec<&String> = folders.iter().collect();
    order.sort_by_cached_key(|folder| {
        let meta = map.get(*folder);
        (
            stored_mod_id(meta).is_none(),
            meta.is_none_or(|m| m["source"]["kind"].as_str() != Some("gamebanana")),
            is_disabled_folder(folder),
            folder.to_lowercase(),
        )
    });

    let mut changed = false;
    for folder in order {
        let stored = stored_mod_id(map.get(folder)).map(str::to_string);
        let wanted = stored
            .clone()
            .unwrap_or_else(|| derived_mod_id(game_id, display_name_of(folder)));
        let id = if used.contains(&wanted) {
            (0u32..)
                .map(|attempt| folder_mod_id(game_id, folder, attempt))
                .find(|id| !used.contains(id))
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        } else {
            wanted
        };
        if stored.as_deref() != Some(id.as_str()) {
            let entry = map
                .entry(folder.clone())
                .or_insert_with(|| json!({ "source": { "kind": "manual" } }));
            if !entry.is_object() {
                *entry = json!({ "source": { "kind": "manual" } });
            }
            entry["modId"] = Value::String(id.clone());
            changed = true;
        }
        used.insert(id);
    }
    changed
}

// Matches the Mods folder with the library, fixing ids and pruning gone folders, and lists the mods.
pub(super) fn scan_and_reconcile(game_id: &str, root: &str, mods_dir: &Path, library: &mut Value) -> Scan {
    let (folders, listed, unreadable) = list_mod_folders(mods_dir);

    let mut changed = claim_game(library, game_id, root);
    let mut unmeasured = Vec::new();
    let mut mods = Vec::with_capacity(folders.len());

    if !folders.is_empty() && !library[game_id].is_object() {
        library[game_id] = json!({});
        changed = true;
    }
    if let Some(map) = library[game_id].as_object_mut() {
        if listed && rekey_renamed(map, &folders) {
            changed = true;
        }
        changed |= assign_unique_ids(game_id, map, &folders, listed);
        for folder in &folders {
            let meta = map.get(folder);
            if size_of_meta(meta).is_none() {
                unmeasured.push(folder.clone());
            }
            mods.push(mod_view_json(game_id, folder, meta));
        }
        let before = map.len();
        if listed {
            let present: std::collections::HashSet<&str> =
                folders.iter().map(String::as_str).collect();
            map.retain(|folder, _| present.contains(folder.as_str()));
        }
        if map.len() != before {
            changed = true;
        }
    }

    mods.sort_by(|a, b| {
        let name = |v: &Value| v["name"].as_str().unwrap_or_default().to_lowercase();
        name(a).cmp(&name(b))
    });
    Scan {
        mods,
        changed,
        unmeasured,
        unreadable,
    }
}

// Returns the game's mods as found on disk without saving any library changes.
pub(super) fn scan_mods(app: &App, game_id: &str, mods_dir: &Path) -> Vec<Value> {
    let mut library = read_library(app);
    scan_and_reconcile(game_id, &library_root_key(app), mods_dir, &mut library).mods
}

static SIZING: parking_lot::Mutex<Option<std::collections::HashSet<String>>> =
    parking_lot::Mutex::new(None);

pub(super) static SIZING_FAILED: parking_lot::Mutex<std::collections::BTreeSet<String>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

// Measures mod folder sizes off the main thread and saves them, running at most once per game at a time.
pub(super) fn fill_sizes_in_background(app: &App, game_id: &str, mods_dir: PathBuf, folders: Vec<String>) {
    if SIZING_FAILED.lock().contains(game_id) {
        return;
    }
    {
        let mut sizing = SIZING.lock();
        let set = sizing.get_or_insert_with(std::collections::HashSet::new);
        if !set.insert(game_id.to_string()) {
            return;
        }
    }
    let app = app.clone();
    let game_id = game_id.to_string();
    let root = library_root_key(&app);
    host::spawn(async move {
        let walked = folders.clone();
        let sizes: Vec<(String, u64)> = host::spawn_blocking(move || {
            walked
                .iter()
                .map(|folder| (folder.clone(), super::fs_util::directory_size(&mods_dir.join(folder))))
                .collect()
        })
        .await
        .unwrap_or_default();

        let mut stale = false;
        let saved = 'save: {
            let _guard = LIBRARY_LOCK.lock();
            if library_root_key(&app) != root {
                log::info!("mods: the tools folder changed while sizing {game_id}'s mods, so the sizes are dropped");
                stale = true;
                break 'save false;
            }
            let mut library = match load_library(&app) {
                Ok(library) => library,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    break 'save false;
                }
            };
            if !library[game_id.as_str()].is_object() {
                library[game_id.as_str()] = json!({});
            }
            if let Some(map) = library[game_id.as_str()].as_object_mut() {
                for (folder, size) in sizes {
                    match map.get_mut(&folder).and_then(Value::as_object_mut) {
                        Some(entry) => {
                            entry.insert("sizeBytes".to_string(), json!(size));
                        }
                        None => {
                            map.insert(
                                folder.clone(),
                                json!({
                                    "source": { "kind": "manual" },
                                    "sizeBytes": size,
                                }),
                            );
                        }
                    }
                }
            }
            match write_library(&app, &library) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    false
                }
            }
        };
        if !saved && !stale {
            SIZING_FAILED.lock().insert(game_id.clone());
        }
        if let Some(set) = SIZING.lock().as_mut() {
            set.remove(&game_id);
        }
        if saved {
            let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
        }
    });
}

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util;
    use super::*;
    use super::super::tests::scratch;

    fn comparable_path(path: &Path) -> String {
        fs_util::normalize_path(&path.to_string_lossy())
    }

    fn gb_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "gamebanana", "gbModId": 1, "gbFileId": 2 }, "installedAt": "x" })
    }

    #[test]
    fn a_folder_renamed_outside_peebify_keeps_its_details() {
        let folders = vec!["DISABLED Ellen".to_string()];
        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        assert!(rekey_renamed(&mut map, &folders));
        assert_eq!(map["DISABLED Ellen"]["modId"], "u1");
        assert!(!map.contains_key("Ellen"));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert(
            "ellen".into(),
            json!({ "source": { "kind": "manual" }, "sizeBytes": 4 }),
        );
        assert!(rekey_renamed(&mut map, &["ellen".to_string()]));
        assert_eq!(map["ellen"]["modId"], "u1");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert(
            "DISABLED Ellen".into(),
            json!({ "modId": "d", "source": { "kind": "manual" }, "sizeBytes": 4 }),
        );
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));
        assert_eq!(map["DISABLED Ellen"]["modId"], "d");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert("DISABLED Ellen".into(), gb_entry("u2"));
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        let two = vec!["DISABLED Ellen".to_string(), "DISABLED_Ellen".to_string()];
        assert!(!rekey_renamed(&mut map, &two));
    }

    #[test]
    fn an_unreachable_mods_folder_leaves_the_library_alone() {
        let dir = scratch("unreachable");
        let root = comparable_path(&dir);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let offline = dir.join("unplugged").join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &offline, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        let not_installed = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        std::fs::write(&not_installed, b"not a folder").unwrap();
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_some());
        assert!(library["genshin"]["Ellen"].is_object());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_mods_folder_prunes_the_library() {
        let dir = scratch("deleted-mods");
        let root = comparable_path(&dir);
        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let deleted = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &deleted, &mut library);
        assert!(scan.changed);
        assert!(library["genshin"]["Ellen"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_tools_folder_leaves_the_old_ones_library_alone() {
        let dir = scratch("root-change");
        let old_root = dir.join("old");
        let new_root = dir.join("new");
        let (old_key, new_key) = (comparable_path(&old_root), comparable_path(&new_root));
        std::fs::create_dir_all(old_root.join("gimi").join("Mods").join("Ellen")).unwrap();
        std::fs::create_dir_all(new_root.join("gimi").join("Mods")).unwrap();

        let mut library = json!({ "genshin": { "Ellen": gb_entry("u1") } });
        let old_mods = old_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert!(scan.changed);
        assert_eq!(library["_roots"]["genshin"], old_key.as_str());
        assert_eq!(scan.mods[0]["modId"], "u1");

        let new_mods = new_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &new_key, &new_mods, &mut library);
        assert!(scan.mods.is_empty());
        assert!(library["genshin"]["Ellen"].is_null());
        assert_eq!(library["_parked"]["genshin"][old_key.as_str()]["Ellen"]["modId"], "u1");

        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert_eq!(scan.mods[0]["modId"], "u1");
        assert_eq!(scan.mods[0]["source"]["kind"], "gamebanana");
        assert_eq!(library["genshin"]["Ellen"]["modId"], "u1");
        assert!(library.get("_parked").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn manual_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "manual" }, "sizeBytes": 1 })
    }

    fn ids_by_folder(scan: &Scan) -> std::collections::BTreeMap<String, String> {
        scan.mods
            .iter()
            .map(|m| {
                (
                    m["folderName"].as_str().unwrap().to_string(),
                    m["modId"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn mods_dir_with(name: &str, folders: &[&str]) -> (PathBuf, String, PathBuf) {
        let dir = scratch(name);
        let mods = dir.join("gimi").join("Mods");
        for folder in folders {
            std::fs::create_dir_all(mods.join(folder)).unwrap();
        }
        let root = comparable_path(&dir);
        (dir, root, mods)
    }

    #[test]
    fn folders_that_differ_only_by_disabled_get_their_own_ids() {
        let (dir, root, mods) = mods_dir_with("unique-ids", &["Keqing", "DISABLED_Keqing"]);
        let mut library = json!({ "_roots": { "genshin": root } });

        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_ne!(ids["Keqing"], ids["DISABLED_Keqing"]);
        assert_eq!(ids["Keqing"], derived_mod_id("genshin", "Keqing"));
        assert!(scan.changed);
        assert_eq!(
            library["genshin"]["DISABLED_Keqing"]["modId"],
            ids["DISABLED_Keqing"].as_str()
        );

        let mut unsaved = json!({ "_roots": { "genshin": root } });
        let again = scan_and_reconcile("genshin", &root, &mods, &mut unsaved);
        assert_eq!(ids_by_folder(&again), ids);
        let stored = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert_eq!(ids_by_folder(&stored), ids);
        assert!(!stored.changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shared_stored_id_is_split_once() {
        let (dir, root, mods) = mods_dir_with(
            "split-ids",
            &["Keqing", "DISABLED Keqing", "Raiden", "DISABLED Raiden", "Ellen"],
        );
        let shared = derived_mod_id("genshin", "Keqing");
        let original = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry(&shared),
                "DISABLED Keqing": manual_entry(&shared),
                "Raiden": manual_entry(&shared),
                "DISABLED Raiden": manual_entry(&shared),
                "Ellen": gb_entry("u1"),
            },
        });

        let mut library = original.clone();
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["Keqing"], shared);
        assert_eq!(ids["Ellen"], "u1");
        assert_ne!(ids["DISABLED Keqing"], shared);
        assert_ne!(ids["Raiden"], shared);
        assert_ne!(ids["Raiden"], ids["DISABLED Keqing"]);
        assert_ne!(ids["DISABLED Raiden"], shared);
        assert_ne!(ids["DISABLED Raiden"], ids["Raiden"]);
        assert!(scan.changed);

        let after = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert!(!after.changed);
        assert_eq!(ids_by_folder(&after), ids);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gamebanana_id_is_never_the_one_replaced() {
        let (dir, root, mods) =
            mods_dir_with("gb-keeps-id", &["Keqing", "DISABLED Keqing", "Ellen"]);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry("u1"),
                "DISABLED Keqing": gb_entry("u1"),
                "Ellen": manual_entry("u1"),
            },
        });
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["DISABLED Keqing"], "u1");
        assert_ne!(ids["Keqing"], "u1");
        assert_ne!(ids["Ellen"], "u1");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
