// ------------ Xtask ------------
// Peebify's build tooling, run through cargo (.cargo/config.toml): `cargo build-exe` builds the release installer,
// `cargo update-all` updates every dependency, `cargo xtask signing-key` and `cargo xtask dna-wallpaper` do the rest.

mod build_installer;
mod dna_wallpaper;
mod pack;
mod pe;
mod release_signing;
mod rust_flags;
mod ship_guard;
mod signing_key;
mod update;
mod version;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const USAGE: &str = "usage: cargo xtask <command>
  build [--skip-app-build] [--strict] [--helpers-only]
                          the release installer in dist/installer, signed when a key is set up (cargo build-exe)
  update [--dry-run]      every semver-compatible update, then what is still a major behind (cargo update-all)
  signing-key             a new release signing key (never replaces one)
  dna-wallpaper [<sheet>] DNA's still and animated wallpaper from the official sprite sheet";

// Runs the named build tool command, printing the usage and exiting on an unknown one.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("build") => build_installer::main(rest),
        Some("update") => update::main(rest),
        Some("signing-key") => signing_key::main(rest),
        Some("dna-wallpaper") => dna_wallpaper::main(rest),
        Some("help" | "--help" | "-h") => println!("{USAGE}"),
        Some(other) => {
            eprintln!("[xtask] unknown command '{other}'\n{USAGE}");
            std::process::exit(2);
        }
        None => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

// ------------ Shared ------------

// Returns the repo root, the folder that holds the xtask crate.
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask lives inside the repo").to_path_buf()
}

// Returns cargo's target folder, honouring CARGO_TARGET_DIR when it is set.
pub fn target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => root.join(dir),
        None => root.join("target"),
    }
}

// Returns the user's home folder, or an empty path when none is set.
pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_default()
}

// Prints the error under the given tag and exits with a failure code.
pub fn fail(tag: &str, msg: &str) -> ! {
    eprintln!("[{tag}] {msg}");
    std::process::exit(1);
}

// Returns a command for the cargo that runs this tool, or plain cargo.
pub fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

// Returns the name a command is logged under, shortening any cargo path to cargo.
fn program_name(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program());
    if program.file_stem() == Some(OsStr::new("cargo")) {
        return "cargo".into();
    }
    program.display().to_string()
}

// Runs a command and logs it with its time, stopping the tool when it fails.
pub fn run(tag: &str, mut cmd: Command) {
    let name = program_name(&cmd);
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    println!("[{tag}] $ {name} {}", args.join(" "));
    let started = Instant::now();
    let status = cmd.status();
    let elapsed = format!("{:.1} s", started.elapsed().as_secs_f64());
    let short = Path::new(&name).file_name().map_or(name.clone(), |n| n.to_string_lossy().into_owned());
    match status {
        Err(e) => fail(tag, &format!("{name} could not be started after {elapsed}: {e}")),
        Ok(s) if !s.success() => {
            let code = s.code().map_or("no exit code".into(), |c| c.to_string());
            fail(tag, &format!("{name} exited with {code} after {elapsed}"))
        }
        Ok(_) => println!("[{tag}] {short} finished in {elapsed}"),
    }
}

// Formats a byte count in KB, or in MB from one megabyte up.
pub fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    }
}

// Lists every file under a folder with its size, empty when the folder cannot be read.
pub fn list_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            files.extend(list_files(&path));
        } else if kind.is_file() {
            let size = entry.metadata().map_or(0, |m| m.len());
            files.push((path, size));
        }
    }
    files
}

// Returns a file's path relative to the root with forward slashes.
pub fn rel(root: &Path, file: &Path) -> String {
    file.strip_prefix(root).unwrap_or(file).to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_old_script() {
        assert_eq!(format_size(512), "0.5 KB");
        assert_eq!(format_size(350 * 1024), "350.0 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.00 MB");
    }

    #[test]
    fn the_repo_root_holds_the_workspace() {
        assert!(repo_root().join("Cargo.toml").is_file());
        assert!(repo_root().join("launcher").join("Cargo.toml").is_file());
    }
}
