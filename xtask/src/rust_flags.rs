// ------------ Rust Flags ------------
// The release build's compiler settings: a static vcruntime on Windows' own UCRT, this machine's paths remapped out of
// the binaries, a trimmed bundled SQLite, and the check that no local user or folder is left in what ships.

use std::path::{Path, PathBuf};
use std::process::Command;

const FLAG_SEPARATOR: char = '\x1f';

const SYSTEM_UCRT_FLAGS: &[&str] = &["-C", "link-arg=/NODEFAULTLIB:libucrt.lib", "-C", "link-arg=/DEFAULTLIB:ucrt.lib"];

const SQLITE_TRIM_FLAGS: &[&str] = &[
    "-USQLITE_ENABLE_COLUMN_METADATA",
    "-USQLITE_ENABLE_DBSTAT_VTAB",
    "-USQLITE_ENABLE_FTS3",
    "-USQLITE_ENABLE_FTS3_PARENTHESIS",
    "-USQLITE_ENABLE_FTS5",
    "-USQLITE_ENABLE_JSON1",
    "-USQLITE_ENABLE_LOAD_EXTENSION",
    "-USQLITE_ENABLE_RTREE",
    "-USQLITE_ENABLE_STAT4",
    "-USQLITE_SOUNDEX",
    "-DSQLITE_OMIT_JSON",
    "-DSQLITE_OMIT_LOAD_EXTENSION",
];

// Returns cargo's home folder, CARGO_HOME when set, else .cargo in the user's home.
pub fn cargo_home() -> PathBuf {
    std::env::var_os("CARGO_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::home_dir().join(".cargo"))
}

// Builds the flags that rename the home, cargo and repo paths in the binaries, skipping empty ones.
fn remap_flags(home: &Path, cargo_home: &Path, repo: &Path) -> Vec<String> {
    [(home, "home"), (cargo_home, "cargo"), (repo, "peebify")]
        .into_iter()
        .filter(|(from, _)| !from.as_os_str().is_empty())
        .flat_map(|(from, to)| ["--remap-path-prefix".to_string(), format!("{}={to}", from.display())])
        .collect()
}

// Joins the release flags, the remaps and the inherited flags into one encoded flag string.
fn encoded_rustflags(encoded: Option<&str>, plain: Option<&str>, remap: Vec<String>) -> String {
    let inherited: Vec<String> = match encoded.filter(|v| !v.is_empty()) {
        Some(encoded) => encoded.split(FLAG_SEPARATOR).map(str::to_string).collect(),
        None => plain.unwrap_or("").split_whitespace().map(str::to_string).collect(),
    };
    let mut flags: Vec<String> = ["-C", "target-feature=+crt-static"].iter().map(|f| f.to_string()).collect();
    flags.extend(SYSTEM_UCRT_FLAGS.iter().map(|f| f.to_string()));
    flags.extend(remap);
    flags.extend(inherited);
    flags.join(&FLAG_SEPARATOR.to_string())
}

// Gives a cargo command the release compiler flags and the trimmed SQLite build.
pub fn apply(cmd: &mut Command, root: &Path) {
    let encoded = std::env::var("CARGO_ENCODED_RUSTFLAGS").ok();
    let plain = std::env::var("RUSTFLAGS").ok();
    let remap = remap_flags(&crate::home_dir(), &cargo_home(), root);
    cmd.env("CARGO_ENCODED_RUSTFLAGS", encoded_rustflags(encoded.as_deref(), plain.as_deref(), remap));
    cmd.env("LIBSQLITE3_FLAGS", SQLITE_TRIM_FLAGS.join(" "));
    cmd.env_remove("RUSTFLAGS");
}

// Lists the local paths and user folder names that must not appear in a shipped file.
fn local_path_needles(home: &Path, repo: &Path, cargo_home: &Path, user: Option<&str>) -> Vec<String> {
    let mut needles: Vec<String> = Vec::new();
    let mut add = |value: String| {
        if value.chars().count() < 4 {
            return;
        }
        let slashed = value.replace('\\', "/");
        for v in [value, slashed] {
            if !needles.contains(&v) {
                needles.push(v);
            }
        }
    };
    add(home.display().to_string());
    add(repo.display().to_string());
    add(cargo_home.display().to_string());
    if let Some(user) = user.filter(|u| !u.is_empty()) {
        add(format!("\\Users\\{user}"));
        add(format!("\\Documents and Settings\\{user}"));
    }
    needles
}

// Returns the text as single bytes, or nothing when a character does not fit in one.
fn latin1(text: &str) -> Option<Vec<u8>> {
    text.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect()
}

// Returns the text as UTF-16 little-endian bytes.
fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

// Tells whether lowercased bytes hold the needle as narrow or wide text.
fn holds_folded(lowered: &[u8], needle: &str) -> bool {
    let lower = needle.to_lowercase();
    let narrow = latin1(&lower).is_some_and(|bytes| memchr::memmem::find(lowered, &bytes).is_some());
    narrow || memchr::memmem::find(lowered, &utf16le(&lower)).is_some()
}

// Returns the needles found in the bytes, ignoring case.
pub fn local_paths_in(bytes: &[u8], needles: &[String]) -> Vec<String> {
    let lowered = bytes.to_ascii_lowercase();
    needles.iter().filter(|needle| holds_folded(&lowered, needle)).cloned().collect()
}

// Returns the local paths of this machine found inside a file.
pub fn find_local_paths(file: &Path, root: &Path) -> Vec<String> {
    let bytes = std::fs::read(file).unwrap_or_default();
    let user = std::env::var("USERNAME").ok();
    let needles = local_path_needles(&crate::home_dir(), root, &cargo_home(), user.as_deref());
    local_paths_in(&bytes, &needles)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(encoded: &str) -> Vec<&str> {
        encoded.split(FLAG_SEPARATOR).collect()
    }

    #[test]
    fn release_flags_come_first_then_the_remaps_then_what_was_inherited() {
        let remap = remap_flags(Path::new(r"C:\Users\me"), Path::new(r"C:\Users\me\.cargo"), Path::new(r"D:\src\peebify"));
        let flags = encoded_rustflags(None, Some("  -C debuginfo=0   -Dwarnings "), remap);
        assert_eq!(
            split(&flags),
            [
                "-C",
                "target-feature=+crt-static",
                "-C",
                "link-arg=/NODEFAULTLIB:libucrt.lib",
                "-C",
                "link-arg=/DEFAULTLIB:ucrt.lib",
                "--remap-path-prefix",
                r"C:\Users\me=home",
                "--remap-path-prefix",
                r"C:\Users\me\.cargo=cargo",
                "--remap-path-prefix",
                r"D:\src\peebify=peebify",
                "-C",
                "debuginfo=0",
                "-Dwarnings",
            ]
        );
    }

    #[test]
    fn encoded_flags_win_over_plain_ones_unless_they_are_empty() {
        let encoded = format!("-C{FLAG_SEPARATOR}opt-level=1");
        let flags = encoded_rustflags(Some(&encoded), Some("-Dwarnings"), Vec::new());
        assert_eq!(split(&flags)[6..], ["-C", "opt-level=1"]);
        let flags = encoded_rustflags(Some(""), Some("-Dwarnings"), Vec::new());
        assert_eq!(split(&flags)[6..], ["-Dwarnings"]);
    }

    #[test]
    fn an_empty_path_is_not_remapped() {
        let remap = remap_flags(Path::new(""), Path::new(r"C:\c"), Path::new(r"C:\r"));
        assert_eq!(remap, ["--remap-path-prefix", r"C:\c=cargo", "--remap-path-prefix", r"C:\r=peebify"]);
    }

    #[test]
    fn the_sqlite_trim_drops_fts_json_rtree_and_extension_loading() {
        let flags = SQLITE_TRIM_FLAGS.join(" ");
        for wanted in ["-USQLITE_ENABLE_FTS5", "-DSQLITE_OMIT_JSON", "-USQLITE_ENABLE_RTREE", "-DSQLITE_OMIT_LOAD_EXTENSION"] {
            assert!(flags.contains(wanted), "{wanted}");
        }
    }

    #[test]
    fn needles_cover_both_slashes_and_the_user_folder() {
        let needles =
            local_path_needles(Path::new(r"C:\Users\me"), Path::new(r"C:\Users\me\src"), Path::new("C:"), Some("me"));
        assert_eq!(
            needles,
            [r"C:\Users\me", "C:/Users/me", r"C:\Users\me\src", "C:/Users/me/src", r"\Users\me", "/Users/me", r"\Documents and Settings\me", "/Documents and Settings/me"]
        );
    }

    #[test]
    fn local_paths_are_found_in_narrow_and_wide_text_at_any_offset_and_any_case() {
        let needles = vec![r"C:\Users\Me".to_string()];
        assert_eq!(local_paths_in(b"panic at c:\\users\\me\\x.rs", &needles), needles);
        let mut wide = vec![0u8];
        wide.extend(utf16le(r"C:\USERS\ME\file"));
        assert_eq!(local_paths_in(&wide, &needles), needles);
        assert!(local_paths_in(b"peebify\\launcher\\src\\main.rs", &needles).is_empty());
    }
}
