// ------------ Steam And Shortcuts ------------
// For games that also exist on Steam: finding and launching the Steam copy, and starting a game from outside the
// launcher through a non-Steam shortcut in each Steam user's library or a desktop shortcut.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use regex_lite::Regex;
use serde_json::{json, Value};
use tokio::process::{Child, Command};

use crate::backend::library::game_profiles;
use crate::backend::system::host::{self, App};
use crate::backend::system::platform::LAUNCH_FLAG;
use crate::backend::system::process;
use crate::backend::system::process::CREATE_NO_WINDOW;
use crate::backend::{arg_str, err_response, known_profile_or_error, ok_with};

// ------------ Steam Integration ------------
// For games that also exist on Steam. Detects whether an install came from Steam, finds steam.exe, and launches or
// uninstalls the game through it. Peebify installs, updates and repairs the Steam copy's files like any other install.

// Returns the game's Steam app id, or nothing when it is not on Steam.
pub fn app_id(profile: &Value) -> Option<&str> {
    profile.get("steamAppId")?.as_str()
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SteamSignal {
    Marker(PathBuf),
    Library(PathBuf),
}

impl std::fmt::Display for SteamSignal {
    // Names the kind of evidence and its path, for the log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Marker(path) => write!(f, "marker {}", path.display()),
            Self::Library(path) => write!(f, "library manifest {}", path.display()),
        }
    }
}

// Returns the Steam app id when the install came from Steam, else nothing.
pub fn detect(install_root: &Path, profile: &Value) -> Option<String> {
    detect_signal(install_root, profile).map(|(app_id, _)| app_id)
}

// Returns the Steam app id and the evidence that the install came from Steam, else nothing.
pub fn detect_signal(install_root: &Path, profile: &Value) -> Option<(String, SteamSignal)> {
    let expected = app_id(profile)?;
    let signal = matching_marker(install_root, profile, expected)
        .map(SteamSignal::Marker)
        .or_else(|| steam_library_manifest(install_root, expected).map(SteamSignal::Library))?;
    Some((expected.to_string(), signal))
}

// Returns the first app id file in the install that holds the expected Steam app id.
fn matching_marker(install_root: &Path, profile: &Value, expected: &str) -> Option<PathBuf> {
    marker_paths(profile).into_iter().find_map(|rel| {
        let path = rel
            .iter()
            .fold(install_root.to_path_buf(), |p, part| p.join(part));
        std::fs::read_to_string(&path)
            .is_ok_and(|body| body.trim() == expected)
            .then_some(path)
    })
}

// Returns the path parts of every app id file the profile lists.
fn marker_paths(profile: &Value) -> Vec<Vec<String>> {
    profile
        .get("steamAppIdFiles")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|parts| {
                    Some(
                        parts
                            .as_array()?
                            .iter()
                            .filter_map(|p| p.as_str().map(str::to_string))
                            .collect(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

// Finds the Steam library manifest for the app above the install, when it owns that folder.
fn steam_library_manifest(install_root: &Path, expected: &str) -> Option<PathBuf> {
    let manifest = format!("appmanifest_{expected}.acf");
    let mut below: Option<&Path> = None;
    let mut dir = Some(install_root);
    while let Some(current) = dir {
        if is_named(current, "common") {
            if let Some(steamapps) = current.parent() {
                let path = steamapps.join(&manifest);
                if is_named(steamapps, "steamapps")
                    && path.is_file()
                    && manifest_owns_folder(&path, below)
                {
                    return Some(path);
                }
            }
        }
        below = Some(current);
        dir = current.parent();
    }
    None
}

// Tells whether the manifest's install folder matches, trusting it when either cannot be read.
fn manifest_owns_folder(manifest: &Path, folder: Option<&Path>) -> bool {
    let Some(folder) = folder.and_then(Path::file_name).and_then(|n| n.to_str()) else {
        return true;
    };
    let Ok(body) = std::fs::read_to_string(manifest) else {
        return true;
    };
    match manifest_install_dir(&body) {
        Some(dir) => dir.eq_ignore_ascii_case(folder),
        None => true,
    }
}

// Reads the install folder name from a Steam app manifest.
fn manifest_install_dir(body: &str) -> Option<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r#"(?i)"installdir"\s*"([^"]*)""#).expect("static regex"));
    re.captures(body)?.get(1).map(|m| m.as_str())
}

// Tells whether the path's last part has the given name, ignoring case.
fn is_named(path: &Path, name: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(name))
}

// Finds steam.exe from the user's Steam registry keys, then the machine-wide one.
pub fn steam_exe() -> Option<PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam")
        .ok();
    if let Some(key) = hkcu {
        for value in ["SteamExe", "SteamPath"] {
            if let Ok(raw) = key.get_value::<String, _>(value) {
                if let Some(exe) = steam_exe_from(&raw) {
                    return Some(exe);
                }
            }
        }
    }

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SOFTWARE\Valve\Steam", KEY_READ | KEY_WOW64_32KEY)
        .ok()?;
    let raw = hklm.get_value::<String, _>("InstallPath").ok()?;
    steam_exe_from(&raw)
}

// Turns a registry path into steam.exe's path, or nothing when the file is not there.
fn steam_exe_from(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim().replace('/', "\\");
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(&raw);
    let exe = if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        path
    } else {
        path.join("steam.exe")
    };
    exe.is_file().then_some(exe)
}

// Starts the game through Steam with the given launch arguments.
pub async fn launch(steam_exe: &Path, app_id: &str, args: &[String]) -> Result<Child, String> {
    let mut argv = vec!["-applaunch".to_string(), app_id.to_string()];
    argv.extend_from_slice(args);
    spawn(steam_exe, &argv)
}

// Asks Steam to uninstall the game, which shows Steam's own prompt.
pub async fn request_uninstall(steam_exe: &Path, app_id: &str) -> Result<Child, String> {
    spawn(steam_exe, &[format!("steam://uninstall/{app_id}")])
}

// Runs steam.exe with the arguments, hidden and from its own folder.
fn spawn(steam_exe: &Path, args: &[String]) -> Result<Child, String> {
    let mut cmd = Command::new(steam_exe);
    cmd.args(args);
    if let Some(dir) = steam_exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.spawn().map_err(|e| e.to_string())
}

// ------------ Game Shortcuts ------------
// Starting a game from outside the launcher: a non-Steam game in each Steam user's library, running the launcher with
// --launch and the game's id, and carrying the game's own icon when it is installed.

const SHORTCUTS_FILE: [&str; 2] = ["config", "shortcuts.vdf"];

struct Target {
    id: String,
    name: String,
    launcher: PathBuf,
    icon: PathBuf,
}

// Works out what a shortcut to the game runs and which icon it shows.
async fn target(app: &App, profile: &'static Value) -> Result<Target, String> {
    let launcher = std::env::current_exe().map_err(|e| format!("Could not find the launcher's own file ({e})."))?;
    let launcher = PathBuf::from(crate::backend::system::fs_util::plain_path(&launcher));
    let id = game_profiles::profile_id(profile).to_string();
    let game = app.backend().game.clone();
    let icon = match game.resolve_install_root(&id, profile).await {
        Some(root) => Some(game_profiles::resolve_launch(&root, profile).0).filter(|exe| exe.is_file()),
        None => None,
    };
    let name = game_profiles::display_name(profile).to_string();
    Ok(Target { icon: icon.unwrap_or_else(|| launcher.clone()), id, name, launcher })
}

// Returns the arguments a shortcut passes the launcher to start the game.
fn launch_arguments(id: &str) -> String {
    format!("{LAUNCH_FLAG} {id}")
}

// ------------ Steam Library ------------
// Steam reads shortcuts.vdf when it starts and writes it back when it closes, so Steam has to be closed for the change
// to stay. A game already added with the same program and arguments is left alone.

// Lists every Steam user's shortcuts file on this PC.
fn shortcut_files(steam_root: &Path) -> Vec<PathBuf> {
    let Ok(users) = std::fs::read_dir(steam_root.join("userdata")) else {
        return Vec::new();
    };
    users
        .flatten()
        .filter(|user| user.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit()))
        .map(|user| user.path())
        .filter(|user| user.file_name().is_some_and(|name| name != "0") && user.join(SHORTCUTS_FILE[0]).is_dir())
        .map(|user| SHORTCUTS_FILE.iter().fold(user, |path, part| path.join(part)))
        .collect()
}

// Builds the Steam entry for the game, with the app id Steam itself would give it.
fn steam_entry(target: &Target) -> Vec<(String, Node)> {
    let exe = format!("\"{}\"", target.launcher.display());
    let start = format!("\"{}\"", target.launcher.parent().unwrap_or(Path::new("")).display());
    let app_id = (crc32(format!("{exe}{}", target.name).as_bytes()) | 0x8000_0000) as i32;
    let text = |value: &str| Node::Text(value.to_string());
    vec![
        ("appid".into(), Node::Int(app_id)),
        ("AppName".into(), text(&target.name)),
        ("Exe".into(), text(&exe)),
        ("StartDir".into(), text(&start)),
        ("icon".into(), text(&target.icon.to_string_lossy())),
        ("ShortcutPath".into(), text("")),
        ("LaunchOptions".into(), text(&launch_arguments(&target.id))),
        ("IsHidden".into(), Node::Int(0)),
        ("AllowDesktopConfig".into(), Node::Int(1)),
        ("AllowOverlay".into(), Node::Int(1)),
        ("OpenVR".into(), Node::Int(0)),
        ("Devkit".into(), Node::Int(0)),
        ("DevkitGameID".into(), text("")),
        ("DevkitOverrideAppID".into(), Node::Int(0)),
        ("LastPlayTime".into(), Node::Int(0)),
        ("FlatpakAppID".into(), text("")),
        ("tags".into(), Node::Map(Vec::new())),
    ]
}

// Adds the entry to a shortcuts file's contents, or gives nothing when the same game is already there.
fn with_entry(contents: Option<&[u8]>, entry: Vec<(String, Node)>) -> Result<Option<Vec<u8>>, String> {
    let mut top = match contents {
        Some(bytes) if !bytes.is_empty() => parse(bytes)?,
        _ => Vec::new(),
    };
    if !top.iter().any(|(name, node)| name.eq_ignore_ascii_case("shortcuts") && matches!(node, Node::Map(_))) {
        top.push(("shortcuts".to_string(), Node::Map(Vec::new())));
    }
    let Some(Node::Map(list)) = top.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case("shortcuts")).map(|(_, n)| n)
    else {
        return Err("Steam's shortcuts file has no shortcut list.".to_string());
    };
    let same = |other: &[(String, Node)]| {
        ["exe", "LaunchOptions"].iter().all(|key| text(other, key) == text(&entry, key))
    };
    if list.iter().any(|(_, node)| matches!(node, Node::Map(other) if same(other))) {
        return Ok(None);
    }
    let next = list.iter().filter_map(|(name, _)| name.parse::<usize>().ok()).max().map_or(0, |last| last + 1);
    list.push((next.to_string(), Node::Map(entry)));
    Ok(Some(write(&top)))
}

// Adds the game to every Steam user's library, telling how many libraries got it.
fn add_to_libraries(steam_root: &Path, target: &Target) -> Result<usize, String> {
    let files = shortcut_files(steam_root);
    if files.is_empty() {
        return Err("No Steam account has signed in on this PC yet.".to_string());
    }
    let mut added = 0;
    for file in files {
        let contents = std::fs::read(&file).ok();
        let Some(updated) = with_entry(contents.as_deref(), steam_entry(target))? else {
            continue;
        };
        crate::backend::system::fs_util::write_atomic(&file, &updated)?;
        added += 1;
    }
    Ok(added)
}

// Handles the Add to Steam command, refusing while Steam runs since it would overwrite the change.
pub(in crate::backend) async fn add_to_steam(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match known_profile_or_error(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let Some(steam_root) = steam_exe().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        return Ok(err_response("Steam isn't installed on this PC."));
    };
    if process::is_process_running("steam.exe").await {
        return Ok(err_response("Close Steam first, then add the game again. Steam rewrites its library when it closes."));
    }
    let target = match target(app, profile).await {
        Ok(target) => target,
        Err(e) => return Ok(err_response(e)),
    };
    let name = target.name.clone();
    let added = host::spawn_blocking(move || add_to_libraries(&steam_root, &target)).await.map_err(|e| e.to_string())?;
    Ok(match added {
        Ok(count) => {
            log::info!("[shortcuts] added {name} to {count} Steam librar{}", if count == 1 { "y" } else { "ies" });
            ok_with(json!({ "added": count }))
        }
        Err(e) => {
            log::warn!("[shortcuts] could not add {name} to Steam: {e}");
            err_response(e)
        }
    })
}

// ------------ Steam Shortcuts File ------------
// Steam's binary key-value format in shortcuts.vdf: a map is 0x00, its name, its entries and 0x08; text is 0x01, a
// name and zero-ended text; a number is 0x02, a name and four little-endian bytes. Floats and 64-bit numbers are kept.

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Map(Vec<(String, Node)>),
    Text(String),
    Int(i32),
    Raw(u8, Vec<u8>),
}

const MAP: u8 = 0x00;
const TEXT: u8 = 0x01;
const INT: u8 = 0x02;
const FLOAT: u8 = 0x03;
const WIDE_INT: u8 = 0x07;
const END: u8 = 0x08;

// Reads a whole shortcuts file into its top-level entries.
fn parse(bytes: &[u8]) -> Result<Vec<(String, Node)>, String> {
    let mut at = 0;
    let entries = read_map(bytes, &mut at)?;
    Ok(entries)
}

// Reads map entries up to the map's end byte or the end of the file.
fn read_map(bytes: &[u8], at: &mut usize) -> Result<Vec<(String, Node)>, String> {
    let mut entries = Vec::new();
    while let Some(&kind) = bytes.get(*at) {
        *at += 1;
        if kind == END {
            return Ok(entries);
        }
        let name = read_text(bytes, at)?;
        let node = match kind {
            MAP => Node::Map(read_map(bytes, at)?),
            TEXT => Node::Text(read_text(bytes, at)?),
            INT => {
                let raw = take(bytes, at, 4)?;
                Node::Int(i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
            FLOAT => Node::Raw(kind, take(bytes, at, 4)?.to_vec()),
            WIDE_INT => Node::Raw(kind, take(bytes, at, 8)?.to_vec()),
            other => return Err(format!("Steam's shortcuts file has a value type Peebify doesn't know ({other})")),
        };
        entries.push((name, node));
    }
    Ok(entries)
}

// Reads zero-ended text and moves past its zero.
fn read_text(bytes: &[u8], at: &mut usize) -> Result<String, String> {
    let rest = bytes.get(*at..).unwrap_or_default();
    let end = rest.iter().position(|b| *b == 0).ok_or("Steam's shortcuts file ends in the middle of a name")?;
    *at += end + 1;
    Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
}

// Takes the next few bytes, failing when the file ends first.
fn take<'a>(bytes: &'a [u8], at: &mut usize, count: usize) -> Result<&'a [u8], String> {
    let raw = bytes.get(*at..*at + count).ok_or("Steam's shortcuts file ends in the middle of a number")?;
    *at += count;
    Ok(raw)
}

// Writes top-level entries back in Steam's format, closing the file the way Steam does.
fn write(entries: &[(String, Node)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_entries(&mut out, entries);
    out.push(END);
    out
}

// Writes each entry with its type byte and name, closing every nested map.
fn write_entries(out: &mut Vec<u8>, entries: &[(String, Node)]) {
    for (name, node) in entries {
        let kind = match node {
            Node::Map(_) => MAP,
            Node::Text(_) => TEXT,
            Node::Int(_) => INT,
            Node::Raw(kind, _) => *kind,
        };
        out.push(kind);
        out.extend(name.as_bytes());
        out.push(0);
        match node {
            Node::Map(children) => {
                write_entries(out, children);
                out.push(END);
            }
            Node::Text(text) => {
                out.extend(text.as_bytes());
                out.push(0);
            }
            Node::Int(value) => out.extend(value.to_le_bytes()),
            Node::Raw(_, raw) => out.extend(raw),
        }
    }
}

// Returns a text value from a shortcut by name, ignoring case as Steam does.
fn text<'a>(entry: &'a [(String, Node)], name: &str) -> Option<&'a str> {
    entry.iter().find_map(|(key, node)| match node {
        Node::Text(text) if key.eq_ignore_ascii_case(name) => Some(text.as_str()),
        _ => None,
    })
}

// Returns the CRC-32 of the bytes, which Steam builds a shortcut's app id from.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Steam Integration Tests ------------

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peebify-steam-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn profile() -> Value {
        serde_json::json!({
            "steamAppId": "3513350",
            "steamAppIdFiles": [["Client", "steam_appid.txt"]],
        })
    }

    #[test]
    fn marker_signal_names_the_marker_file() {
        let root = scratch("marker");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        std::fs::write(root.join("Client").join("steam_appid.txt"), "3513350\n").unwrap();
        let found = detect_signal(&root, &profile());
        assert_eq!(
            found,
            Some((
                "3513350".to_string(),
                SteamSignal::Marker(root.join("Client").join("steam_appid.txt"))
            ))
        );
        assert_eq!(detect(&root, &profile()), Some("3513350".to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn library_signal_names_the_app_manifest() {
        let base = scratch("library");
        let steamapps = base.join("steamapps");
        let root = steamapps.join("common").join("Wuthering Waves");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(steamapps.join("appmanifest_3513350.acf"), "").unwrap();
        assert_eq!(
            detect_signal(&root, &profile()),
            Some((
                "3513350".to_string(),
                SteamSignal::Library(steamapps.join("appmanifest_3513350.acf"))
            ))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn library_signal_ignores_sibling_of_install_dir() {
        let base = scratch("sibling");
        let steamapps = base.join("steamapps");
        let steam_copy = steamapps.join("common").join("Wuthering Waves");
        let own_copy = steamapps.join("common").join("WuWa-Peebify");
        std::fs::create_dir_all(&steam_copy).unwrap();
        std::fs::create_dir_all(own_copy.join("Client")).unwrap();
        std::fs::write(
            steamapps.join("appmanifest_3513350.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"3513350\"\n\t\"installdir\"\t\t\"Wuthering Waves\"\n}\n",
        )
        .unwrap();
        let manifest = steamapps.join("appmanifest_3513350.acf");
        assert_eq!(
            detect_signal(&steam_copy, &profile()),
            Some(("3513350".to_string(), SteamSignal::Library(manifest.clone())))
        );
        assert_eq!(
            detect_signal(&steam_copy.join("Client"), &profile()),
            Some(("3513350".to_string(), SteamSignal::Library(manifest)))
        );
        assert_eq!(detect_signal(&own_copy, &profile()), None);
        assert_eq!(detect_signal(&own_copy.join("Client"), &profile()), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest_install_dir_is_case_insensitive_key() {
        assert_eq!(
            manifest_install_dir("\"AppState\" { \"InstallDir\" \"Game\" }"),
            Some("Game")
        );
        assert_eq!(manifest_install_dir("\"AppState\" { }"), None);
    }

    #[test]
    fn wrong_marker_and_no_manifest_is_not_steam() {
        let root = scratch("none");
        std::fs::create_dir_all(root.join("Client")).unwrap();
        std::fs::write(root.join("Client").join("steam_appid.txt"), "4162040").unwrap();
        assert_eq!(detect_signal(&root, &profile()), None);
        assert_eq!(detect(&root, &profile()), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------ Game Shortcuts Tests ------------
    // The Steam entry and its app id, and a game added once only.

    fn target() -> Target {
        Target {
            id: "hsr".to_string(),
            name: "Honkai: Star Rail".to_string(),
            launcher: PathBuf::from(r"C:\Peebify\Peebify Launcher.exe"),
            icon: PathBuf::from(r"C:\Games\StarRail.exe"),
        }
    }

    #[test]
    fn a_game_is_added_once_and_numbered_after_the_last_entry() {
        let first = with_entry(None, steam_entry(&target())).unwrap().unwrap();
        let top = super::parse(&first).unwrap();
        let Node::Map(list) = &top[0].1 else { panic!("no list") };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, "0");
        let Node::Map(entry) = &list[0].1 else { panic!("no entry") };
        assert_eq!(super::text(entry, "LaunchOptions"), Some("--launch hsr"));
        assert_eq!(super::text(entry, "exe"), Some(r#""C:\Peebify\Peebify Launcher.exe""#));
        assert!(matches!(entry[0].1, Node::Int(id) if id < 0));
        assert_eq!(with_entry(Some(&first), steam_entry(&target())).unwrap(), None);
        let other = Target { id: "zzz".to_string(), ..target() };
        let second = with_entry(Some(&first), steam_entry(&other)).unwrap().unwrap();
        let Node::Map(list) = &super::parse(&second).unwrap()[0].1 else { panic!("no list") };
        assert_eq!(list.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["0", "1"]);
    }

    // ------------ Steam Shortcuts File Tests ------------
    // A file read and written back unchanged, a new entry appended, and the checksum against a known value.

    fn sample() -> Vec<(String, Node)> {
        let entry = vec![
            ("appid".to_string(), Node::Int(-123)),
            ("AppName".to_string(), Node::Text("Game".to_string())),
            ("LastPlayTime".to_string(), Node::Raw(WIDE_INT, vec![1, 2, 3, 4, 5, 6, 7, 8])),
            ("tags".to_string(), Node::Map(Vec::new())),
        ];
        vec![("shortcuts".to_string(), Node::Map(vec![("0".to_string(), Node::Map(entry))]))]
    }

    #[test]
    fn a_file_reads_back_as_it_was_written() {
        let bytes = write(&sample());
        assert_eq!(&bytes[..11], b"\x00shortcuts\x00");
        assert!(bytes.ends_with(&[END, END, END, END]));
        assert_eq!(parse(&bytes).unwrap(), sample());
        assert_eq!(write(&parse(&bytes).unwrap()), bytes);
        assert_eq!(parse(&[]).unwrap(), Vec::new());
        assert!(parse(b"\x01name\x00no end").is_err());
        assert!(parse(b"\x09odd\x00").is_err());
    }

    #[test]
    fn a_shortcut_text_is_found_whatever_its_case() {
        let Node::Map(list) = &sample()[0].1 else { panic!() };
        let Node::Map(entry) = &list[0].1 else { panic!() };
        assert_eq!(text(entry, "appname"), Some("Game"));
        assert_eq!(text(entry, "exe"), None);
    }

    #[test]
    fn the_checksum_matches_the_standard_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }
}
