// ------------ Version ------------
// The release version and build type live in launcher/Cargo.toml: `version` under [package] and `build-type` under
// [package.metadata.peebify]. Read here, and checked against what Cargo.lock records for the launcher.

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
    lock.split("[[package]]").find(|block| block.lines().any(|l| l.trim() == name)).and_then(|b| string_value(b, "version"))
}

pub struct Release {
    pub version: String,
    pub build_type: String,
}

// Reads the launcher's version and build type, treating a missing build type as stable.
pub fn read(root: &Path) -> Result<Release, String> {
    let file = root.join(LAUNCHER_MANIFEST);
    let manifest = std::fs::read_to_string(&file).map_err(|e| format!("could not read {LAUNCHER_MANIFEST} ({e})"))?;
    let version = package_version(&manifest).ok_or_else(|| format!("{LAUNCHER_MANIFEST} has no [package] version"))?;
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
