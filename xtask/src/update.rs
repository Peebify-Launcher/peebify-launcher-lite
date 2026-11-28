// ------------ Dependency Update ------------
// Takes every semver-compatible update of the whole lockfile (`cargo update --verbose`), then lists what still has a
// newer major version, from cargo's own "available" notes. Major bumps stay a manual edit of the Cargo.toml files.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;

const TAG: &str = "update";

#[derive(Debug, PartialEq, Eq)]
pub struct Behind {
    pub name: String,
    pub current: String,
    pub available: String,
}

// Returns a version without its leading v and surrounding spaces.
fn bare(version: &str) -> String {
    version.trim().trim_start_matches('v').to_string()
}

// Reads cargo's available and latest notes into a sorted list of crates a major version behind.
pub fn parse_behind(output: &str) -> Vec<Behind> {
    let mut found: Vec<Behind> = Vec::new();
    for line in output.lines() {
        let Some((head, note)) = line.split_once("(available: ").or_else(|| line.split_once("(latest: ")) else { continue };
        let words: Vec<&str> = head.split_whitespace().collect();
        let (Some(name), Some(current)) = (words.get(1), words.last()) else { continue };
        let available = note.split([',', ')']).next().unwrap_or("");
        if words.len() < 3 || available.trim().is_empty() || found.iter().any(|b| b.name == *name) {
            continue;
        }
        found.push(Behind { name: name.to_string(), current: bare(current), available: bare(available) });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

// Returns every dependency a Cargo.toml names, under its real package name.
pub fn dependency_names(manifest: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut in_dependencies = false;
    for line in manifest.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            let header = header.trim_end_matches(']');
            in_dependencies = header.ends_with("dependencies");
            if let Some((_, name)) = header.rsplit_once("dependencies.") {
                names.insert(name.trim_matches('"').to_string());
            }
            continue;
        }
        if !in_dependencies {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let renamed = value.split_once("package").and_then(|(_, rest)| rest.split('"').nth(1));
        let name = renamed.unwrap_or_else(|| key.trim().split('.').next().unwrap_or("").trim_matches('"'));
        if !name.is_empty() && !name.starts_with('#') {
            names.insert(name.to_string());
        }
    }
    names
}

// Reads the workspace Cargo.toml and those of all its members.
fn workspace_manifests(root: &Path) -> Vec<String> {
    let workspace = std::fs::read_to_string(root.join("Cargo.toml")).unwrap_or_default();
    let members = workspace.split_once("members").and_then(|(_, rest)| rest.split_once('[')).and_then(|(_, rest)| rest.split_once(']'));
    let mut manifests = vec![workspace.clone()];
    if let Some((list, _)) = members {
        for member in list.split('"').skip(1).step_by(2) {
            manifests.extend(std::fs::read_to_string(root.join(member).join("Cargo.toml")).ok());
        }
    }
    manifests
}

// Formats one behind crate as an aligned report line.
fn row(b: &Behind, width: usize) -> String {
    format!("[{TAG}]   {:<width$}  {} -> {}", b.name, b.current, b.available)
}

// Builds the report, listing the repo's own dependencies before ones pulled in by other crates.
pub fn report(behind: &[Behind], direct: &BTreeSet<String>) -> Vec<String> {
    if behind.is_empty() {
        return vec![format!("[{TAG}] nothing is a major version behind")];
    }
    let (own, pulled): (Vec<&Behind>, Vec<&Behind>) = behind.iter().partition(|b| direct.contains(&b.name));
    let width = behind.iter().map(|b| b.name.len()).max().unwrap_or(0);
    let mut lines = Vec::new();
    if !own.is_empty() {
        lines.push(format!("[{TAG}] still a major version behind, update by hand in Cargo.toml:"));
        lines.extend(own.iter().map(|b| row(b, width)));
    }
    if !pulled.is_empty() {
        lines.push(format!("[{TAG}] pulled in by other crates, they move when those do:"));
        lines.extend(pulled.iter().map(|b| row(b, width)));
    }
    lines
}

// Runs cargo update, echoing its output, then reports what is still a major version behind.
pub fn main(args: &[String]) {
    let root = crate::repo_root();
    let mut cmd = crate::cargo();
    cmd.current_dir(&root).args(["update", "--verbose"]).args(args).stderr(Stdio::piped());
    println!("[{TAG}] $ cargo update --verbose {}", args.join(" "));
    let mut child = cmd.spawn().unwrap_or_else(|e| crate::fail(TAG, &format!("cargo could not be started: {e}")));
    let mut output = String::new();
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            eprintln!("{line}");
            output.push_str(&line);
            output.push('\n');
        }
    }
    let status = child.wait().unwrap_or_else(|e| crate::fail(TAG, &format!("cargo did not finish: {e}")));
    if !status.success() {
        crate::fail(TAG, &format!("cargo update exited with {}", status.code().map_or("no exit code".into(), |c| c.to_string())));
    }
    let direct: BTreeSet<String> = workspace_manifests(&root).iter().flat_map(|m| dependency_names(m)).collect();
    println!();
    for line in report(&parse_behind(&output), &direct) {
        println!("{line}");
    }
    println!("[{TAG}] then run cargo check --workspace --tests and cargo test --workspace");
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "    Updating crates.io index
     Locking 31 packages to highest compatible versions
    Updating aes v0.9.3 -> v0.9.4
   Unchanged lzma-rust2 v0.24.0 (available: v0.25.0)
   Unchanged rfd v0.17.2 (available: v0.18.0)
    Updating toml v1.1.8+spec-1.1.0 -> v1.2.1+spec-1.1.0
    Updating foo v1.0.0 -> v1.0.1 (available: v2.0.0, requires Rust 1.120)
   Unchanged windows-core v0.62.2 (available: v0.100.0)
   Unchanged windows-numerics v0.3.1 (latest: v0.100.0)
note: to see how you depend on a package, run `cargo tree --invert <dep>@<ver>`
";

    #[test]
    fn the_available_notes_become_the_list_of_major_updates() {
        let behind = parse_behind(SAMPLE);
        let names: Vec<_> = behind.iter().map(|b| (b.name.as_str(), b.current.as_str(), b.available.as_str())).collect();
        assert_eq!(
            names,
            [
                ("foo", "1.0.1", "2.0.0"),
                ("lzma-rust2", "0.24.0", "0.25.0"),
                ("rfd", "0.17.2", "0.18.0"),
                ("windows-core", "0.62.2", "0.100.0"),
                ("windows-numerics", "0.3.1", "0.100.0"),
            ]
        );
        assert!(parse_behind("    Updating aes v0.9.3 -> v0.9.4\n").is_empty());
    }

    #[test]
    fn dependency_names_come_from_every_dependency_table() {
        let manifest = "[package]\nname = \"x\"\nversion = \"1.0.0\"\n\n[dependencies]\nrfd = { version = \"0.17\" }\n\
            serde.workspace = true\nmy-zip = { package = \"zip\", version = \"2\" }\n\n[target.'cfg(windows)'.dependencies]\n\
            windows-core = \"0.62\"\n\n[build-dependencies]\nembed-resource = \"3\"\n\n[dependencies.winreg]\nversion = \"0.56\"\n\n\
            [features]\nstub = []\n";
        let names = dependency_names(manifest);
        let expected = ["embed-resource", "rfd", "serde", "windows-core", "winreg", "zip"];
        assert_eq!(names.iter().map(String::as_str).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn the_report_puts_our_own_dependencies_first() {
        let direct: BTreeSet<String> = ["rfd".to_string()].into();
        let lines = report(&parse_behind(SAMPLE), &direct);
        assert_eq!(lines[0], "[update] still a major version behind, update by hand in Cargo.toml:");
        assert_eq!(lines[1], "[update]   rfd               0.17.2 -> 0.18.0");
        assert_eq!(lines[2], "[update] pulled in by other crates, they move when those do:");
        assert_eq!(lines.len(), 7);
        assert_eq!(report(&[], &direct), ["[update] nothing is a major version behind"]);
    }

    #[test]
    fn this_workspace_names_its_direct_dependencies() {
        let direct: BTreeSet<String> = workspace_manifests(&crate::repo_root()).iter().flat_map(|m| dependency_names(m)).collect();
        for wanted in ["rfd", "rusqlite", "windows-core", "lzma-rust2", "sha2"] {
            assert!(direct.contains(wanted), "{wanted}");
        }
        assert!(!direct.contains("curve25519-dalek"));
    }
}
