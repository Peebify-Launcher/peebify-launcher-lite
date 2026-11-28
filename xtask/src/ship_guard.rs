// ------------ Ship Guard ------------
// Checks what a release ships: no source, tooling or key material in the payload, only still images and icons in the
// embedded launcher/assets, and a launcher that carries the SHA-256 of every elevated helper shipped beside it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::release_signing::TOOLING_MARKERS;

const FORBIDDEN_EXTENSIONS: &[&str] = &[
    ".js", ".mjs", ".cjs", ".ts", ".tsx", ".jsx", ".rs", ".toml", ".lock", ".ps1", ".bat", ".cmd", ".sh", ".py", ".key",
    ".pem", ".p12", ".pfx", ".crt", ".cer", ".sig", ".map", ".env", ".bak", ".log", ".md", ".sample",
];

const PUBLIC_EXTENSIONS: &[&str] = &[".png", ".webp", ".jpg", ".jpeg", ".svg", ".ico"];
const MOVING_EXTENSIONS: &[&str] = &[".mp4", ".webm", ".mkv", ".mov", ".avi", ".gif"];

// Returns a file name's last extension with its dot, or nothing for dotfiles and bare names.
pub fn extname(name: &str) -> String {
    match name.rfind('.') {
        Some(at) if at > 0 => name[at..].to_string(),
        _ => String::new(),
    }
}

// Returns a path's file name, or an empty string when it has none.
fn file_name(file: &Path) -> String {
    file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

// Returns the build tooling's own folder.
fn tooling_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

// Returns the names of every file in the build tooling's folder.
pub fn tooling_names() -> BTreeSet<String> {
    crate::list_files(&tooling_dir()).iter().map(|(file, _)| file_name(file)).collect()
}

// Returns the signing names plus every distinctive tooling file name in its spellings.
pub fn markers_from(names: &BTreeSet<String>) -> Vec<String> {
    let mut markers: Vec<String> = TOOLING_MARKERS.iter().map(|m| m.to_string()).collect();
    for name in names {
        let stem = name.strip_suffix(&extname(name)).unwrap_or(name);
        if !stem.contains('_') {
            continue;
        }
        for marker in [name.clone(), stem.to_string(), stem.replace('_', "-")] {
            if !markers.contains(&marker) {
                markers.push(marker);
            }
        }
    }
    markers
}

// Returns the words whose presence in a shipped file means tooling leaked into it.
pub fn tooling_markers() -> Vec<String> {
    markers_from(&tooling_names())
}

// Returns why a file must not ship, such as source or key material, or nothing when it may.
pub fn forbidden_reason(name: &str, names: &BTreeSet<String>) -> Option<String> {
    let ext = extname(name).to_lowercase();
    if FORBIDDEN_EXTENSIONS.contains(&ext.as_str()) {
        return Some(format!("a {ext} file is source, tooling or key material"));
    }
    if name.starts_with('.') {
        return Some("dotfiles are local configuration".into());
    }
    if names.contains(name) {
        return Some("it shares a name with a file in xtask/".into());
    }
    None
}

// Returns the text as UTF-16 little-endian bytes.
fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

// Returns the markers found in the bytes as narrow or wide text.
pub fn markers_in(bytes: &[u8], markers: &[String]) -> Vec<String> {
    markers
        .iter()
        .filter(|m| memchr::memmem::find(bytes, m.as_bytes()).is_some() || memchr::memmem::find(bytes, &utf16le(m)).is_some())
        .cloned()
        .collect()
}

// Returns the tooling markers found inside a file.
pub fn find_tooling_markers(file: &Path) -> Vec<String> {
    markers_in(&std::fs::read(file).unwrap_or_default(), &tooling_markers())
}

// Tells whether the payload list allows a file, by exact name or a whole listed folder.
pub fn expected_allows(expected: &[String], name: &str) -> bool {
    expected.iter().any(|e| if e.ends_with('/') { name.starts_with(e.as_str()) } else { name == e })
}

// Lists every payload problem: unlisted, forbidden or tooling-tainted files and missing ones.
pub fn payload_problems(payload_dir: &Path, expected: &[String]) -> Vec<String> {
    let names = tooling_names();
    let markers = markers_from(&names);
    let files: Vec<PathBuf> = crate::list_files(payload_dir).into_iter().map(|(f, _)| f).collect();
    let mut problems = Vec::new();
    for file in &files {
        let name = crate::rel(payload_dir, file);
        if !expected_allows(expected, &name) {
            problems.push(format!("{name}: not part of the payload list"));
        }
        if let Some(reason) = forbidden_reason(&file_name(file), &names) {
            problems.push(format!("{name}: {reason}"));
        }
        let found = markers_in(&std::fs::read(file).unwrap_or_default(), &markers);
        if !found.is_empty() {
            problems.push(format!("{name}: mentions {}", found.join(", ")));
        }
    }
    let present: BTreeSet<String> = files.iter().map(|f| crate::rel(payload_dir, f)).collect();
    for e in expected.iter().filter(|e| !e.ends_with('/')) {
        if !present.contains(e) {
            problems.push(format!("{e}: expected in the payload but missing"));
        }
    }
    problems
}

// Returns why an embedded asset may not ship, such as a video, or nothing for a still image or icon.
pub fn public_problem(name: &str) -> Option<String> {
    let ext = extname(name).to_lowercase();
    if MOVING_EXTENSIONS.contains(&ext.as_str()) {
        return Some(format!("{name}: builds carry only still wallpapers; animations come from the server feed"));
    }
    if !PUBLIC_EXTENSIONS.contains(&ext.as_str()) {
        let kind = if ext.is_empty() { "extensionless".to_string() } else { ext };
        return Some(format!("{name}: a {kind} file is not a still image or icon"));
    }
    None
}

// Lists every problem with the embedded launcher assets.
pub fn public_problems(public_dir: &Path) -> Vec<String> {
    let names = tooling_names();
    let markers = markers_from(&names);
    let mut problems = Vec::new();
    for (file, _) in crate::list_files(public_dir) {
        let name = crate::rel(public_dir, &file);
        problems.extend(public_problem(&name));
        if let Some(reason) = forbidden_reason(&file_name(&file), &names) {
            problems.push(format!("{name}: {reason}"));
        }
        if extname(&name).to_lowercase() == ".svg" {
            let found = markers_in(&std::fs::read(&file).unwrap_or_default(), &markers);
            if !found.is_empty() {
                problems.push(format!("{name}: mentions {}", found.join(", ")));
            }
        }
    }
    problems
}

// Lists each elevated helper whose SHA-256 the launcher does not carry, and any count mismatch.
pub fn digest_problems(launcher: &str, launcher_bytes: &[u8], helpers: &[(String, Vec<u8>)], listed: usize) -> Vec<String> {
    if listed == 0 {
        return vec![format!("no elevated helper is listed, so {launcher}'s helper table cannot be checked")];
    }
    let mut problems = Vec::new();
    if helpers.len() != listed {
        problems.push(format!(
            "{listed} elevated helpers are listed but {} were found to check against {launcher}",
            helpers.len()
        ));
    }
    for (name, bytes) in helpers {
        if memchr::memmem::find(launcher_bytes, Sha256::digest(bytes).as_slice()).is_some() {
            continue;
        }
        problems.push(format!(
            "{name}: its SHA-256 is not in {launcher}, so the launcher would refuse to run it as administrator. Build the \
             helpers before the launcher and ship those same files."
        ));
    }
    problems
}

// Reads the launcher and helper files and lists the helpers the launcher would refuse to run.
pub fn helper_digest_problems(launcher_exe: &Path, helper_exes: &[PathBuf], listed: usize) -> Vec<String> {
    let helpers: Vec<(String, Vec<u8>)> =
        helper_exes.iter().map(|f| (file_name(f), std::fs::read(f).unwrap_or_default())).collect();
    digest_problems(&file_name(launcher_exe), &std::fs::read(launcher_exe).unwrap_or_default(), &helpers, listed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn extensions_follow_node_path_extname() {
        assert_eq!(extname("7z.exe"), ".exe");
        assert_eq!(extname("payload.tar.xz"), ".xz");
        assert_eq!(extname(".env"), "");
        assert_eq!(extname("README"), "");
    }

    #[test]
    fn source_tooling_keys_and_dotfiles_are_forbidden() {
        let tooling = names(&["ship_guard.rs", "main.rs"]);
        assert!(forbidden_reason("private.KEY", &tooling).unwrap().contains(".key file"));
        assert!(forbidden_reason("setup.exe.sig", &tooling).is_some());
        assert!(forbidden_reason("notes.md", &tooling).is_some());
        assert_eq!(forbidden_reason(".npmrc", &tooling).as_deref(), Some("dotfiles are local configuration"));
        assert!(forbidden_reason("7z.exe", &tooling).is_none());
        assert!(forbidden_reason("7z-LICENSE.txt", &tooling).is_none());
    }

    #[test]
    fn markers_hold_the_signing_names_and_the_distinctive_tooling_file_names() {
        let markers = markers_from(&names(&["ship_guard.rs", "main.rs", "pe.rs", "Cargo.toml"]));
        for wanted in ["PEEBIFY_LITE_SIGNING_KEY", "peebify-lite-release.key", "ship_guard.rs", "ship_guard", "ship-guard"] {
            assert!(markers.iter().any(|m| m == wanted), "{wanted}");
        }
        assert!(!markers.iter().any(|m| m == "main.rs" || m == "pe.rs" || m == "Cargo.toml"));
    }

    #[test]
    fn this_crates_own_files_feed_the_markers() {
        let markers = tooling_markers();
        for wanted in ["build_installer.rs", "release-signing", "rust_flags", "dna-wallpaper"] {
            assert!(markers.iter().any(|m| m == wanted), "{wanted} in {markers:?}");
        }
    }

    #[test]
    fn markers_are_found_in_narrow_and_wide_text() {
        let markers = vec!["build_installer".to_string(), "ship-guard".to_string()];
        assert_eq!(markers_in(b"..build_installer..", &markers), ["build_installer"]);
        let mut wide = vec![7u8];
        wide.extend(utf16le("run ship-guard"));
        assert_eq!(markers_in(&wide, &markers), ["ship-guard"]);
        assert!(markers_in(b"BUILD_INSTALLER", &markers).is_empty());
    }

    #[test]
    fn the_payload_list_allows_files_and_whole_folders() {
        let expected = vec!["Peebify Launcher.exe".to_string(), "icons/".to_string()];
        assert!(expected_allows(&expected, "Peebify Launcher.exe"));
        assert!(expected_allows(&expected, "icons/app.png"));
        assert!(!expected_allows(&expected, "resources/extra.exe"));
    }

    #[test]
    fn public_assets_are_still_images_and_icons_only() {
        assert!(public_problem("icons/genshin.webp").is_none());
        assert!(public_problem("icons/app.PNG").is_none());
        assert!(public_problem("wallpaper.mp4").unwrap().contains("only still wallpapers"));
        assert!(public_problem("intro.gif").unwrap().contains("only still wallpapers"));
        assert!(public_problem("notes.txt").unwrap().contains("a .txt file is not"));
        assert!(public_problem("LICENSE").unwrap().contains("extensionless"));
    }

    #[test]
    fn this_repos_assets_pass_the_public_check() {
        let problems = public_problems(&crate::repo_root().join("launcher").join("assets"));
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn every_elevated_helper_must_be_hashed_into_the_launcher() {
        let fps = ("peebify-fps-helper.exe".to_string(), b"fps".to_vec());
        let shim = ("peebify-launch-shim.exe".to_string(), b"shim".to_vec());
        let mut launcher = b"MZ...".to_vec();
        launcher.extend_from_slice(Sha256::digest(b"fps").as_slice());
        assert!(digest_problems("launcher.exe", &launcher, std::slice::from_ref(&fps), 1).is_empty());
        let problems = digest_problems("launcher.exe", &launcher, &[fps.clone(), shim], 2);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("peebify-launch-shim.exe: its SHA-256 is not in launcher.exe"));
        assert!(digest_problems("launcher.exe", &launcher, &[fps], 2)[0].contains("2 elevated helpers are listed but 1"));
        assert!(digest_problems("launcher.exe", &launcher, &[], 0)[0].contains("no elevated helper is listed"));
    }
}
