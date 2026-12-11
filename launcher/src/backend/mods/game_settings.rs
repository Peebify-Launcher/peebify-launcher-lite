// ------------ Game Settings For Mods ------------
// Changes the few in-game settings that break modded characters, just before a modded launch.
// Each game names the set it needs with mods.gameSettings in its profile, and each has a switch to leave them alone.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::backend::system::fs_util;

const ENABLED_KEY: &str = "modGameSettings";
const WOUNDED_FX_KEY: &str = "modNoWoundedFx";

pub struct Toggle {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

// Returns which game's settings set a profile asks for, or nothing when it needs none.
fn kind(profile: &Value) -> Option<&str> {
    profile.get("mods")?.get("gameSettings")?.as_str()
}

// Returns the switches the Mods page shows for a game's settings changes, empty when it has none.
pub fn toggles(profile: &Value) -> Vec<Toggle> {
    let main = |description: &'static str| Toggle {
        key: ENABLED_KEY,
        label: "Adjust game settings for mods",
        description,
    };
    match kind(profile) {
        Some("genshin") => vec![main(
            "Turns Dynamic Character Resolution off before each modded launch. Modded characters render wrong while it is on.",
        )],
        Some("zzz") => vec![main(
            "Sets Character Quality to High and turns High-Precision Character Animation off before each modded launch. Mods only render with those settings.",
        )],
        Some("wuwa") => vec![
            main(
                "Keeps modded characters from switching to the plain model at a distance and turns ray tracing off, which does not work with mods.",
            ),
            Toggle {
                key: WOUNDED_FX_KEY,
                label: "Turn off the wounded effect",
                description: "The textures of most mods break after a few hits while the wounded effect is on. Leave this off if you use a mod that removes the effect.",
            },
        ],
        _ => Vec::new(),
    }
}

// Returns each of a game's settings switches with its default of on.
pub fn defaults(profile: &Value) -> Vec<(&'static str, Value)> {
    toggles(profile).iter().map(|t| (t.key, json!(true))).collect()
}

// Returns a game's settings switches with their labels and current values for the page.
pub fn status(profile: &Value, config: &crate::backend::system::config::LauncherConfig, game_id: &str) -> Value {
    Value::Array(
        toggles(profile)
            .iter()
            .map(|t| {
                json!({
                    "key": t.key,
                    "label": t.label,
                    "description": t.description,
                    "value": config.get(&format!("games.{game_id}.{}", t.key)) != Value::Bool(false),
                })
            })
            .collect(),
    )
}

// Changes the game's own settings for mods before a modded launch, unless the user turned it off.
pub fn apply(
    profile: &Value,
    config: &crate::backend::system::config::LauncherConfig,
    game_id: &str,
    install_root: &Path,
    executable: &Path,
) -> Result<(), String> {
    let on = |key: &str| config.get(&format!("games.{game_id}.{key}")) != Value::Bool(false);
    if !on(ENABLED_KEY) {
        return Ok(());
    }
    match kind(profile) {
        Some("genshin") => genshin::apply(),
        Some("wuwa") => wuwa::apply(install_root, on(WOUNDED_FX_KEY)),
        Some("zzz") => match executable.parent() {
            Some(dir) => zzz::apply(dir),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

// Writes JSON text with every non-ASCII character escaped, the way the game stores it.
fn ascii_json(value: &Value) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

// ------------ Genshin Impact ------------
// Dynamic Character Resolution lives in a JSON registry value whose graphics parts are JSON strings of their own.
mod genshin {
    use serde_json::{json, Value};
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY};
    use winreg::{RegKey, RegValue};

    const KEYS: [&str; 2] = [r"SOFTWARE\miHoYo\Genshin Impact", r"SOFTWARE\miHoYo\原神"];
    const VALUE: &str = "GENERAL_DATA_h2389025596";
    const DCR: i64 = 21;
    const ITEM_VERSION: &str = "OSRELWin5.0.0";
    const NOT_STARTED: &str =
        "Genshin Impact has no saved graphics settings yet. Start it once, then launch with mods again.";

    // Turns Dynamic Character Resolution off in Genshin's registry settings, failing if never started.
    pub fn apply() -> Result<(), String> {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let key = KEYS
            .iter()
            .find_map(|path| hkcu.open_subkey_with_flags(path, KEY_READ | KEY_SET_VALUE).ok())
            .ok_or(NOT_STARTED)?;
        let raw = key.get_raw_value(VALUE).map_err(|_| NOT_STARTED)?;
        if raw.vtype != REG_BINARY {
            return Err("Genshin Impact's graphics settings are in a format Peebify doesn't know.".into());
        }
        let end = raw.bytes.iter().position(|b| *b == 0).unwrap_or(raw.bytes.len());
        let mut settings: Value = serde_json::from_slice(&raw.bytes[..end])
            .map_err(|_| "Genshin Impact's graphics settings could not be read.".to_string())?;
        if !turn_off_dcr(&mut settings)? {
            return Ok(());
        }
        let mut bytes = super::ascii_json(&settings).into_bytes();
        bytes.push(0);
        key.set_raw_value(VALUE, &RegValue { bytes: bytes.into(), vtype: REG_BINARY })
            .map_err(|e| format!("Could not save Genshin Impact's graphics settings ({e})."))?;
        log::info!("mods: turned Genshin Impact's Dynamic Character Resolution off");
        Ok(())
    }

    // Reads a settings part that is stored as JSON text inside the JSON value.
    fn nested(settings: &Value, key: &str) -> Result<Value, String> {
        settings
            .get(key)
            .and_then(Value::as_str)
            .and_then(|text| serde_json::from_str(text).ok())
            .ok_or_else(|| format!("Genshin Impact's graphics settings have no readable {key}."))
    }

    // Returns a named list inside the graphics settings, or an error when it is missing.
    fn list<'a>(value: &'a mut Value, key: &str) -> Result<&'a mut Vec<Value>, String> {
        value
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("Genshin Impact's graphics settings have no {key} list."))
    }

    // Sets Dynamic Character Resolution off in both settings parts, telling whether anything changed.
    pub(super) fn turn_off_dcr(settings: &mut Value) -> Result<bool, String> {
        let mut graphics = nested(settings, "graphicsData")?;
        let mut perf = nested(settings, "globalPerfData")?;
        let mut changed = false;

        let grades = list(&mut graphics, "customVolatileGrades")?;
        match grades.iter_mut().find(|entry| entry["key"] == DCR) {
            Some(entry) if entry["value"] == 2 => {
                entry["value"] = json!(1);
                changed = true;
            }
            Some(_) => {}
            None => {
                grades.push(json!({ "key": DCR, "value": 1 }));
                changed = true;
            }
        }

        let items = list(&mut perf, "saveItems")?;
        match items.iter_mut().find(|entry| entry["entryType"] == DCR) {
            Some(entry) if entry["index"] == 1 => {
                entry["index"] = json!(0);
                entry["itemVersion"] = json!(ITEM_VERSION);
                changed = true;
            }
            Some(_) => {}
            None => {
                items.push(json!({ "entryType": DCR, "index": 0, "itemVersion": ITEM_VERSION }));
                changed = true;
            }
        }

        if changed {
            settings["graphicsData"] = Value::String(super::ascii_json(&graphics));
            settings["globalPerfData"] = Value::String(super::ascii_json(&perf));
        }
        Ok(changed)
    }
}

// ------------ Wuthering Waves ------------
// The mesh LOD distance is an engine console variable in UserEngine.ini; ray tracing and the wounded effect are rows
// in the LocalStorage database.
mod wuwa {
    use std::path::Path;

    const SECTION: &str = "ConsoleVariables";
    const LOD_KEY: &str = "r.Kuro.SkeletalMesh.DistanceLODBaseFOV";
    const LOD_VALUE: &str = "165";
    const RAY_TRACING: [&str; 3] = ["RayTracing", "RayTracedReflection", "RayTracedGI"];
    const WOUNDED_FX: &str = "SkinDamageMode";

    // Sets the mesh LOD distance and turns ray tracing and, if asked, the wounded effect off.
    pub fn apply(root: &Path, no_wounded_fx: bool) -> Result<(), String> {
        let client = root.join("Client");
        let user_engine = client.join("Config").join("UserEngine.ini");
        let text = std::fs::read_to_string(&user_engine).unwrap_or_default();
        let updated = set_option(&text, SECTION, LOD_KEY, LOD_VALUE);
        if updated != text {
            if let Some(dir) = user_engine.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
            }
            super::fs_util::write_atomic(&user_engine, updated.as_bytes())?;
            log::info!("mods: set {LOD_KEY}={LOD_VALUE} in UserEngine.ini");
        }

        let engine = client.join("Saved").join("Config").join("WindowsNoEditor").join("Engine.ini");
        if let Ok(text) = std::fs::read_to_string(&engine) {
            let updated = remove_option(&text, SECTION, LOD_KEY);
            if updated != text {
                super::fs_util::write_atomic(&engine, updated.as_bytes())?;
                log::info!("mods: removed a conflicting {LOD_KEY} from Engine.ini");
            }
        }

        let database = client.join("Saved").join("LocalStorage").join("LocalStorage.db");
        if database.is_file() {
            let mut values: Vec<(&str, &str)> = RAY_TRACING.iter().map(|key| (*key, "0")).collect();
            if no_wounded_fx {
                values.push((WOUNDED_FX, "0"));
            }
            set_rows(&database, &values)?;
        }
        Ok(())
    }

    // Returns the section name when an ini line is a section header.
    fn header(line: &str) -> Option<&str> {
        let rest = line.trim().strip_prefix('[')?;
        Some(rest[..rest.find(']')?].trim())
    }

    // Returns the key of an ini line, or nothing for comments and lines without a value.
    fn key_of(line: &str) -> Option<&str> {
        let trimmed = line.trim();
        if trimmed.starts_with(';') || trimmed.starts_with('#') {
            return None;
        }
        Some(trimmed.split_once('=')?.0.trim())
    }

    // Finds where a named ini section starts and where the next one begins.
    fn section_range(lines: &[String], section: &str) -> Option<(usize, usize)> {
        let start = lines
            .iter()
            .position(|l| header(l).is_some_and(|name| name.eq_ignore_ascii_case(section)))?;
        let end = lines[start + 1..]
            .iter()
            .position(|l| header(l).is_some())
            .map_or(lines.len(), |offset| start + 1 + offset);
        Some((start, end))
    }

    // Joins ini lines with the line ending the original text used, ending with a line break.
    fn join(lines: Vec<String>, original: &str) -> String {
        let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
        let mut out = lines.join(newline);
        if !out.is_empty() {
            out.push_str(newline);
        }
        out
    }

    // Sets one option in an ini section, removing duplicates and adding the section when missing.
    pub(super) fn set_option(text: &str, section: &str, key: &str, value: &str) -> String {
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let entry = format!("{key}={value}");
        match section_range(&lines, section) {
            Some((start, end)) => {
                let matching: Vec<usize> = (start + 1..end)
                    .filter(|&i| key_of(&lines[i]).is_some_and(|k| k.eq_ignore_ascii_case(key)))
                    .collect();
                match matching.split_first() {
                    Some((&first, rest)) => {
                        lines[first] = entry;
                        for &i in rest.iter().rev() {
                            lines.remove(i);
                        }
                    }
                    None => lines.insert(start + 1, entry),
                }
            }
            None => {
                if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{section}]"));
                lines.push(entry);
            }
        }
        join(lines, text)
    }

    // Removes every copy of an option from an ini section, giving the text unchanged when none was there.
    pub(super) fn remove_option(text: &str, section: &str, key: &str) -> String {
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let Some((start, end)) = section_range(&lines, section) else {
            return text.to_string();
        };
        let before = lines.len();
        let mut i = end;
        while i > start + 1 {
            i -= 1;
            if key_of(&lines[i]).is_some_and(|k| k.eq_ignore_ascii_case(key)) {
                lines.remove(i);
            }
        }
        if lines.len() == before {
            return text.to_string();
        }
        join(lines, text)
    }

    // Writes settings rows into the game's LocalStorage database, skipping it when the table is missing.
    pub(super) fn set_rows(database: &Path, values: &[(&str, &str)]) -> Result<(), String> {
        let failed = |e: rusqlite::Error| format!("Could not update the Wuthering Waves settings database ({e}).");
        let connection = rusqlite::Connection::open(database).map_err(failed)?;
        connection.busy_timeout(super::Duration::from_secs(3)).map_err(failed)?;
        let has_table: bool = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'LocalStorage'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .map_err(failed)?;
        if !has_table {
            return Ok(());
        }
        for (key, value) in values {
            let current: Option<String> = connection
                .query_row("SELECT value FROM LocalStorage WHERE key = ?1", [key], |row| row.get(0))
                .ok();
            match current.as_deref() {
                Some(existing) if existing == *value => continue,
                Some(_) => connection
                    .execute("UPDATE LocalStorage SET value = ?1 WHERE key = ?2", [value, key])
                    .map_err(failed)?,
                None => connection
                    .execute("INSERT INTO LocalStorage (key, value) VALUES (?1, ?2)", [key, value])
                    .map_err(failed)?,
            };
            log::info!("mods: set Wuthering Waves' {key} to {value}");
        }
        Ok(())
    }
}

// ------------ Zenless Zone Zero ------------
// GENERAL_DATA.bin is a BinaryFormatter string wrapped around an XOR-encoded JSON text, written in the game's own
// JSON layout. The encoding is checked by decoding the result again before the file is replaced.
mod zzz {
    use std::path::Path;

    use serde_json::{json, Map, Value};

    const MAGIC: [u8; 29] = [
        85, 110, 209, 150, 116, 209, 131, 206, 149, 110, 103, 105, 110, 208, 181, 46, 71, 208, 176, 109, 101, 206,
        159, 98, 106, 101, 209, 129, 116,
    ];
    const HEADER: [u8; 22] = [0, 1, 0, 0, 0, 255, 255, 255, 255, 1, 0, 0, 0, 0, 0, 0, 0, 6, 1, 0, 0, 0];
    const FOOTER: u8 = 11;
    const INDENT: &str = "    ";
    const NEWLINE: &str = "\r\n";
    const SETTINGS: [(&str, i64); 3] = [("3", 3), ("13162", 0), ("99", 1)];

    // Sets the character quality options in the settings file, keeping a one-time backup first.
    pub fn apply(game_dir: &Path) -> Result<(), String> {
        let path = game_dir
            .join("ZenlessZoneZero_Data")
            .join("Persistent")
            .join("LocalStorage")
            .join("GENERAL_DATA.bin");
        let Ok(bytes) = std::fs::read(&path) else {
            return Ok(());
        };
        let unreadable = |_| "Zenless Zone Zero's settings file is in a format Peebify doesn't know.".to_string();
        let text = decode(&bytes)?;
        let mut settings: Value = serde_json::from_slice(&text).map_err(unreadable)?;
        if !set_system_settings(&mut settings)? {
            return Ok(());
        }
        let encoded = encode(game_json(&settings).as_bytes());
        let check: Value = serde_json::from_slice(&decode(&encoded)?).map_err(unreadable)?;
        if check != settings {
            return Err("Peebify could not write Zenless Zone Zero's settings safely, so it left them alone.".into());
        }
        let backup = path.with_file_name("GENERAL_DATA.bin.bak");
        if !backup.exists() {
            let _ = std::fs::write(&backup, &bytes);
        }
        super::fs_util::write_atomic(&path, &encoded)?;
        log::info!("mods: set Zenless Zone Zero's character quality for mods");
        Ok(())
    }

    // Tells whether a byte position carries a shift flag in the settings file encoding.
    fn evil(index: usize) -> bool {
        MAGIC[index % MAGIC.len()] & 0xC0 == 0xC0
    }

    // Unwraps and decodes the settings file into its JSON text, failing on a damaged or new format.
    pub(super) fn decode(bytes: &[u8]) -> Result<Vec<u8>, String> {
        let broken = || "Zenless Zone Zero's settings file is damaged or in a new format.".to_string();
        if !bytes.starts_with(&HEADER) {
            return Err(broken());
        }
        let mut at = HEADER.len();
        let mut length = 0usize;
        for shift in (0..35).step_by(7) {
            let byte = *bytes.get(at).ok_or_else(broken)?;
            at += 1;
            length |= ((byte & 0x7F) as usize) << shift;
            if byte & 0x80 == 0 {
                break;
            }
        }
        let data = bytes.get(at..at + length).ok_or_else(broken)?;
        if bytes.get(at + length) != Some(&FOOTER) {
            return Err(broken());
        }
        let mut out = Vec::with_capacity(length);
        let mut shifted = false;
        for (i, byte) in data.iter().enumerate() {
            let ch = byte ^ MAGIC[i % MAGIC.len()];
            if evil(i) {
                shifted = ch != 0;
            } else {
                out.push(if std::mem::take(&mut shifted) { ch.wrapping_add(0x40) } else { ch });
            }
        }
        Ok(out)
    }

    // Encodes JSON text and wraps it the way the game writes its settings file.
    pub(super) fn encode(content: &[u8]) -> Vec<u8> {
        let mut data = Vec::with_capacity(content.len() * 2);
        let mut i = 0usize;
        for &byte in content {
            let mut ch = byte;
            if evil(i) {
                let flag = if ch > 0x40 {
                    ch -= 0x40;
                    1
                } else {
                    0
                };
                data.push(flag ^ MAGIC[i % MAGIC.len()]);
                i += 1;
            }
            data.push(ch ^ MAGIC[i % MAGIC.len()]);
            i += 1;
        }
        let mut out = HEADER.to_vec();
        let mut length = data.len();
        while length >= 0x80 {
            out.push((length as u8 & 0x7F) | 0x80);
            length >>= 7;
        }
        out.push(length as u8);
        out.extend_from_slice(&data);
        out.push(FOOTER);
        out
    }

    // Sets the character quality entries in the settings map, adding missing ones, telling whether it changed.
    pub(super) fn set_system_settings(settings: &mut Value) -> Result<bool, String> {
        let root = settings
            .as_object_mut()
            .ok_or("Zenless Zone Zero's settings file has no settings in it.")?;
        let map = root
            .entry("SystemSettingDataMap")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or("Zenless Zone Zero's settings file has an unknown layout.")?;
        let mut changed = false;
        for (id, value) in SETTINGS {
            match map.get_mut(id) {
                Some(entry) => {
                    let data = entry
                        .get_mut("Data")
                        .ok_or("Zenless Zone Zero's settings file has an unknown layout.")?;
                    if *data != value {
                        *data = json!(value);
                        changed = true;
                    }
                }
                None => {
                    map.insert(
                        id.to_string(),
                        json!({ "$Type": "MoleMole.SystemSettingLocalData", "Version": 0, "Data": value }),
                    );
                    changed = true;
                }
            }
        }
        Ok(changed)
    }

    // Writes the settings as JSON text in the game's own spacing and line endings.
    pub(super) fn game_json(value: &Value) -> String {
        format!("{NEWLINE}{}", dump(value, 0))
    }

    // Formats one JSON value at an indent level the way the game lays out its settings file.
    fn dump(value: &Value, level: usize) -> String {
        match value {
            Value::String(s) => format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")),
            Value::Bool(b) => b.to_string(),
            Value::Null => "null".to_string(),
            Value::Number(n) => n.to_string(),
            Value::Array(items) => {
                let mut out = format!("[{NEWLINE}");
                for (i, item) in items.iter().enumerate() {
                    let separator = if i + 1 == items.len() { "" } else { "," };
                    out.push_str(&format!("{}{}{separator}{NEWLINE}", INDENT.repeat(level + 1), dump(item, level + 1)));
                }
                out.push_str(&format!("{}]", INDENT.repeat(level)));
                out
            }
            Value::Object(map) => {
                let mut out = format!("{{{NEWLINE}");
                let mut widest = 0;
                for (i, (key, item)) in map.iter().enumerate() {
                    let width = key.chars().count();
                    widest = widest.max(width);
                    let separator = if i + 1 == map.len() { "" } else { "," };
                    out.push_str(&format!(
                        "{}\"{key}\"{}: {}{separator}{NEWLINE}",
                        INDENT.repeat(level + 1),
                        " ".repeat(widest - width + 1),
                        dump(item, level + 1)
                    ));
                }
                out.push_str(&format!("{}}}", INDENT.repeat(level)));
                out
            }
        }
    }
}

// ------------ Mods Folder Clean-up ------------
// Switches off mod files that hurt the mod loader: stray loader configs, helper files and duplicate libraries.
// Triggers the loader already fires itself are commented out, and each edited file keeps a .bak copy beside it.

const SCAN_DEPTH: usize = 12;
const ROGUE_NAMES: [&str; 2] = ["d3dx.ini", "d3dx_user.ini"];
const ROGUE_SECTIONS: [&str; 4] = ["[loader", "[system", "[stereo", "[commandlistunbindallrendertargets"];
const ROGUE_INCLUDES: [(&str, &str); 2] = [("include_recursive", "mods"), ("exclude_recursive", "disabled*")];
const SHADERFIXES_DIR: &str = "shaderfixes";
const BACKUP_SUFFIX: &str = ".bak";
const VERSION_LINES: usize = 40;

type Libraries = HashMap<String, Option<Vec<u32>>>;

#[derive(Default)]
pub struct Rules {
    unwanted_triggers: Vec<String>,
    ib_replacement: Option<String>,
    unwanted_files: Vec<String>,
    libraries: Option<PathBuf>,
}

impl Rules {
    // Reads a game's clean-up rules from its profile, with the bundled libraries under the loader folder.
    pub fn of(profile: &Value, variant_dir: &Path) -> Rules {
        let mods = profile.get("mods");
        let strings = |key: &str| -> Vec<String> {
            mods.and_then(|m| m.get(key))
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_ascii_lowercase)
                        .collect()
                })
                .unwrap_or_default()
        };
        let libraries = mods
            .and_then(|m| m.get("bundledLibraries"))
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .fold(variant_dir.to_path_buf(), |path, part| path.join(part))
            });
        Rules {
            unwanted_triggers: strings("unwantedTriggers"),
            ib_replacement: mods
                .and_then(|m| m.get("ibTriggerReplacement"))
                .and_then(Value::as_str)
                .map(str::to_string),
            unwanted_files: strings("unwantedModFiles"),
            libraries,
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    pub stray_configs: usize,
    pub unwanted_files: usize,
    pub duplicate_libraries: usize,
    pub fixed_files: usize,
}

impl Report {
    // Tells whether the clean-up changed nothing.
    pub fn is_empty(&self) -> bool {
        *self == Report::default()
    }

    // Returns one log sentence naming each kind of change the clean-up made.
    pub fn summary(&self, variant: &str) -> String {
        let count = |n: usize, one: &str, many: &str| {
            if n == 1 {
                format!("1 {one}")
            } else {
                format!("{n} {many}")
            }
        };
        let mut parts = Vec::new();
        if self.stray_configs > 0 {
            parts.push(format!(
                "turned off {} that only the mod tools should have",
                count(self.stray_configs, "stray loader config", "stray loader configs")
            ));
        }
        if self.duplicate_libraries > 0 {
            parts.push(format!(
                "turned off {} that {} already includes",
                count(self.duplicate_libraries, "duplicate library", "duplicate libraries"),
                variant.to_uppercase()
            ));
        }
        if self.unwanted_files > 0 {
            parts.push(format!(
                "turned off {}",
                count(self.unwanted_files, "helper file", "helper files")
            ));
        }
        if self.fixed_files > 0 {
            parts.push(format!(
                "fixed {} that slow the game down (backups kept as .bak)",
                count(self.fixed_files, "mod file", "mod files")
            ));
        }
        format!("Peebify {}.", parts.join(", "))
    }
}

// Tells whether ini text is a copy of the mod loader's own config, by its sections or includes.
pub fn is_rogue_config(text: &str) -> bool {
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            let lower = line.to_ascii_lowercase();
            if ROGUE_SECTIONS.iter().any(|s| lower.starts_with(s)) {
                return true;
            }
            section = lower[1..]
                .split(']')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            continue;
        }
        if section != "include" {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim().to_ascii_lowercase());
            if ROGUE_INCLUDES.iter().any(|(k, v)| *k == key && *v == value) {
                return true;
            }
        }
    }
    false
}

// Returns the lowercase namespace an ini file declares on its first real line, if any.
fn namespace_of(text: &str) -> Option<String> {
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let value = value.trim().to_ascii_lowercase();
        return (key.trim().eq_ignore_ascii_case("namespace") && !value.is_empty()).then_some(value);
    }
    None
}

// Comments out or replaces unwanted texture triggers, giving nothing when no line changed.
fn fix_triggers(text: &str, rules: &Rules) -> Option<String> {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            let trimmed = line.trim();
            let Some((key, value)) = trimmed.split_once('=') else {
                return line.to_string();
            };
            let slot = value.trim().to_ascii_lowercase();
            if trimmed.starts_with(';')
                || !key.trim().eq_ignore_ascii_case("checktextureoverride")
                || !rules.unwanted_triggers.contains(&slot)
            {
                return line.to_string();
            }
            changed = true;
            let indent = &line[..line.len() - line.trim_start().len()];
            match &rules.ib_replacement {
                Some(replacement) if slot == "ib" => format!("{indent}{replacement}"),
                _ => format!("{indent};{trimmed}"),
            }
        })
        .collect();
    if !changed {
        return None;
    }
    let mut out = lines.join(newline);
    if text.ends_with('\n') {
        out.push_str(newline);
    }
    Some(out)
}

// Collects ini files under a folder down to a depth, skipping anything switched off.
fn ini_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_uppercase();
        if name.starts_with("DISABLED") {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                ini_files(&path, depth - 1, out);
            }
        } else if name.ends_with(".INI") {
            out.push(path);
        }
    }
}

// Returns the first unused path from a naming pattern, numbering it when the plain name is taken.
fn free_path(dir: &Path, name_for: impl Fn(Option<u32>) -> String) -> PathBuf {
    std::iter::once(None)
        .chain((2..1000).map(Some))
        .map(|n| dir.join(name_for(n)))
        .find(|path| !path.exists())
        .unwrap_or_else(|| dir.join(name_for(None)))
}

// Switches a file off by renaming it with a DISABLED prefix, telling whether that worked.
fn disable(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let name = name.to_string_lossy();
    let target = free_path(dir, |n| match n {
        Some(n) => format!("DISABLED_{n}_{name}"),
        None => format!("DISABLED_{name}"),
    });
    match std::fs::rename(path, &target) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("mods: could not turn off {}: {e}", path.display());
            false
        }
    }
}

// Saves a backup of a file and then writes its fixed text, telling whether both worked.
fn backup_and_write(path: &Path, original: &[u8], updated: &str) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let name = name.to_string_lossy();
    let backup = free_path(dir, |n| match n {
        Some(n) => format!("{name}.{n}{BACKUP_SUFFIX}"),
        None => format!("{name}{BACKUP_SUFFIX}"),
    });
    if let Err(e) = std::fs::write(&backup, original) {
        log::warn!("mods: could not back up {}: {e}", path.display());
        return false;
    }
    match fs_util::write_atomic(path, updated.as_bytes()) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("mods: could not fix {}: {e}", path.display());
            false
        }
    }
}

// Returns the version an ini file states in its opening lines, such as "; Version: 7.4" or "$version = 2".
fn version_of(text: &str) -> Option<Vec<u32>> {
    for raw in text.lines().take(VERSION_LINES) {
        let lower = raw.trim().trim_start_matches('\u{feff}').to_ascii_lowercase();
        let Some(at) = lower.find("version") else {
            continue;
        };
        let rest = lower[at + "version".len()..].trim_start_matches([' ', '\t', ':', '=']);
        let rest = rest.strip_prefix('v').unwrap_or(rest);
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let mut parts: Vec<u32> =
            digits.split('.').take_while(|part| !part.is_empty()).map_while(|part| part.parse().ok()).collect();
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        if !parts.is_empty() {
            return Some(parts);
        }
    }
    None
}

// Tells whether a mod's copy of a library is newer than the bundled one, which needs both versions known.
fn is_newer_library(copy: Option<&[u32]>, bundled: Option<&[u32]>) -> bool {
    matches!((copy, bundled), (Some(copy), Some(bundled)) if copy > bundled)
}

// Returns the namespaces declared by the loader's bundled library files, each with the newest version stated.
fn library_namespaces(dir: &Path) -> Libraries {
    let mut files = Vec::new();
    ini_files(dir, SCAN_DEPTH, &mut files);
    let mut found = Libraries::new();
    for bytes in files.iter().filter_map(|path| std::fs::read(path).ok()) {
        let text = String::from_utf8_lossy(&bytes);
        let Some(namespace) = namespace_of(&text) else {
            continue;
        };
        let version = version_of(&text);
        let slot = found.entry(namespace).or_insert(None);
        if version > *slot {
            *slot = version;
        }
    }
    found
}

// Returns the bundled libraries a game's rules point at, or none when their folder is missing.
fn libraries_of(rules: &Rules) -> Libraries {
    rules.libraries.as_deref().filter(|dir| dir.is_dir()).map(library_namespaces).unwrap_or_default()
}

// Cleans up a mods folder and returns a count of what it turned off or fixed.
pub fn tidy(mods_dir: &Path, rules: &Rules) -> Report {
    let libraries = libraries_of(rules);
    let mut files = Vec::new();
    ini_files(mods_dir, SCAN_DEPTH, &mut files);
    let mut report = Report::default();
    for path in files {
        tidy_file(&path, mods_dir, rules, &libraries, &mut report);
    }
    report
}

// Turns off or fixes one ini file when it hurts the mod loader, counting the change in the report.
fn tidy_file(path: &Path, mods_dir: &Path, rules: &Rules, libraries: &Libraries, report: &mut Report) {
    let relative = path.strip_prefix(mods_dir).unwrap_or(path).display().to_string();
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let folder =
        path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();

    if ROGUE_NAMES.contains(&name.as_str()) {
        if disable(path) {
            log::warn!("mods: turned off the stray loader config {relative}");
            report.stray_configs += 1;
        }
        return;
    }
    let helper = folder == SHADERFIXES_DIR
        && super::xxmi::SHADERFIXES_EXTRAS.iter().any(|extra| extra.eq_ignore_ascii_case(&name));
    if helper || rules.unwanted_files.contains(&name) {
        if disable(path) {
            log::info!("mods: turned off the helper file {relative}");
            report.unwanted_files += 1;
        }
        return;
    }

    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    if is_rogue_config(&text) {
        if disable(path) {
            log::warn!("mods: turned off {relative}, a copy of the mod loader's own config");
            report.stray_configs += 1;
        }
        return;
    }
    if let Some(bundled) = namespace_of(&text).and_then(|ns| libraries.get(&ns)) {
        if is_newer_library(version_of(&text).as_deref(), bundled.as_deref()) {
            log::info!("mods: left {relative} on, a newer copy of a library the mod tools include");
        } else if disable(path) {
            log::info!("mods: turned off {relative}, a library the mod tools already include");
            report.duplicate_libraries += 1;
        }
        return;
    }
    if rules.unwanted_triggers.is_empty() {
        return;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return;
    };
    if let Some(fixed) = fix_triggers(text, rules) {
        if backup_and_write(path, &bytes, &fixed) {
            log::info!("mods: switched off triggers the mod tools already fire in {relative}");
            report.fixed_files += 1;
        }
    }
}

// ------------ Tidying Only What Changed ------------
// Before a modded launch only the mod folders changed since the last tidy are read again. A folder's mark is the
// newest modified time of the folder, its subfolders and its ini files; new rules or libraries tidy everything again.

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TidyRecord {
    pub mods_dir: String,
    pub rules: String,
    pub folders: BTreeMap<String, i64>,
}

// Returns a short mark of the rules and the bundled libraries, so a change to either tidies every folder again.
fn rules_mark(rules: &Rules, libraries: &Libraries) -> String {
    use sha2::Digest;
    let mut sorted: Vec<_> = libraries.iter().collect();
    sorted.sort();
    let text = format!("{:?}|{:?}|{:?}|{sorted:?}", rules.unwanted_triggers, rules.ib_replacement, rules.unwanted_files);
    sha2::Sha256::digest(text.as_bytes()).iter().take(12).map(|byte| format!("{byte:02x}")).collect()
}

// Returns a modified time in milliseconds, or zero when it cannot be read.
fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

// Returns the newest modified time of a folder, its subfolders and its ini files, never following links.
fn folder_mark(dir: &Path, depth: usize) -> i64 {
    let mut newest = std::fs::symlink_metadata(dir).map(|meta| modified_ms(&meta)).unwrap_or(0);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return newest;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if depth > 0 {
                newest = newest.max(folder_mark(&entry.path(), depth - 1));
            }
        } else if entry.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".ini") {
            // A folder listing can carry a stale time for a file, so the file's own record is read.
            let stamp = std::fs::symlink_metadata(entry.path()).map(|meta| modified_ms(&meta)).unwrap_or(0);
            newest = newest.max(stamp);
        }
    }
    newest
}

// Cleans up only the mod folders whose mark changed since the record, then brings the record up to date.
pub fn tidy_changed(mods_dir: &Path, rules: &Rules, record: &mut TidyRecord) -> Report {
    let libraries = libraries_of(rules);
    let (dir_key, mark) = (fs_util::normalize_path(&mods_dir.to_string_lossy()), rules_mark(rules, &libraries));
    if record.mods_dir != dir_key || record.rules != mark {
        *record = TidyRecord { mods_dir: dir_key, rules: mark, folders: BTreeMap::new() };
    }
    let mut report = Report::default();
    let Ok(entries) = std::fs::read_dir(mods_dir) else {
        return report;
    };
    let (mut seen, mut skipped) = (BTreeMap::new(), 0usize);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if name.to_ascii_uppercase().starts_with("DISABLED") {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            if name.to_ascii_lowercase().ends_with(".ini") {
                tidy_file(&path, mods_dir, rules, &libraries, &mut report);
            }
            continue;
        }
        let mut files = Vec::new();
        if kind.is_symlink() {
            ini_files(&path, SCAN_DEPTH - 1, &mut files);
            for file in files {
                tidy_file(&file, mods_dir, rules, &libraries, &mut report);
            }
            continue;
        }
        let before = folder_mark(&path, SCAN_DEPTH - 1);
        if record.folders.get(&name) == Some(&before) {
            seen.insert(name, before);
            skipped += 1;
            continue;
        }
        ini_files(&path, SCAN_DEPTH - 1, &mut files);
        for file in files {
            tidy_file(&file, mods_dir, rules, &libraries, &mut report);
        }
        seen.insert(name, folder_mark(&path, SCAN_DEPTH - 1));
    }
    log::debug!("mods: the tidy skipped {skipped} unchanged folder(s) and read {}", seen.len() - skipped);
    record.folders = seen;
    report
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Game Settings For Mods Tests ------------

    #[test]
    fn genshin_dcr_is_turned_off_once() {
        let graphics = r#"{"customVolatileGrades":[{"key":21,"value":2},{"key":3,"value":"é"}]}"#;
        let perf = r#"{"saveItems":[{"entryType":21,"index":1,"itemVersion":"x"}]}"#;
        let mut settings = json!({ "graphicsData": graphics, "globalPerfData": perf, "other": 1 });
        assert!(genshin::turn_off_dcr(&mut settings).unwrap());
        assert_eq!(
            settings["graphicsData"],
            r#"{"customVolatileGrades":[{"key":21,"value":1},{"key":3,"value":"~u00e9"}]}"#.replace('~', "\\")
        );
        assert_eq!(
            settings["globalPerfData"],
            r#"{"saveItems":[{"entryType":21,"index":0,"itemVersion":"OSRELWin5.0.0"}]}"#
        );
        assert!(!genshin::turn_off_dcr(&mut settings).unwrap());
        assert!(ascii_json(&settings).is_ascii());
    }

    #[test]
    fn genshin_adds_missing_dcr_entries() {
        let mut settings = json!({
            "graphicsData": r#"{"customVolatileGrades":[]}"#,
            "globalPerfData": r#"{"saveItems":[]}"#,
        });
        assert!(genshin::turn_off_dcr(&mut settings).unwrap());
        assert_eq!(settings["graphicsData"], r#"{"customVolatileGrades":[{"key":21,"value":1}]}"#);
        assert!(genshin::turn_off_dcr(&mut json!({ "graphicsData": "{}" })).is_err());
    }

    #[test]
    fn engine_ini_option_is_set_once_and_duplicates_go() {
        let text = "[Core.System]\r\nPaths=x\r\n[ConsoleVariables]\r\nr.Kuro.SkeletalMesh.DistanceLODBaseFOV=90\r\nr.Other=1\r\nr.kuro.skeletalmesh.distancelodbasefov=30\r\n";
        assert_eq!(
            wuwa::set_option(text, "ConsoleVariables", "r.Kuro.SkeletalMesh.DistanceLODBaseFOV", "165"),
            "[Core.System]\r\nPaths=x\r\n[ConsoleVariables]\r\nr.Kuro.SkeletalMesh.DistanceLODBaseFOV=165\r\nr.Other=1\r\n"
        );
        assert_eq!(
            wuwa::set_option("", "ConsoleVariables", "r.A", "1"),
            "[ConsoleVariables]\nr.A=1\n"
        );
        assert_eq!(
            wuwa::set_option("[Other]\nx=1\n", "ConsoleVariables", "r.A", "1"),
            "[Other]\nx=1\n\n[ConsoleVariables]\nr.A=1\n"
        );
        assert_eq!(
            wuwa::remove_option("[ConsoleVariables]\nr.A=1\nr.B=2\n[X]\nr.A=3\n", "ConsoleVariables", "r.a"),
            "[ConsoleVariables]\nr.B=2\n[X]\nr.A=3\n"
        );
        assert_eq!(wuwa::remove_option("[X]\nr.A=1\n", "ConsoleVariables", "r.A"), "[X]\nr.A=1\n");
    }

    #[test]
    fn wuwa_rows_are_updated_or_added() {
        let dir = fs_util::TempDir::new("wuwa-settings");
        let path = dir.path().join("LocalStorage.db");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE LocalStorage(key text primary key not null, value text not null); INSERT INTO LocalStorage VALUES ('RayTracing', '1'), ('Other', '5');",
                )
                .unwrap();
        }
        wuwa::set_rows(&path, &[("RayTracing", "0"), ("SkinDamageMode", "0")]).unwrap();
        let connection = rusqlite::Connection::open(&path).unwrap();
        let read = |key: &str| -> String {
            connection
                .query_row("SELECT value FROM LocalStorage WHERE key = ?1", [key], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(read("RayTracing"), "0");
        assert_eq!(read("SkinDamageMode"), "0");
        assert_eq!(read("Other"), "5");
    }

    #[test]
    fn zzz_codec_round_trips_and_matches_the_reference_layout() {
        let settings = json!({
            "$Type": "MoleMole.GeneralLocalDataItem",
            "userLocalDataVersionId": "0.0.1",
            "SystemSettingDataMap": { "3": { "$Type": "MoleMole.SystemSettingLocalData", "Version": 0, "Data": 2 } },
            "Empty": [],
            "Flags": [true, null, 1.5],
            "Quoted": "a\"b\\c",
        });
        let text = zzz::game_json(&settings);
        assert!(text.starts_with("\r\n{\r\n    \"$Type\" : \"MoleMole.GeneralLocalDataItem\",\r\n"));
        assert!(text.contains("    \"userLocalDataVersionId\" : \"0.0.1\",\r\n"));
        assert!(text.contains("    \"Empty\"                  : [\r\n    ],\r\n"));
        let encoded = zzz::encode(text.as_bytes());
        assert_eq!(encoded.last(), Some(&11));
        assert_eq!(zzz::decode(&encoded).unwrap(), text.as_bytes());
        let parsed: Value = serde_json::from_slice(&zzz::decode(&encoded).unwrap()).unwrap();
        assert_eq!(parsed, settings);
        assert!(zzz::decode(&encoded[..encoded.len() - 1]).is_err());
        assert!(zzz::decode(b"not a settings file at all").is_err());
    }

    #[test]
    fn zzz_settings_are_set_and_added() {
        let mut settings = json!({
            "SystemSettingDataMap": {
                "3": { "$Type": "MoleMole.SystemSettingLocalData", "Version": 0, "Data": 2 },
                "99": { "Data": 1 },
            }
        });
        assert!(zzz::set_system_settings(&mut settings).unwrap());
        let map = &settings["SystemSettingDataMap"];
        assert_eq!(map["3"]["Data"], 3);
        assert_eq!(map["13162"]["Data"], 0);
        assert_eq!(map["13162"]["$Type"], "MoleMole.SystemSettingLocalData");
        assert!(!zzz::set_system_settings(&mut settings).unwrap());
        assert!(zzz::set_system_settings(&mut json!({ "SystemSettingDataMap": { "3": {} } })).is_err());
    }

    #[test]
    fn games_without_settings_have_no_toggles() {
        assert!(toggles(&json!({ "mods": { "variant": "efmi" } })).is_empty());
        assert_eq!(toggles(&json!({ "mods": { "gameSettings": "wuwa" } })).len(), 2);
    }

    // ------------ Mods Folder Clean-up Tests ------------

    fn rules() -> Rules {
        Rules {
            unwanted_triggers: vec!["ib".into(), "vb0".into()],
            ib_replacement: Some(r"$\WWMIv1\enable_ib_callbacks = 1".into()),
            unwanted_files: vec!["vscheck.ini".into()],
            libraries: None,
        }
    }

    #[test]
    fn loader_configs_are_recognised_by_their_sections_and_includes() {
        assert!(is_rogue_config("; note\n[Loader]\ntarget = Game.exe\n"));
        assert!(is_rogue_config("[CommandListUnbindAllRenderTargets]\n"));
        assert!(is_rogue_config("[Include]\ninclude_recursive = Mods\n"));
        assert!(is_rogue_config("\u{feff}[Stereo]\n"));
        assert!(!is_rogue_config("; [Loader]\n[TextureOverrideBody]\nhash = 1\n"));
        assert!(!is_rogue_config("[Constants]\ninclude_recursive = Mods\n"));
    }

    #[test]
    fn namespaces_come_from_the_first_real_line() {
        assert_eq!(namespace_of("; lib\n\nnamespace = GIMI\\Offset\n").as_deref(), Some("gimi\\offset"));
        assert_eq!(namespace_of("[Constants]\nnamespace = x\n"), None);
    }

    #[test]
    fn unwanted_triggers_are_commented_or_replaced() {
        let text = "[TextureOverrideBody]\r\n  checktextureoverride = ib\r\nCheckTextureOverride = vb0\r\n;checktextureoverride = ib\r\ncheckTextureOverride = ps-t0\r\n";
        assert_eq!(
            fix_triggers(text, &rules()).unwrap(),
            "[TextureOverrideBody]\r\n  $\\WWMIv1\\enable_ib_callbacks = 1\r\n;CheckTextureOverride = vb0\r\n;checktextureoverride = ib\r\ncheckTextureOverride = ps-t0\r\n"
        );
        let plain = Rules { ib_replacement: None, ..rules() };
        assert_eq!(fix_triggers("checktextureoverride = ib\n", &plain).unwrap(), ";checktextureoverride = ib\n");
        assert_eq!(fix_triggers("checktextureoverride = vs-cb0\n", &plain), None);
    }

    #[test]
    fn tidy_turns_off_bad_files_and_fixes_the_rest() {
        let dir = TempDir::new("mod-tidy");
        let mods = dir.path().join("Mods");
        let libs = dir.path().join("Core").join("GIMI").join("Libraries");
        std::fs::create_dir_all(mods.join("Cool").join("ShaderFixes")).unwrap();
        std::fs::create_dir_all(mods.join("DISABLED Old")).unwrap();
        std::fs::create_dir_all(&libs).unwrap();
        std::fs::write(libs.join("offset.ini"), "namespace = GIMI\\Offset\n").unwrap();
        std::fs::write(mods.join("Cool").join("mod.ini"), "[TextureOverrideA]\ncheckTextureOverride = ib\n").unwrap();
        std::fs::write(mods.join("Cool").join("d3dx.ini"), "[TextureOverrideA]\n").unwrap();
        std::fs::write(mods.join("Cool").join("copy.ini"), "[Loader]\n").unwrap();
        std::fs::write(mods.join("Cool").join("VSCheck.ini"), "x\n").unwrap();
        std::fs::write(mods.join("Cool").join("ShaderFixes").join("help.ini"), "x\n").unwrap();
        std::fs::write(mods.join("Cool").join("offset.ini"), "namespace = gimi\\offset\n").unwrap();
        std::fs::write(mods.join("DISABLED Old").join("d3dx.ini"), "[Loader]\n").unwrap();
        std::fs::write(mods.join("Cool").join("DISABLED_d3dx.ini"), "[Loader]\n").unwrap();

        let rules = Rules { libraries: Some(libs), ..rules() };
        let report = tidy(&mods, &rules);
        assert_eq!(
            report,
            Report { stray_configs: 2, unwanted_files: 2, duplicate_libraries: 1, fixed_files: 1 }
        );
        let cool = mods.join("Cool");
        assert!(cool.join("DISABLED_2_d3dx.ini").exists());
        assert!(cool.join("DISABLED_copy.ini").exists());
        assert!(cool.join("DISABLED_VSCheck.ini").exists());
        assert!(cool.join("ShaderFixes").join("DISABLED_help.ini").exists());
        assert!(cool.join("DISABLED_offset.ini").exists());
        assert!(mods.join("DISABLED Old").join("d3dx.ini").exists());
        assert_eq!(
            std::fs::read_to_string(cool.join("mod.ini")).unwrap(),
            "[TextureOverrideA]\n$\\WWMIv1\\enable_ib_callbacks = 1\n"
        );
        assert_eq!(
            std::fs::read_to_string(cool.join("mod.ini.bak")).unwrap(),
            "[TextureOverrideA]\ncheckTextureOverride = ib\n"
        );
        assert!(tidy(&mods, &rules).is_empty());
    }

    #[test]
    fn the_summary_names_each_kind_of_change() {
        let report = Report { stray_configs: 1, unwanted_files: 0, duplicate_libraries: 2, fixed_files: 3 };
        assert_eq!(
            report.summary("gimi"),
            "Peebify turned off 1 stray loader config that only the mod tools should have, turned off 2 duplicate libraries that GIMI already includes, fixed 3 mod files that slow the game down (backups kept as .bak)."
        );
    }

    #[test]
    fn library_versions_are_read_from_the_opening_lines() {
        assert_eq!(version_of("; ORFix\n; Version: 7.4\nnamespace = x\n"), Some(vec![7, 4]));
        assert_eq!(version_of("namespace = x\nglobal $version = 2.0\n"), Some(vec![2]));
        assert_eq!(version_of("; RabbitFX v1.10.2\n; version v1.10.2\n"), Some(vec![1, 10, 2]));
        assert_eq!(version_of("namespace = x\n[Constants]\n"), None);
        assert!(is_newer_library(Some(&[7, 5]), Some(&[7, 4, 9])));
        assert!(!is_newer_library(Some(&[7, 4]), Some(&[7, 4])));
        assert!(!is_newer_library(Some(&[7, 3]), Some(&[7, 4])));
        assert!(!is_newer_library(None, Some(&[7, 4])));
        assert!(!is_newer_library(Some(&[9]), None));
    }

    #[test]
    fn a_newer_library_copy_stays_on() {
        let dir = TempDir::new("mod-tidy-newer");
        let mods = dir.path().join("Mods");
        let libs = dir.path().join("Libraries");
        std::fs::create_dir_all(mods.join("Cool")).unwrap();
        std::fs::create_dir_all(&libs).unwrap();
        std::fs::write(libs.join("orfix.ini"), "namespace = global\\ORFix\n; Version: 7.4\n").unwrap();
        std::fs::write(mods.join("Cool").join("new.ini"), "namespace = global\\ORFix\n; Version: 7.5\n").unwrap();
        std::fs::write(mods.join("Cool").join("old.ini"), "namespace = global\\ORFix\n; Version: 7.4\n").unwrap();
        let rules = Rules { libraries: Some(libs), ..Rules::default() };
        assert_eq!(tidy(&mods, &rules).duplicate_libraries, 1);
        assert!(mods.join("Cool").join("new.ini").exists());
        assert!(mods.join("Cool").join("DISABLED_old.ini").exists());
    }

    #[test]
    fn only_changed_folders_are_tidied_again() {
        let dir = TempDir::new("mod-tidy-changed");
        let mods = dir.path().join("Mods");
        std::fs::create_dir_all(mods.join("Cool")).unwrap();
        std::fs::create_dir_all(mods.join("Calm")).unwrap();
        std::fs::write(mods.join("Cool").join("d3dx.ini"), "[Loader]\n").unwrap();
        let rules = rules();
        let mut record = TidyRecord::default();
        assert_eq!(tidy_changed(&mods, &rules, &mut record).stray_configs, 1);
        assert_eq!(record.folders.len(), 2);
        assert!(tidy_changed(&mods, &rules, &mut record).is_empty());

        let marked = record.folders["Cool"];
        record.folders.insert("Cool".into(), marked - 1);
        std::fs::write(mods.join("Cool").join("copy.ini"), "[Loader]\n").unwrap();
        assert_eq!(tidy_changed(&mods, &rules, &mut record).stray_configs, 1);
        assert!(mods.join("Cool").join("DISABLED_copy.ini").exists());

        std::fs::write(mods.join("Calm").join("d3dx.ini"), "[Loader]\n").unwrap();
        record.folders.insert("Calm".into(), folder_mark(&mods.join("Calm"), SCAN_DEPTH - 1));
        assert!(tidy_changed(&mods, &rules, &mut record).is_empty(), "a recorded mark is skipped");
        let other = Rules { unwanted_files: vec!["x.ini".into()], ..rules };
        assert_eq!(tidy_changed(&mods, &other, &mut record).stray_configs, 1, "new rules tidy every folder");
    }
}
