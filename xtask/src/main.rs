// ------------ Xtask ------------
// Peebify's build tooling, run through cargo (.cargo/config.toml): `cargo build-exe` builds the release installer,
// `cargo update-all` updates every dependency, `cargo xtask signing-key`, `dna-wallpaper` and `comments` do the rest.

mod build_installer;
mod comments;
mod dna_wallpaper;
mod endpoints;
mod pack;

// ------------ PE Reader ------------
// Just enough of the PE format to list the DLLs an exe imports and the names a DLL exports.
mod pe {
    struct Section {
        va: u32,
        size: u32,
        raw: u32,
    }

    struct Pe<'a> {
        b: &'a [u8],
        directories: usize,
        sections: Vec<Section>,
    }

    // Reads a little-endian 16-bit number at an offset, failing past the end.
    fn u16_at(b: &[u8], at: usize) -> Result<u16, String> {
        b.get(at..at + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]))
            .ok_or_else(|| format!("read past the end at {at:#x}"))
    }

    // Reads a little-endian 32-bit number at an offset, failing past the end.
    fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
        b.get(at..at + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
            .ok_or_else(|| format!("read past the end at {at:#x}"))
    }

    impl<'a> Pe<'a> {
        // Reads the PE headers and section table, failing on anything that is not a PE image.
        fn open(b: &'a [u8]) -> Result<Self, String> {
            let pe = u32_at(b, 0x3c)? as usize;
            if u32_at(b, pe)? != 0x0000_4550 {
                return Err("not a PE image".into());
            }
            let coff = pe + 4;
            let count = u16_at(b, coff + 2)? as usize;
            let opt_size = u16_at(b, coff + 16)? as usize;
            let opt = coff + 20;
            let pe32plus = u16_at(b, opt)? == 0x20b;
            let directories = if pe32plus { opt + 112 } else { opt + 96 };
            let mut sections = Vec::with_capacity(count);
            for i in 0..count {
                let s = opt + opt_size + i * 40;
                sections.push(Section {
                    va: u32_at(b, s + 12)?,
                    size: u32_at(b, s + 8)?.max(u32_at(b, s + 16)?),
                    raw: u32_at(b, s + 20)?,
                });
            }
            Ok(Pe { b, directories, sections })
        }

        // Returns the address of one data directory, such as the import or export table.
        fn directory(&self, index: usize) -> Result<u32, String> {
            u32_at(self.b, self.directories + index * 8)
        }

        // Turns a loaded address into a file offset, or nothing when no section holds it.
        fn offset(&self, rva: u32) -> Option<usize> {
            let s = self.sections.iter().find(|s| rva >= s.va && rva < s.va.wrapping_add(s.size))?;
            Some((s.raw + (rva - s.va)) as usize)
        }

        // Reads a null-terminated name at a file offset, failing when it points outside the file.
        fn cstr(&self, at: Option<usize>) -> Result<String, String> {
            let at = at.ok_or("a name points outside every section")?;
            let rest = self.b.get(at..).ok_or_else(|| format!("a name at {at:#x} is past the end"))?;
            let end = rest.iter().position(|&c| c == 0).unwrap_or(rest.len());
            Ok(rest[..end].iter().map(|&c| char::from(c)).collect())
        }
    }

    // Lists the DLLs an exe imports, empty when it imports none.
    pub fn imports(bytes: &[u8]) -> Result<Vec<String>, String> {
        let pe = Pe::open(bytes)?;
        let rva = pe.directory(1)?;
        if rva == 0 {
            return Ok(Vec::new());
        }
        let Some(mut at) = pe.offset(rva) else { return Ok(Vec::new()) };
        let mut names = Vec::new();
        loop {
            let name = u32_at(bytes, at + 12)?;
            if name == 0 {
                break;
            }
            names.push(pe.cstr(pe.offset(name))?);
            at += 20;
        }
        Ok(names)
    }

    // Lists the names a DLL exports, empty when it exports none.
    pub fn exports(bytes: &[u8]) -> Result<Vec<String>, String> {
        let pe = Pe::open(bytes)?;
        let rva = pe.directory(0)?;
        if rva == 0 {
            return Ok(Vec::new());
        }
        let Some(table) = pe.offset(rva) else { return Ok(Vec::new()) };
        let count = u32_at(bytes, table + 0x18)? as usize;
        let Some(names) = pe.offset(u32_at(bytes, table + 0x20)?) else { return Ok(Vec::new()) };
        (0..count).map(|i| pe.cstr(pe.offset(u32_at(bytes, names + i * 4)?))).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn own_exe() -> Vec<u8> {
            std::fs::read(std::env::current_exe().unwrap()).unwrap()
        }

        #[test]
        fn the_test_exe_imports_kernel32() {
            let names = imports(&own_exe()).unwrap();
            assert!(names.iter().any(|n| n.eq_ignore_ascii_case("kernel32.dll")), "{names:?}");
        }

        #[test]
        fn a_system_dll_lists_its_exports() {
            let system = std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), std::path::PathBuf::from);
            let bytes = std::fs::read(system.join("System32").join("version.dll")).unwrap();
            assert!(exports(&bytes).unwrap().iter().any(|n| n == "GetFileVersionInfoW"));
        }

        #[test]
        fn anything_else_is_not_a_pe_image() {
            assert!(imports(b"not an exe at all, just some text padding it out to 0x40 bytes and more").is_err());
            assert!(exports(&[0u8; 8]).is_err());
        }
    }
}
mod release_signing;
mod rust_flags;
mod ship_guard;
mod signing_key;
mod update;

// ------------ Version ------------
// The release version and build type live in launcher/Cargo.toml: `version` under [package] and `build-type` under
// [package.metadata.peebify]. Read here, and checked against what Cargo.lock records for the launcher.
mod version {
    use std::path::Path;

    pub const LAUNCHER_MANIFEST: &str = "launcher/Cargo.toml";
    pub const LAUNCHER_PACKAGE: &str = "peebify-launcher";
    pub const BUILD_TYPES: &[&str] = &["stable", "beta"];

    // Returns the body of a TOML table up to the next header, or nothing when it is absent.
    pub fn section<'a>(text: &'a str, header: &str) -> Option<&'a str> {
        let wanted = format!("[{header}]");
        let (mut start, mut at) = (None, 0);
        for line in text.split_inclusive('\n') {
            match start {
                None if line.trim_end() == wanted => start = Some(at + line.len()),
                Some(from) if line.starts_with('[') => return Some(&text[from..at]),
                _ => {}
            }
            at += line.len();
        }
        start.map(|from| &text[from..])
    }

    // Reads a quoted string value for a key in a section, treating an empty string as missing.
    pub fn string_value(section: &str, key: &str) -> Option<String> {
        section.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim_start().strip_prefix('"')?;
            let value = &value[..value.find('"')?];
            (!value.is_empty()).then(|| value.to_string())
        })
    }

    // Returns the version under the manifest's own package table, ignoring other tables.
    pub fn package_version(manifest: &str) -> Option<String> {
        string_value(section(manifest, "package")?, "version")
    }

    // Returns the build type from the Peebify metadata table, if the manifest sets one.
    pub fn build_type(manifest: &str) -> Option<String> {
        string_value(section(manifest, "package.metadata.peebify")?, "build-type")
    }

    // Returns the version Cargo.lock records for the named package, if it is listed.
    pub fn locked_version(lock: &str, package: &str) -> Option<String> {
        let name = format!("name = \"{package}\"");
        lock.split("[[package]]")
            .find(|block| block.lines().any(|l| l.trim() == name))
            .and_then(|b| string_value(b, "version"))
    }

    pub struct Release {
        pub version: String,
        pub build_type: String,
    }

    // Reads the launcher's version and build type, treating a missing build type as stable.
    pub fn read(root: &Path) -> Result<Release, String> {
        let file = root.join(LAUNCHER_MANIFEST);
        let manifest =
            std::fs::read_to_string(&file).map_err(|e| format!("could not read {LAUNCHER_MANIFEST} ({e})"))?;
        let version =
            package_version(&manifest).ok_or_else(|| format!("{LAUNCHER_MANIFEST} has no [package] version"))?;
        let build_type = build_type(&manifest).unwrap_or_else(|| "stable".into());
        Ok(Release { version, build_type })
    }

    // Returns an error message when the build type is neither stable nor beta.
    pub fn build_type_problem(build_type: &str) -> Option<String> {
        (!BUILD_TYPES.contains(&build_type)).then(|| {
            format!(
                "{LAUNCHER_MANIFEST} [package.metadata.peebify] build-type must be \"stable\" or \"beta\" (got \"{build_type}\")"
            )
        })
    }

    // Returns an error explaining how to fix it when Cargo.lock disagrees with the manifest version.
    pub fn agreement_problem(version: &str, locked: Option<&str>) -> Option<String> {
        if locked == Some(version) {
            return None;
        }
        Some(format!(
            "version fields disagree, so the --locked release builds would stop before the installer is made:\n         \
         {LAUNCHER_MANIFEST}: {version}\n         \
         Cargo.lock ({LAUNCHER_PACKAGE}): {}\n         \
         Run `cargo check -p {LAUNCHER_PACKAGE}` once so Cargo.lock records the new version.",
            locked.unwrap_or("(missing)")
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const MANIFEST: &str = "[package]\nname = \"peebify-launcher\"\nversion = \"5.2.2\"\nedition = \"2021\"\n\n\
        [package.metadata.peebify]\nbuild-type = \"beta\"\n\n[dependencies]\nversion-compare = { version = \"1\" }\n";

        #[test]
        fn the_package_version_is_read_from_its_own_section_only() {
            assert_eq!(package_version(MANIFEST).as_deref(), Some("5.2.2"));
            assert_eq!(package_version("[dependencies]\nversion = \"1\"\n"), None);
            assert_eq!(package_version("[package]\nname = \"x\"\n[lib]\nversion = \"9.9.9\"\n"), None);
        }

        #[test]
        fn the_build_type_is_read_from_the_peebify_metadata() {
            assert_eq!(build_type(MANIFEST).as_deref(), Some("beta"));
            assert_eq!(build_type("[package]\nversion = \"1.0.0\"\n"), None);
        }

        #[test]
        fn only_stable_and_beta_are_build_types() {
            assert!(build_type_problem("stable").is_none());
            assert!(build_type_problem("beta").is_none());
            assert!(build_type_problem("nightly").unwrap().contains("(got \"nightly\")"));
        }

        #[test]
        fn the_lockfile_version_must_match_the_manifest() {
            let lock = "[[package]]\nname = \"peebify-installer\"\nversion = \"0.1.0\"\n\n\
            [[package]]\nname = \"peebify-launcher\"\nversion = \"5.2.1\"\ndependencies = [\n \"aes\",\n]\n";
            assert_eq!(locked_version(lock, LAUNCHER_PACKAGE).as_deref(), Some("5.2.1"));
            assert!(agreement_problem("5.2.1", Some("5.2.1")).is_none());
            let problem = agreement_problem("5.2.2", Some("5.2.1")).unwrap();
            assert!(problem.contains("launcher/Cargo.toml: 5.2.2") && problem.contains("(peebify-launcher): 5.2.1"));
            assert!(agreement_problem("5.2.2", None).unwrap().contains("(missing)"));
        }

        #[test]
        fn this_repo_has_one_readable_version_that_the_lockfile_agrees_with() {
            let root = crate::repo_root();
            let release = read(&root).unwrap();
            assert!(build_type_problem(&release.build_type).is_none());
            let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
            assert_eq!(locked_version(&lock, LAUNCHER_PACKAGE).as_deref(), Some(release.version.as_str()));
        }
    }
}

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const USAGE: &str = "usage: cargo xtask <command>
  build [--skip-app-build] [--strict] [--helpers-only]
                          the release installer in dist/installer, signed when a key is set up (cargo build-exe)
  update [--dry-run]      every semver-compatible update, then what is still a major behind (cargo update-all)
  signing-key [--backup]  a new release signing key, or a backup key in its own file (never replaces one)
  endpoints key [--backup] | endpoints sign <list.json> [--serial <n>] [--days <n>] [--backup] [--out <folder>]
                          a new game endpoint signing key, or the signed endpoints-lite.json and .sig for the server
  dna-wallpaper [<sheet>] DNA's still and animated wallpaper from the official sprite sheet
  comments [<folder>]     every Rust file in the repo or in <folder> against the comment rule, failing on any problem";

// Runs the named build tool command, printing the usage and exiting on an unknown one.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("build") => build_installer::main(rest),
        Some("update") => update::main(rest),
        Some("signing-key") => signing_key::main(rest),
        Some("dna-wallpaper") => dna_wallpaper::main(rest),
        Some("endpoints") => endpoints::main(rest),
        Some("comments") => comments::main(rest),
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
