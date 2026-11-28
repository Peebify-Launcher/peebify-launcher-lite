// ------------ XXMI Mod Loader ------------
// The modding toolchain behind the Mods tab: one shared 3DMigoto core plus a package per game (GIMI, SRMI, ZZMI, WWMI,
// HIMI, EFMI): their folders, version records and loader settings. Installing, running and updating them are submodules.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, library::game_profiles, ok_with, resolve_profile, system::fs_util};

mod install;
mod loader;
mod tools;

use install::{apply_ini_overrides, stored_overrides, DEFAULT_TOGGLE_INPUT};
use loader::stop_all_event;
use tools::start_background;

pub use loader::{
    forget_in_game, handed_off, kill_orphan_loader, loader_active, loader_active_for, loaded_in_game, prepare_and_spawn,
};
pub use tools::{installing, on_game_stopped, wake};

pub const LOADER_DLL: &str = "3dmloader.dll";
pub const CORE_KEY: &str = "xxmi";
pub const VERSION_FILE: &str = "VERSION.txt";
pub const OWN_SUBFOLDER: &str = "Peebify XXMI";

const CORE_LIBS: [&str; 2] = ["d3d11.dll", "d3dcompiler_47.dll"];
const CORE_FILES: [&str; 3] = [LOADER_DLL, "d3d11.dll", "d3dcompiler_47.dll"];

const PRESERVE_ON_UPDATE: [&str; 3] = ["Mods", "ShaderCache", "d3dx_user.ini"];
const XCMD_FILE: [&str; 2] = ["Core", "auto_update.xcmd"];
const XCMD_ROOTS: [&str; 2] = ["Core", "ShaderFixes"];
const ORPHAN_GRACE: Duration = Duration::from_secs(3);

pub(super) const SHADERFIXES_EXTRAS: [&str; 4] = ["3dvision2sbs.ini", "help.ini", "mouse.ini", "upscale.ini"];
const D3DX_BACKUP: &str = "d3dx.ini.bak";
const COPY_RETRIES: u32 = 4;

const READY_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_GRACE: Duration = Duration::from_millis(1500);
const WATCH_SLACK: Duration = Duration::from_secs(240);

// ------------ Folders And Records ------------
// Where the toolchain lives on disk, which GitHub repo each package comes from, and the
// small record of installed versions.
const PACKAGES: [(&str, &str); 7] = [
    (CORE_KEY, "SpectrumQT/XXMI-Libs-Package"),
    ("gimi", "SilentNightSound/GIMI-Package"),
    ("srmi", "SpectrumQT/SRMI-Package"),
    ("zzmi", "leotorrez/ZZMI-Package"),
    ("wwmi", "SpectrumQT/WWMI-Package"),
    ("himi", "leotorrez/HIMI-Package"),
    ("efmi", "SpectrumQT/EFMI-Package"),
];

// Returns the GitHub repo a toolchain package is downloaded from, or nothing for an unknown one.
pub fn repo_for(package: &str) -> Option<&'static str> {
    PACKAGES
        .iter()
        .find(|(key, _)| *key == package)
        .map(|(_, repo)| *repo)
}

// Tells whether the name is a known per-game loader package rather than the shared core.
fn is_known_variant(variant: &str) -> bool {
    variant != CORE_KEY && repo_for(variant).is_some()
}

// Returns the mod tools folder, using the player's chosen path when one is set.
pub fn root(config: &crate::backend::system::config::LauncherConfig, user_data: &Path) -> PathBuf {
    if let Value::String(custom) = config.get("behavior.modsPath") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_root(user_data)
}

// Returns the default mod tools folder inside the launcher's data folder.
pub fn default_root(user_data: &Path) -> PathBuf {
    user_data.join("mods").join(CORE_KEY)
}

// Returns the folder of one per-game loader package.
fn variant_dir(root: &Path, variant: &str) -> PathBuf {
    root.join(variant)
}

// Returns where a package is installed, which is the tools root itself for the shared core.
pub fn package_dir(root: &Path, package: &str) -> PathBuf {
    if package == CORE_KEY {
        root.to_path_buf()
    } else {
        variant_dir(root, package)
    }
}

// Returns the Mods folder of a per-game loader package.
pub fn mods_dir(root: &Path, variant: &str) -> PathBuf {
    variant_dir(root, variant).join("Mods")
}

// Reads the installed package versions, giving an empty map when the record is missing.
pub fn installed_versions(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(root.join(VERSION_FILE)) else {
        return out;
    };
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            if !key.is_empty() && !value.is_empty() {
                out.insert(key.to_string(), value.to_string());
            }
        }
    }
    out
}

// Writes the package version record atomically.
fn write_versions(root: &Path, versions: &BTreeMap<String, String>) -> Result<(), String> {
    let body: String = versions.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    fs_util::write_atomic(&root.join(VERSION_FILE), body.as_bytes())
}

// Removes one package from the version record so it gets installed again.
fn forget_version(root: &Path, package: &str) -> Result<(), String> {
    let mut versions = installed_versions(root);
    if versions.remove(package).is_some() {
        write_versions(root, &versions)?;
    }
    Ok(())
}

// Tells whether the folder already holds a Peebify mod toolchain.
pub fn is_toolchain_folder(dir: &Path) -> bool {
    dir.join(VERSION_FILE).is_file()
}

// Saves the installed version of one package in the record.
pub fn record_version(root: &Path, package: &str, version: &str) -> Result<(), String> {
    let mut versions = installed_versions(root);
    versions.insert(package.to_string(), version.to_string());
    write_versions(root, &versions)
}

// Tells whether every file of the shared 3DMigoto core is on disk.
pub fn core_installed(root: &Path) -> bool {
    CORE_FILES.iter().all(|name| root.join(name).is_file())
}

// Tells whether the core and the given game's loader package are both installed.
pub fn variant_installed(root: &Path, variant: &str) -> bool {
    core_installed(root) && variant_dir(root, variant).join("d3dx.ini").exists()
}

// Clears leftover replaced mod copies, sets up the loader's stop event and starts background updates.
pub fn boot(app: &App) {
    let state = app.backend();
    let root = root(&state.config, &state.user_data);
    host::spawn_blocking(move || super::sweep_replaced_copies(&root));
    if stop_all_event().is_none() {
        log::warn!("xxmi: could not create the mod loader's shared stop event");
    }
    start_background(app);
}

// ------------ Mod Loader Settings ------------
// The few mod loader (d3dx.ini) options players can change from the UI, like the reload shortcut and the start
// delay. Values are checked here, saved in the config and written into the loader's ini file.

pub enum Kind {
    Bool,
    Millis { min: u32, max: u32 },
    Key,
    Choice(&'static [(&'static str, &'static str)]),
}

pub struct IniSetting {
    pub id: &'static str,
    pub section: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: Kind,
    pub shipped: &'static str,
    pub mirrors: &'static [(&'static str, &'static str)],
}

pub const SETTINGS: &[IniSetting] = &[
    IniSetting {
        id: "reloadMods",
        section: "Hunting",
        key: "reload_fixes",
        label: "Reload mods in game",
        description:
            "The mod loader's own shortcut. It re-reads every enabled mod without restarting the game.",
        kind: Kind::Key,
        shipped: "no_modifiers VK_F10",
        mirrors: &[("Hunting", "reload_config")],
    },
    IniSetting {
        id: "showWarnings",
        section: "Logging",
        key: "show_warnings",
        label: "Show mod warnings in game",
        description:
            "Red text the mod loader prints on screen when a mod's ini has a problem. Off by default, because nearly all of it comes from the mods themselves.",
        kind: Kind::Bool,
        shipped: "0",
        mirrors: &[],
    },
    IniSetting {
        id: "injectionDelay",
        section: "System",
        key: "dll_initialization_delay",
        label: "Mod library start delay",
        description:
            "How long the mod library waits inside the game before it starts, in milliseconds. Raise it if the game crashes on launch with mods on.",
        kind: Kind::Millis { min: 0, max: 10000 },
        shipped: "0",
        mirrors: &[],
    },
    IniSetting {
        id: "toggleInput",
        section: "Input",
        key: "toggle_input",
        label: "Turn mod hotkeys on or off",
        description:
            "The mod loader's own shortcut for switching mod hotkeys off when they clash with the game's keys, and back on.",
        kind: Kind::Key,
        shipped: DEFAULT_TOGGLE_INPUT,
        mirrors: &[],
    },
    IniSetting {
        id: "inputOnStart",
        section: "Input",
        key: "input",
        label: "Mod hotkeys on at start",
        description:
            "Whether mod hotkeys work as soon as the game starts. Turn this off if they clash with the game's keys, then use the toggle shortcut to switch them on.",
        kind: Kind::Bool,
        shipped: "1",
        mirrors: &[],
    },
    IniSetting {
        id: "inputDisableMode",
        section: "Input",
        key: "input_disable_mode",
        label: "When mod hotkeys are off",
        description:
            "What the toggle shortcut switches off: only the keys mods define, or every mod loader key except the toggle itself.",
        kind: Kind::Choice(&[("mods", "Mod keys"), ("all", "All loader keys")]),
        shipped: "mods",
        mirrors: &[],
    },
    IniSetting {
        id: "clearUnknown",
        section: "System",
        key: "clear_unknown_settings",
        label: "Forget settings of removed mods",
        description:
            "Lets the mod loader drop the saved toggles of mods you removed, on the second reload after they are gone, so d3dx_user.ini stops growing.",
        kind: Kind::Bool,
        shipped: "1",
        mirrors: &[],
    },
    IniSetting {
        id: "logLevel",
        section: "Logging",
        key: "log_level",
        label: "Mod loader log",
        description:
            "How much the mod loader writes to its own log in the mod tools folder. Leave it off unless you are tracking down a problem.",
        kind: Kind::Choice(&[("disabled", "Off"), ("warning", "Warnings"), ("info", "Info"), ("debug", "Debug")]),
        shipped: "disabled",
        mirrors: &[],
    },
];

// Finds a loader setting by its id.
fn setting(id: &str) -> Option<&'static IniSetting> {
    SETTINGS.iter().find(|s| s.id == id)
}

// Checks a new value for a loader setting and returns it in the form the ini file expects.
pub fn validate(spec: &IniSetting, raw: &str) -> Result<String, &'static str> {
    match spec.kind {
        Kind::Bool => match raw.trim() {
            "true" | "1" => Ok("1".to_string()),
            "false" | "0" => Ok("0".to_string()),
            _ => Err("That setting is on or off."),
        },
        Kind::Millis { min, max } => raw
            .trim()
            .parse::<u32>()
            .map(|n| n.clamp(min, max).to_string())
            .map_err(|_| "That setting is a whole number of milliseconds."),
        Kind::Key => accelerator_to_ini(raw).ok_or(
            "The mod loader only takes Ctrl, Alt and Shift with a function key, a letter, a digit or a key like End.",
        ),
        Kind::Choice(options) => {
            let wanted = raw.trim().to_ascii_lowercase();
            options
                .iter()
                .find(|(value, _)| *value == wanted)
                .map(|(value, _)| value.to_string())
                .ok_or("That is not one of this setting's choices.")
        }
    }
}

// Tells whether a value is free of line breaks and brackets that could add ini lines or sections.
pub fn ini_text_is_safe(text: &str) -> bool {
    !text.contains(['\r', '\n', '[', ']'])
}

// Checks a saved loader value, giving its ini section, key and clean value, or nothing if not allowed.
pub fn sanitize_stored(
    compound: &str,
    value: &Value,
) -> Option<(&'static str, &'static str, String)> {
    let (section, key) = compound.split_once('/')?;
    let (section, key) = (section.trim(), key.trim());
    let (spec, target) = SETTINGS.iter().find_map(|spec| {
        std::iter::once((spec.section, spec.key))
            .chain(spec.mirrors.iter().copied())
            .find(|(s, k)| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key))
            .map(|target| (spec, target))
    })?;
    let raw = match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => u8::from(*b).to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if !ini_text_is_safe(&raw) {
        return None;
    }
    let normalized = match spec.kind {
        Kind::Key => accelerator_to_ini(&ini_to_accelerator(&raw))?,
        _ => validate(spec, &raw).ok()?,
    };
    Some((target.0, target.1, normalized))
}

const KEY_MODIFIERS: [(&str, &str); 3] = [("ctrl", "Ctrl"), ("alt", "Alt"), ("shift", "Shift")];

const NAMED_KEYS: [(&str, &str); 14] = [
    ("Space", "VK_SPACE"),
    ("Tab", "VK_TAB"),
    ("Insert", "VK_INSERT"),
    ("Delete", "VK_DELETE"),
    ("Home", "VK_HOME"),
    ("End", "VK_END"),
    ("PageUp", "VK_PRIOR"),
    ("PageDown", "VK_NEXT"),
    ("ArrowUp", "VK_UP"),
    ("ArrowDown", "VK_DOWN"),
    ("ArrowLeft", "VK_LEFT"),
    ("ArrowRight", "VK_RIGHT"),
    ("Enter", "VK_RETURN"),
    ("Backspace", "VK_BACK"),
];

// Turns a shortcut like Ctrl+F5 into the loader's key format, or nothing for keys it cannot take.
pub fn accelerator_to_ini(text: &str) -> Option<String> {
    let parts: Vec<&str> = text
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let (key, mods) = parts.split_last()?;
    let mut out: Vec<String> = Vec::new();
    for m in mods {
        let lower = m.to_lowercase();
        if !KEY_MODIFIERS.iter().any(|(ini, _)| *ini == lower) {
            return None;
        }
        out.push(lower);
    }
    if out.is_empty() {
        out.push("no_modifiers".to_string());
    }
    let named = key.to_uppercase();
    let key = if named.starts_with('F')
        && named[1..]
            .parse::<u8>()
            .is_ok_and(|n| (1..=24).contains(&n))
    {
        format!("VK_{named}")
    } else if named.len() == 1 && named.chars().all(|c| c.is_ascii_alphanumeric()) {
        named
    } else if let Some((_, code)) = NAMED_KEYS.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)) {
        code.to_string()
    } else {
        return None;
    };
    out.push(key);
    Some(out.join(" "))
}

// Turns a loader key line back into a shortcut like Ctrl+F5 for the settings page.
pub fn ini_to_accelerator(text: &str) -> String {
    let mut mods: Vec<&str> = Vec::new();
    let mut key = String::new();
    for token in text.split_whitespace() {
        let lower = token.to_lowercase();
        match KEY_MODIFIERS.iter().find(|(ini, _)| *ini == lower) {
            Some((_, label)) => mods.push(label),
            None if lower == "no_modifiers" => {}
            None => {
                key = match NAMED_KEYS.iter().find(|(_, code)| code.eq_ignore_ascii_case(token)) {
                    Some((name, _)) => name.to_string(),
                    None => token
                        .trim_start_matches("VK_")
                        .trim_start_matches("vk_")
                        .to_string(),
                }
            }
        }
    }
    mods.push(&key);
    mods.join("+")
}

// Returns the shortcut a game's loader uses for a key setting, saved or shipped.
fn loader_key(config: &crate::backend::system::config::LauncherConfig, game_id: &str, spec: &IniSetting) -> String {
    let compound = format!("{}/{}", spec.section, spec.key);
    let stored = sanitize_stored(&compound, &config.get(&format!("games.{game_id}.modIni.{compound}")));
    let shipped = || {
        game_profiles::mod_ini_defaults(game_profiles::profile(game_id))
            .into_iter()
            .find(|(section, key, _)| section.eq_ignore_ascii_case(spec.section) && key.eq_ignore_ascii_case(spec.key))
            .map_or_else(|| spec.shipped.to_string(), |(_, _, value)| value)
    };
    ini_to_accelerator(&stored.map_or_else(shipped, |(_, _, value)| value))
}

// Finds a loader shortcut of a game with mods on that clashes, giving its label and the game name.
pub fn loader_key_using(
    config: &crate::backend::system::config::LauncherConfig,
    same: impl Fn(&str) -> bool,
) -> Option<(&'static str, &'static str)> {
    game_profiles::GAME_IDS
        .iter()
        .filter(|id| game_profiles::mod_variant(game_profiles::profile(id)).is_some())
        .filter(|id| config.get(&format!("games.{id}.modsEnabled")) == Value::Bool(true))
        .find_map(|id| {
            SETTINGS
                .iter()
                .filter(|spec| matches!(spec.kind, Kind::Key))
                .find(|spec| same(&loader_key(config, id, spec)))
                .map(|spec| (spec.label, game_profiles::display_name(game_profiles::profile(id))))
        })
}

// Returns the game's loader package name and folder, or nothing when it has no mods.
fn variant_for(app: &App, game_id: &str) -> Option<(String, std::path::PathBuf)> {
    let state = app.backend();
    let profile = game_profiles::profile(game_id);
    let variant = game_profiles::mod_variant(profile)?.to_string();
    let root = root(&state.config, &state.user_data);
    Some((variant.clone(), root.join(&variant)))
}

// Lists the game's loader settings with their current values, choices and limits for the page.
pub(in crate::backend) async fn mod_ini_settings(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile).to_string();
    let state = app.backend();

    let Some((variant, dir)) = variant_for(app, &game_id) else {
        return Ok(ok_with(json!({
            "gameId": game_id,
            "supported": false,
            "toolchainInstalled": false,
            "settings": Vec::<Value>::new(),
        })));
    };

    let installed = variant_installed(&root(&state.config, &state.user_data), &variant);
    let text = std::fs::read_to_string(dir.join("d3dx.ini")).unwrap_or_default();
    let defaults = game_profiles::mod_ini_defaults(profile);

    let rows: Vec<Value> = SETTINGS
        .iter()
        .map(|s| {
            let shipped = defaults
                .iter()
                .find(|(section, key, _)| {
                    section.eq_ignore_ascii_case(s.section) && key.eq_ignore_ascii_case(s.key)
                })
                .map(|(_, _, value)| value.as_str())
                .unwrap_or(s.shipped);
            let compound = format!("{}/{}", s.section, s.key);
            let stored = state
                .config
                .get(&format!("games.{game_id}.modIni.{compound}"));
            let stored = sanitize_stored(&compound, &stored).map(|(_, _, v)| v);
            let value = stored
                .or_else(|| fs_util::ini_value(&text, s.section, s.key))
                .unwrap_or_else(|| shipped.to_string());
            json!({
                "id": s.id,
                "label": s.label,
                "description": s.description,
                "kind": match s.kind {
                    Kind::Bool => "bool",
                    Kind::Millis { .. } => "millis",
                    Kind::Key => "key",
                    Kind::Choice(_) => "choice",
                },
                "options": match s.kind {
                    Kind::Choice(options) => Some(
                        options
                            .iter()
                            .map(|(value, label)| json!({ "value": value, "label": label }))
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                },
                "accelerator": matches!(s.kind, Kind::Key).then(|| ini_to_accelerator(&value)),
                "defaultAccelerator": matches!(s.kind, Kind::Key)
                    .then(|| ini_to_accelerator(shipped)),
                "min": match s.kind { Kind::Millis { min, .. } => Some(min), _ => None },
                "max": match s.kind { Kind::Millis { max, .. } => Some(max), _ => None },
                "value": value,
            })
        })
        .collect();

    Ok(ok_with(json!({
        "gameId": game_id,
        "supported": true,
        "toolchainInstalled": installed,
        "settings": rows,
    })))
}

// Saves one loader setting and writes it into the loader's ini when the package is installed.
pub(in crate::backend) async fn set_mod_ini_setting(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile).to_string();

    let Some(id) = arg_str(args, 1) else {
        return Ok(err_response("No setting was given."));
    };
    let Some(spec) = setting(id) else {
        return Ok(err_response("That is not a mod loader setting."));
    };
    let Some(raw) = arg_str(args, 2) else {
        return Ok(err_response("No value was given."));
    };

    let value = match validate(spec, raw) {
        Ok(value) => value,
        Err(message) => return Ok(err_response(message)),
    };
    if matches!(spec.kind, Kind::Key) {
        if let Some(label) = crate::backend::overlay::hotkey_using(&app.backend().config, &ini_to_accelerator(&value)) {
            return Ok(err_response(format!("The overlay's \"{label}\" already uses that shortcut.")));
        }
    }

    let config = &app.backend().config;
    for (section, key) in
        std::iter::once((spec.section, spec.key)).chain(spec.mirrors.iter().copied())
    {
        config.set(
            &format!("games.{game_id}.modIni.{section}/{key}"),
            Value::String(value.clone()),
        );
    }

    let applied = match variant_for(app, &game_id) {
        Some((variant, dir)) => {
            let state = app.backend();
            let root = root(&state.config, &state.user_data);
            if variant_installed(&root, &variant) {
                let overrides = stored_overrides(&state.config, &game_id);
                apply_ini_overrides(&dir, &overrides).unwrap_or(false)
            } else {
                false
            }
        }
        None => false,
    };

    let _ = app.emit(
        "mod-ini-changed",
        json!({ "gameId": game_id, "settingId": spec.id, "value": value, "applied": applied }),
    );

    Ok(ok_with(json!({
        "settingId": spec.id,
        "value": value,
        "applied": applied,
    })))
}

// ------------ Tests ------------
// The loader settings players can change and how they are written into the ini, and a failed install's version record.
#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-xxmi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("zzmi")).unwrap();
        std::fs::write(dir.join("zzmi").join("d3dx.ini"), "[Loader]\n").unwrap();
        dir
    }

    #[test]
    fn stored_values_outside_the_declared_settings_are_dropped() {
        assert_eq!(
            sanitize_stored("System/proxy_d3d11", &json!(r"\\host\share\x.dll")),
            None
        );
        assert_eq!(sanitize_stored("Loader/target", &json!("Evil.exe")), None);
        assert_eq!(sanitize_stored("no compound", &json!("1")), None);
    }

    #[test]
    fn declared_settings_are_normalized_by_kind() {
        assert_eq!(
            sanitize_stored("Hunting/reload_fixes", &json!("no_modifiers VK_F10")),
            Some(("Hunting", "reload_fixes", "no_modifiers VK_F10".to_string()))
        );
        assert_eq!(
            sanitize_stored("hunting/RELOAD_CONFIG", &json!("ctrl alt VK_F5")),
            Some(("Hunting", "reload_config", "ctrl alt VK_F5".to_string()))
        );
        assert_eq!(
            sanitize_stored("Logging/show_warnings", &json!(true)),
            Some(("Logging", "show_warnings", "1".to_string()))
        );
        assert_eq!(
            sanitize_stored("System/dll_initialization_delay", &json!("99999")),
            Some(("System", "dll_initialization_delay", "10000".to_string()))
        );
        assert_eq!(sanitize_stored("Logging/show_warnings", &json!("yes")), None);
    }

    #[test]
    fn stored_values_cannot_smuggle_lines_or_sections() {
        assert_eq!(
            sanitize_stored(
                "Hunting/reload_fixes",
                &json!("no_modifiers VK_F10\r\n[System]\nproxy_d3d11 = x.dll")
            ),
            None
        );
        assert_eq!(
            sanitize_stored("Hunting/reload_fixes", &json!(r"no_modifiers \\host\x.dll")),
            None
        );
        assert_eq!(
            sanitize_stored("System/dll_initialization_delay", &json!("5\n[x]")),
            None
        );
    }


    #[test]
    fn named_keys_round_trip_through_the_loader_format() {
        assert_eq!(
            accelerator_to_ini("Ctrl+Alt+Shift+End").as_deref(),
            Some("ctrl alt shift VK_END")
        );
        assert_eq!(accelerator_to_ini("Ctrl+PageUp").as_deref(), Some("ctrl VK_PRIOR"));
        assert_eq!(ini_to_accelerator(DEFAULT_TOGGLE_INPUT), "Ctrl+Alt+Shift+End");
        assert_eq!(ini_to_accelerator("no_modifiers VK_F10"), "F10");
        assert_eq!(accelerator_to_ini("Win+End"), None);
        assert_eq!(accelerator_to_ini("Ctrl+NumLock"), None);
    }

    #[test]
    fn choice_settings_only_take_their_options() {
        let spec = setting("logLevel").unwrap();
        assert_eq!(validate(spec, " Debug ").unwrap(), "debug");
        assert!(validate(spec, "loud").is_err());
        let stored = sanitize_stored("Input/input_disable_mode", &Value::String("ALL".into()));
        assert_eq!(stored, Some(("Input", "input_disable_mode", "all".to_string())));
    }

    #[test]
    fn a_failed_install_drops_the_version_so_it_is_reinstalled() {
        let dir = scratch("forget");
        record_version(&dir, CORE_KEY, "v1.2.2").unwrap();
        record_version(&dir, "zzmi", "v2.0").unwrap();
        forget_version(&dir, CORE_KEY).unwrap();
        let versions = installed_versions(&dir);
        assert!(!versions.contains_key(CORE_KEY));
        assert_eq!(versions.get("zzmi").map(String::as_str), Some("v2.0"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
