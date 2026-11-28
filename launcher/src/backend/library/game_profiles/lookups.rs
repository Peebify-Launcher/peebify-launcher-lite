// ------------ Profile Lookups ------------
// Small getters that read one field out of a profile, so callers do not poke at the raw JSON.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{profiles, DEFAULT_GAME_ID, GAME_IDS};

// Returns the profile for an id, or nothing when the id is unknown.
pub fn known_profile(id: &str) -> Option<&'static Value> {
    profiles().get(id)
}

// Returns the profile for an id, falling back to Wuthering Waves with a warning when unknown.
pub fn profile(id: &str) -> &'static Value {
    match known_profile(id) {
        Some(p) => p,
        None => {
            log::warn!("game_profiles: unknown game id \"{id}\", falling back to WUWA.");
            profiles()
                .get(DEFAULT_GAME_ID)
                .expect("WUWA profile must exist")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Unity,
    Unreal,
}

impl Engine {
    // Returns the engine's name as the profiles spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Unity => "unity",
            Engine::Unreal => "unreal",
        }
    }

    // Returns the window class name the engine's game windows use.
    pub fn window_class(self) -> &'static str {
        match self {
            Engine::Unity => "UnityWndClass",
            Engine::Unreal => "UnrealWindow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderProfile<'a> {
    pub engine: Engine,
    pub api: Option<&'a str>,
    pub admin: bool,
    pub files: bool,
    pub cache_bytes_per_item: Option<u64>,
    pub log: Option<&'a str>,
}

// Reads a game's shader settings, or nothing when the game has no known shader engine.
pub fn shader_profile(profile: &Value) -> Option<ShaderProfile<'_>> {
    let shaders = profile.get("shaders")?;
    let engine = match shaders.get("engine").and_then(Value::as_str)? {
        "unity" => Engine::Unity,
        "unreal" => Engine::Unreal,
        _ => return None,
    };
    Some(ShaderProfile {
        engine,
        api: shaders.get("api").and_then(Value::as_str),
        admin: shaders.get("admin") == Some(&Value::Bool(true)),
        files: shaders.get("files") == Some(&Value::Bool(true)),
        cache_bytes_per_item: shaders.get("cacheBytesPerItem").and_then(Value::as_u64).filter(|bytes| *bytes > 0),
        log: shaders.get("log").and_then(Value::as_str).filter(|name| !name.is_empty() && !name.contains(['/', '\\'])),
    })
}

// Lists the ids of every game that supports shader pre-compilation.
pub fn shader_game_ids() -> impl Iterator<Item = &'static str> {
    GAME_IDS
        .iter()
        .copied()
        .filter(|id| known_profile(id).and_then(shader_profile).is_some())
}

// Tells whether Peebify can install and update the game itself.
pub fn is_managed(profile: &Value) -> bool {
    profile
        .get("supportsManagedInstall")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// Returns the profile's install mode name, or nothing for the default downloader.
pub fn install_mode(profile: &Value) -> Option<&str> {
    profile.get("installMode").and_then(Value::as_str)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMode {
    Default,
    Sophon,
    Netease,
    Hypergryph,
    Gf2,
    Bluepoch,
    Bd2,
    Dna,
    Yostar,
    Unknown,
}

impl InstallMode {
    // Maps a profile's install mode name to its install mode, with Unknown for unrecognised names.
    pub fn of(profile: &Value) -> Self {
        match install_mode(profile) {
            None => Self::Default,
            Some("sophon") => Self::Sophon,
            Some("netease") => Self::Netease,
            Some("hypergryph") => Self::Hypergryph,
            Some("gf2") => Self::Gf2,
            Some("bluepoch") => Self::Bluepoch,
            Some("bd2") => Self::Bd2,
            Some("dna") => Self::Dna,
            Some("yostar") => Self::Yostar,
            Some(_) => Self::Unknown,
        }
    }
}

// Returns a trimmed text field of the profile, or an empty string when it is missing.
pub fn profile_str<'a>(profile: &'a Value, key: &str) -> &'a str {
    profile.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

// Returns a text field of the profile, or an error naming the game when it is missing.
pub fn required_str<'a>(profile: &'a Value, key: &str) -> Result<&'a str, String> {
    match profile_str(profile, key) {
        "" => Err(format!("{} is missing its {key} setting.", display_name(profile))),
        value => Ok(value),
    }
}

// Returns the game's display name, or an empty string when it has none.
pub fn display_name(profile: &Value) -> &str {
    profile["displayName"].as_str().unwrap_or("")
}

// Returns the profile's id, falling back to the default game id.
pub fn profile_id(profile: &Value) -> &str {
    profile["id"].as_str().unwrap_or(DEFAULT_GAME_ID)
}

// Returns the file name of the game's main executable.
pub fn executable_name(profile: &Value) -> &str {
    profile["executableName"].as_str().unwrap_or("")
}

// Returns the Unity data folder that sits beside the executable.
pub fn data_dir(install_path: &Path, executable_name: &str) -> PathBuf {
    install_path.join(format!("{}_Data", executable_name.trim_end_matches(".exe")))
}

// Returns a folder name safe for Windows, made from the game's display name or id.
pub fn install_folder_name(profile: &Value) -> String {
    let name = display_name(profile);
    let name = if name.is_empty() {
        profile_id(profile)
    } else {
        name
    };
    name.chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect::<String>()
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string()
}

pub const DEFAULT_MAX_PATH_TAIL: usize = 160;

// Returns how many path characters the game needs below its folder, with a default.
pub fn max_path_tail(profile: &Value) -> usize {
    profile
        .get("maxPathTail")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_PATH_TAIL)
}

// Returns the name of the game's real client process, falling back to its executable.
pub fn client_process_name(profile: &Value) -> &str {
    profile
        .get("clientProcessName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| executable_name(profile))
}

// Returns the default resource quality, only for games that offer quality choices.
pub fn resource_quality_default(profile: &Value) -> Option<&str> {
    profile.get("resourceQualityArgs")?;
    profile.get("resourceQualityDefault").and_then(Value::as_str)
}

// Returns the path parts of the file that marks a game's install root, if it has one.
pub fn install_root_marker(profile: &Value) -> Option<Vec<String>> {
    string_array(profile.get("installRootMarker")?)
}

// Returns the helper processes that should close together with the game.
pub fn exit_companions(profile: &Value) -> Vec<String> {
    profile
        .get("exitCompanions")
        .and_then(string_array)
        .unwrap_or_default()
}

// Returns the name of the process the game must be launched from, if any.
pub fn launch_parent(profile: &Value) -> Option<&str> {
    profile.get("launchParent")?.as_str().filter(|name| !name.is_empty())
}

pub struct FrontEnd {
    pub ready_log: Vec<String>,
    pub ready_line: String,
    pub button: String,
}

// Returns the game's front end settings when the given executable is its own front end.
pub fn front_end(profile: &Value, executable: &std::path::Path) -> Option<FrontEnd> {
    let spec = profile.get("frontEnd")?;
    let file_name = executable.file_name()?.to_str()?;
    if !file_name.eq_ignore_ascii_case(executable_name(profile)) {
        return None;
    }
    let text = |key: &str| {
        spec.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Some(FrontEnd {
        ready_log: spec.get("readyLog").and_then(string_array)?,
        ready_line: text("readyLine")?,
        button: text("button")?,
    })
}

pub struct LaunchCandidate {
    pub parts: Vec<String>,
    pub args: Vec<String>,
}

// Lists the executables to try at launch, with the main executable as the fallback.
pub fn launch_candidates(profile: &Value) -> Vec<LaunchCandidate> {
    if let Some(list) = profile.get("launchCandidates").and_then(Value::as_array) {
        let candidates: Vec<LaunchCandidate> = list
            .iter()
            .filter_map(|entry| {
                Some(LaunchCandidate {
                    parts: string_array(entry.get("path")?)?,
                    args: entry.get("args").and_then(string_array).unwrap_or_default(),
                })
            })
            .collect();
        if !candidates.is_empty() {
            return candidates;
        }
    }

    vec![LaunchCandidate {
        parts: vec![executable_name(profile).to_string()],
        args: Vec::new(),
    }]
}

// Returns the game's mod settings, or nothing when it has no mod support.
pub fn mod_config(profile: &Value) -> Option<&Value> {
    profile.get("mods").filter(|v| v.is_object())
}

// Returns the mod loader variant the game uses, if any.
pub fn mod_variant(profile: &Value) -> Option<&str> {
    mod_config(profile)?.get("variant")?.as_str()
}

// Returns how the mod loader attaches to the game, defaulting to hook.
pub fn mod_loader_mode(profile: &Value) -> &str {
    mod_config(profile)
        .and_then(|m| m.get("loaderMode"))
        .and_then(Value::as_str)
        .unwrap_or("hook")
}

// Returns the launch arguments that force DX11 when mods are on.
pub fn mod_force_dx11_args(profile: &Value) -> Vec<String> {
    mod_config(profile)
        .and_then(|m| m.get("forceDx11Args"))
        .and_then(string_array)
        .unwrap_or_default()
}

// Returns the game's GameBanana id, if it has one.
pub fn mod_gamebanana_id(profile: &Value) -> Option<u64> {
    mod_config(profile)?.get("gameBananaId")?.as_u64()
}

// Lists the mod loader ini values the game needs, as section, key and value text.
pub fn mod_ini_defaults(profile: &Value) -> Vec<(String, String, String)> {
    let Some(Value::Object(sections)) = mod_config(profile).and_then(|m| m.get("modIniDefaults"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (section, keys) in sections {
        let Value::Object(keys) = keys else {
            continue;
        };
        for (key, value) in keys {
            let text = match value {
                Value::String(s) => s.clone(),
                Value::Bool(b) => u8::from(*b).to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            out.push((section.clone(), key.clone(), text));
        }
    }
    out
}

// Tells whether the game's mod support is marked experimental.
pub fn mod_is_experimental(profile: &Value) -> bool {
    mod_config(profile)
        .and_then(|m| m.get("experimental"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// Reads a JSON array of strings, treating an empty array as missing.
fn string_array(v: &Value) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    if arr.is_empty() {
        return None;
    }
    Some(
        arr.iter()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect(),
    )
}
