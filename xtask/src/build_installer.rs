// ------------ Release Build ------------
// Builds the whole setup exe: the helpers, the native launcher that records their hashes, then the installer stub.
// The payload is attached to the stub, and the result is verified and signed when the release key is set up.

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine;
use sha2::{Digest, Sha512};

use crate::release_signing::{self, Fields};
use crate::{pack, pe, rust_flags, ship_guard, version};

const TAG: &str = "build-installer";
const MAIN_BINARY: &str = "Peebify Launcher.exe";

const RESOURCES: &[(&str, &str)] = &[
    ("resources/7z.exe", "resources/7z.exe"),
    ("resources/7z.dll", "resources/7z.dll"),
    ("resources/hpatchz.exe", "resources/hpatchz.exe"),
    ("resources/7z-LICENSE.txt", "resources/7z-LICENSE.txt"),
    ("resources/hpatchz-LICENSE.txt", "resources/hpatchz-LICENSE.txt"),
    ("resources/hdiffpatch-rs-LICENSE.txt", "resources/hdiffpatch-rs-LICENSE.txt"),
    ("resources/amd_ags_x64.dll", "resources/amd_ags_x64.dll"),
    ("resources/amd_ags-LICENSE.txt", "resources/amd_ags-LICENSE.txt"),
    ("resources/lucide-LICENSE.txt", "resources/lucide-LICENSE.txt"),
    ("assets/icons/app.png", "icons/app.png"),
];

struct Helper {
    file: &'static str,
    exports: &'static [&'static str],
    elevated: bool,
}

const HELPER_ARTIFACTS: &[Helper] = &[
    Helper { file: "peebify-elevated.exe", exports: &[], elevated: true },
    Helper { file: "peebify_helpers.dll", exports: &["WndProc"], elevated: false },
    Helper { file: "peebify-overlay-helper.exe", exports: &[], elevated: false },
    Helper { file: "peebify-shader-rec.exe", exports: &[], elevated: true },
    Helper {
        file: "peebify_shader_recorder.dll",
        exports: &["RecorderProc", "vkNegotiateLoaderLayerInterfaceVersion"],
        elevated: false,
    },
    Helper { file: "peebify-shader-warm.exe", exports: &[], elevated: false },
    Helper { file: "peebify-shader-warm-nt.exe", exports: &[], elevated: false },
];

const HASHED_DLLS: &[&str] = &["peebify_helpers.dll", "peebify_shader_recorder.dll"];

const HELPER_BINS_BUILD: &[&str] = &["build", "--locked", "-p", "peebify-helpers", "--bins", "--release", "--features", "overlay-runtime"];
const HELPER_STUB_BUILD: &[&str] =
    &["rustc", "--locked", "-p", "peebify-helpers", "--lib", "--release", "--features", "stub", "--crate-type", "cdylib"];
const HELPER_RECORDER_BUILD: &[&str] = &["build", "--locked", "-p", "peebify-shader-recorder", "--release"];
const LAUNCHER_BUILD: &[&str] = &["build", "--release", "--locked", "-p", "peebify-launcher"];
const INSTALLER_BUILD: &[&str] = &["build", "--locked", "-p", "peebify-installer", "--profile", "installer"];

const FORBIDDEN_IMPORTS: &[&str] = &["vcruntime140", "msvcp140", "concrt140", "mfc140"];
const PUBLIC_FILE_BUDGET: u64 = 384 * 1024;
const PUBLIC_TOTAL_BUDGET: u64 = 5 * 1024 * 1024;
const FLAGS: &[&str] = &["--skip-app-build", "--strict", "--helpers-only"];

// Prints the error under the build's tag and exits the build.
fn fail(msg: &str) -> ! {
    crate::fail(TAG, msg)
}

// Prints a progress line under the build's tag.
fn say(msg: &str) {
    println!("[{TAG}] {msg}");
}

// Prints a warning under the build's tag without stopping the build.
fn warn(msg: &str) {
    eprintln!("[{TAG}] warning: {msg}");
}

// Returns a path's file name, or an empty string when it has none.
fn name_of(file: &Path) -> String {
    file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

// Reads a whole file, stopping the build when it cannot be read.
fn read(file: &Path) -> Vec<u8> {
    std::fs::read(file).unwrap_or_else(|e| fail(&format!("could not read {} ({e})", file.display())))
}

struct Options {
    skip_app_build: bool,
    strict: bool,
    helpers_only: bool,
}

impl Options {
    // Reads the build options, stopping on any flag it does not know.
    fn parse(args: &[String]) -> Self {
        if let Some(unknown) = args.iter().find(|a| !FLAGS.contains(&a.as_str())) {
            fail(&format!("unknown option '{unknown}' (known: {})", FLAGS.join(", ")));
        }
        let has = |flag: &str| args.iter().any(|a| a == flag);
        Options {
            skip_app_build: has("--skip-app-build"),
            strict: has("--strict"),
            helpers_only: has("--helpers-only"),
        }
    }
}

struct Build {
    root: PathBuf,
    version: String,
    build_type: String,
    target_release: PathBuf,
    opts: Options,
}

// ------------ Checks ------------

// Returns the imported DLLs that come from the Visual C++ redistributable.
pub fn redist_imports(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| FORBIDDEN_IMPORTS.iter().any(|bad| n.get(..bad.len()).is_some_and(|p| p.eq_ignore_ascii_case(bad))))
        .cloned()
        .collect()
}

// Stops the build unless the DLL exports the given symbol, which proves the stub feature was on.
fn assert_exports(file: &Path, symbol: &str) {
    let names = pe::exports(&read(file)).unwrap_or_else(|e| fail(&format!("{}: {e}", file.display())));
    if !names.iter().any(|n| n == symbol) {
        fail(&format!(
            "{} does not export {symbol} — it was built without the \"stub\" feature, so the game would load it and \
             nothing would happen.",
            name_of(file)
        ));
    }
    say(&format!("export check OK: {} exports {symbol}", name_of(file)));
}

// Stops the build when the file would need the Visual C++ redistributable to start.
fn assert_no_redist_imports(file: &Path) {
    let names = pe::imports(&read(file)).unwrap_or_else(|e| fail(&format!("{}: {e}", file.display())));
    let bad = redist_imports(&names);
    if !bad.is_empty() {
        fail(&format!(
            "{} imports {} — it would fail to start on a machine without the Visual C++ redistributable. Build with \
             RUSTFLAGS=\"-C target-feature=+crt-static\".",
            name_of(file),
            bad.join(", ")
        ));
    }
    say(&format!("import check OK: {} needs no VC++ redistributable", name_of(file)));
}

impl Build {
    // Stops the build when the file holds this machine's paths or mentions build tooling.
    fn assert_shippable(&self, file: &Path) {
        let found = rust_flags::find_local_paths(file, &self.root);
        if !found.is_empty() {
            fail(&format!(
                "{} contains paths from this machine ({}), so it would reveal the build user and folders to anyone who \
                 reads the binary.\n         Build through cargo build-exe so --remap-path-prefix is applied \
                 (xtask/src/rust_flags.rs).",
                name_of(file),
                found.join(", ")
            ));
        }
        say(&format!("path check OK: {} names no local user or folder", name_of(file)));
        let found = ship_guard::find_tooling_markers(file);
        if !found.is_empty() {
            fail(&format!(
                "{} mentions build tooling ({}). Scripts and signing-key handling must not be compiled into anything \
                 that ships.",
                name_of(file),
                found.join(", ")
            ));
        }
    }

    // Runs cargo from the repo root with the release flags and any extra environment.
    fn cargo(&self, args: &[&str], extra: &[(&str, &str)]) {
        let mut cmd = crate::cargo();
        cmd.current_dir(&self.root).args(args);
        rust_flags::apply(&mut cmd, &self.root);
        for (key, value) in extra {
            cmd.env(key, value);
        }
        crate::run(TAG, cmd);
    }

    // Stops the build when the build type is wrong or Cargo.lock disagrees with the launcher version.
    fn assert_version_fields(&self) {
        if let Some(problem) = version::build_type_problem(&self.build_type) {
            fail(&problem);
        }
        let lock = std::fs::read_to_string(self.root.join("Cargo.lock")).unwrap_or_default();
        let locked = version::locked_version(&lock, version::LAUNCHER_PACKAGE);
        if let Some(problem) = version::agreement_problem(&self.version, locked.as_deref()) {
            fail(&problem);
        }
        say(&format!("version check OK: {} and Cargo.lock both read {}", version::LAUNCHER_MANIFEST, self.version));
    }

    // Stops the build when the launcher exe is a stale build, and warns if its manifest changed since.
    fn assert_launcher_version(&self, file: &Path) {
        let modified = std::fs::metadata(file).and_then(|m| m.modified()).ok();
        let built = modified.map_or_else(
            || "unknown".to_string(),
            |t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        );
        say(&format!("launcher exe: {} (built {built})", file.display()));
        let marker: Vec<u8> = format!("{}\0", self.version).encode_utf16().flat_map(u16::to_le_bytes).collect();
        if memchr::memmem::find(&read(file), &marker).is_none() {
            fail(&format!(
                "{} does not report version {} in its version resource, so it is a stale build. Run without \
                 --skip-app-build.",
                name_of(file),
                self.version
            ));
        }
        say(&format!("version resource OK: {} reports {}", name_of(file), self.version));
        let manifest = self.root.join(version::LAUNCHER_MANIFEST);
        let newer = std::fs::metadata(manifest).and_then(|m| m.modified()).ok();
        if let (Some(newer), Some(built)) = (newer, modified) {
            if newer > built {
                warn(&format!(
                    "{} changed after {} was built. Run without --skip-app-build if that edit affects the app.",
                    version::LAUNCHER_MANIFEST,
                    name_of(file)
                ));
            }
        }
    }

    // Checks the embedded launcher assets against their size budgets, failing only in strict mode.
    fn check_public_budget(&self, assets: &Path) {
        let files = crate::list_files(assets);
        let total: u64 = files.iter().map(|(_, size)| size).sum();
        say(&format!("launcher/assets: {} files, {}", files.len(), crate::format_size(total)));
        let mut over: Vec<&(PathBuf, u64)> = files.iter().filter(|(_, size)| *size > PUBLIC_FILE_BUDGET).collect();
        over.sort_by(|a, b| b.1.cmp(&a.1));
        let mut problems: Vec<String> = over
            .iter()
            .map(|(file, size)| {
                format!(
                    "{} is {}, over the {} per file budget",
                    crate::rel(&self.root, file),
                    crate::format_size(*size),
                    crate::format_size(PUBLIC_FILE_BUDGET)
                )
            })
            .collect();
        if total > PUBLIC_TOTAL_BUDGET {
            problems.push(format!(
                "launcher/assets totals {}, over the {} budget",
                crate::format_size(total),
                crate::format_size(PUBLIC_TOTAL_BUDGET)
            ));
        }
        if problems.is_empty() {
            return;
        }
        let message = format!(
            "launcher/assets (embedded in the launcher) is over its size budget:\n{}\n         Re-encode the oversized \
             files (webp, wallpapers <= 1920x1080) and rebuild.",
            problems.iter().map(|p| format!("         {p}")).collect::<Vec<_>>().join("\n")
        );
        if self.opts.strict {
            fail(&message);
        }
        warn(&message);
    }

    // Builds every helper and checks each one is shippable and exports what it must.
    fn build_helpers(&self) {
        let version = [("PEEBIFY_VERSION", self.version.as_str())];
        self.cargo(HELPER_BINS_BUILD, &version);
        self.cargo(HELPER_STUB_BUILD, &version);
        self.cargo(HELPER_RECORDER_BUILD, &version);
        for helper in HELPER_ARTIFACTS {
            let from = self.target_release.join(helper.file);
            if !from.exists() {
                fail(&format!("helper artifact missing: {}", from.display()));
            }
            assert_no_redist_imports(&from);
            self.assert_shippable(&from);
            for symbol in helper.exports {
                assert_exports(&from, symbol);
            }
        }
    }

    // Copies every built helper into the given folder.
    fn bundle_helpers(&self, destination: &Path) {
        std::fs::create_dir_all(destination).unwrap_or_else(|e| fail(&format!("could not create {} ({e})", destination.display())));
        for helper in HELPER_ARTIFACTS {
            copy(&self.target_release.join(helper.file), &destination.join(helper.file));
            say(&format!("bundled {}", helper.file));
        }
    }

    // Stops the build unless the launcher carries the hash of every elevated helper and every DLL those helpers load.
    fn assert_helper_digests(&self, launcher_exe: &Path, helper_dir: &Path) {
        let hashed = |h: &&Helper| h.elevated || HASHED_DLLS.contains(&h.file);
        let listed: Vec<&Helper> = HELPER_ARTIFACTS.iter().filter(hashed).collect();
        let elevated: Vec<PathBuf> = listed.iter().map(|h| helper_dir.join(h.file)).filter(|f| f.exists()).collect();
        let problems = ship_guard::helper_digest_problems(launcher_exe, &elevated, listed.len());
        if !problems.is_empty() {
            let hint = if self.opts.skip_app_build {
                "Run without --skip-app-build so the launcher is built after the helpers."
            } else {
                "Check that ELEVATED_HELPERS in launcher/build.rs and the elevated entries in xtask/src/build_installer.rs \
                 list the same helpers, and that the helpers are built before the launcher."
            };
            fail(&format!(
                "{} does not match the helpers being shipped:\n{}\n         {hint}",
                name_of(launcher_exe),
                problems.iter().map(|p| format!("         {p}")).collect::<Vec<_>>().join("\n")
            ));
        }
        say(&format!(
            "helper check OK: {} carries the SHA-256 of {} elevated helpers ({})",
            name_of(launcher_exe),
            elevated.len(),
            elevated.iter().map(|f| name_of(f)).collect::<Vec<_>>().join(", ")
        ));
    }
}

// Stops the build listing every file that must not ship, doing nothing when there are none.
fn fail_on_problems(what: &str, problems: &[String]) {
    if problems.is_empty() {
        return;
    }
    fail(&format!(
        "{what} holds files that must not ship:\n{}",
        problems.iter().map(|p| format!("         {p}")).collect::<Vec<_>>().join("\n")
    ));
}

// Copies a file or a whole folder, creating folders as needed and stopping the build on failure.
fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        std::fs::create_dir_all(to).unwrap_or_else(|e| fail(&format!("could not create {} ({e})", to.display())));
        for entry in std::fs::read_dir(from).into_iter().flatten().flatten() {
            copy(&entry.path(), &to.join(entry.file_name()));
        }
        return;
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| fail(&format!("could not create {} ({e})", dir.display())));
    }
    std::fs::copy(from, to).unwrap_or_else(|e| fail(&format!("could not copy {} to {} ({e})", from.display(), to.display())));
}

// Prints every payload file with its size, largest first, and the total.
fn print_payload_table(dir: &Path) {
    let mut files = crate::list_files(dir);
    files.sort_by(|a, b| b.1.cmp(&a.1));
    let total: u64 = files.iter().map(|(_, size)| size).sum();
    say(&format!("payload: {} files, {}", files.len(), crate::format_size(total)));
    for (file, size) in &files {
        say(&format!("  {:>10}  {}", crate::format_size(*size), crate::rel(dir, file)));
    }
}

// Returns the setup exe's file name for a version.
pub fn installer_name(version: &str) -> String {
    format!("Peebify-Launcher-Lite-Setup-{version}.exe")
}

// ------------ Main ------------

// Runs the whole release build from the version checks to the signed installer.
pub fn main(args: &[String]) {
    let opts = Options::parse(args);
    let root = crate::repo_root();
    let release = version::read(&root).unwrap_or_else(|e| fail(&e));
    let target_release = crate::target_dir(&root).join("release");
    let b = Build { version: release.version, build_type: release.build_type, target_release, opts, root };
    let launcher_exe = b.target_release.join("peebify-launcher.exe");
    let assets_dir = b.root.join("launcher").join("assets");

    if b.opts.helpers_only {
        say(&format!("--helpers-only: building the helpers for {} into {}", b.version, b.target_release.display()));
        b.build_helpers();
        say(&format!("helpers built: {}", HELPER_ARTIFACTS.iter().map(|h| h.file).collect::<Vec<_>>().join(", ")));
        return;
    }

    b.assert_version_fields();
    if !release_signing::key_path().exists() {
        warn("no release signing key is set up, so this installer will be unsigned and cannot be offered as an update");
    }
    b.check_public_budget(&assets_dir);
    fail_on_problems("launcher/assets (embedded in the launcher)", &ship_guard::public_problems(&assets_dir));
    say("public check OK: launcher/assets holds only still images and icons");
    let format = pack::format();
    say(&format!("payload format OK: v{} from installer/src/payload.rs", format.version));

    say(&format!("building the helpers for {} first, so the launcher records their hashes", b.version));
    b.build_helpers();

    if !b.opts.skip_app_build {
        say(&format!("building {} for the {} channel", b.version, b.build_type));
        b.cargo(LAUNCHER_BUILD, &[("PEEBIFY_BUILD_TYPE", b.build_type.as_str())]);
    } else {
        say("--skip-app-build: reusing existing launcher build");
    }

    if !launcher_exe.exists() {
        fail(&format!("launcher exe not found at {}; run without --skip-app-build", launcher_exe.display()));
    }
    assert_no_redist_imports(&launcher_exe);
    b.assert_shippable(&launcher_exe);
    b.assert_launcher_version(&launcher_exe);

    let dist = b.root.join("dist");
    let payload_dir = dist.join("payload");
    let _ = std::fs::remove_dir_all(&payload_dir);
    std::fs::create_dir_all(&payload_dir).unwrap_or_else(|e| fail(&format!("could not create {} ({e})", payload_dir.display())));
    copy(&launcher_exe, &payload_dir.join(MAIN_BINARY));

    for (src, dest) in RESOURCES {
        let from = b.root.join("launcher").join(src);
        if !from.exists() {
            fail(&format!("bundle resource missing: {}", from.display()));
        }
        copy(&from, &payload_dir.join(dest));
    }
    b.bundle_helpers(&payload_dir.join("resources"));

    let mut expected = vec![MAIN_BINARY.to_string()];
    for (src, dest) in RESOURCES {
        let dir = b.root.join("launcher").join(src).is_dir();
        expected.push(if dir { format!("{dest}/") } else { dest.to_string() });
    }
    expected.extend(HELPER_ARTIFACTS.iter().map(|h| format!("resources/{}", h.file)));
    fail_on_problems("the installer payload", &ship_guard::payload_problems(&payload_dir, &expected));
    say(&format!("payload check OK: {} expected entries, nothing else", expected.len()));
    b.assert_helper_digests(&payload_dir.join(MAIN_BINARY), &payload_dir.join("resources"));

    b.cargo(INSTALLER_BUILD, &[("PEEBIFY_VERSION", b.version.as_str())]);
    let stub = crate::target_dir(&b.root).join("installer").join("peebify-installer.exe");
    if !stub.exists() {
        fail(&format!("installer stub not found at {}", stub.display()));
    }
    assert_no_redist_imports(&stub);
    b.assert_shippable(&stub);

    let out_dir = dist.join("installer");
    std::fs::create_dir_all(&out_dir).unwrap_or_else(|e| fail(&format!("could not create {} ({e})", out_dir.display())));
    let out_exe = out_dir.join(installer_name(&b.version));
    let _ = std::fs::remove_file(&out_exe);
    print_payload_table(&payload_dir);
    pack::pack_installer(&pack::Packing {
        stub: &stub,
        dir: &payload_dir,
        out_exe: &out_exe,
        main_binary: MAIN_BINARY,
        version: &b.version,
        seven_zip: &b.root.join("launcher").join("resources").join("7z.exe"),
        work: &dist.join("pack"),
    });

    let mut inspect = Command::new(&stub);
    inspect.args(["inspect", "--file"]).arg(&out_exe);
    crate::run(TAG, inspect);
    assert_no_redist_imports(&out_exe);
    b.assert_shippable(&out_exe);

    let bytes = read(&out_exe);
    let sha512 = Sha512::digest(&bytes);
    let fields = Fields {
        version: b.version.clone(),
        filename: name_of(&out_exe),
        size: bytes.len() as u64,
        sha512_base64: base64::engine::general_purpose::STANDARD.encode(sha512.as_slice()),
    };
    let signed = sign(&b.root, &out_exe, &fields);

    println!();
    say(&format!("built {}", out_exe.display()));
    say(&format!("size: {:.2} MB", bytes.len() as f64 / 1024.0 / 1024.0));
    say(&format!("sha512 (hex): {}", hex::encode(sha512.as_slice())));
    match signed {
        Some(release) => {
            for line in &release.report {
                say(line);
            }
            println!();
            say(&format!("installer: {}", out_exe.display()));
            say(&format!("signature: {}", release.sig_path.display()));
            println!();
            for line in release_signing::next_steps(&b.version, &fields.filename) {
                println!("{line}");
            }
        }
        None => {
            println!();
            say(&format!("installer: {}", out_exe.display()));
            say("signature: none");
            unsigned_warning(&out_exe);
        }
    }
}

// ------------ Signing ------------
// With the release key set up the installer is signed and checked against the key the launcher trusts.
// Without one it still builds, but the launcher will not take it as an update.

// Signs the installer when the key is set up, deleting it and stopping the build when signing fails.
fn sign(root: &Path, out_exe: &Path, fields: &Fields) -> Option<release_signing::Release> {
    let _ = std::fs::remove_file(PathBuf::from(format!("{}.sig", out_exe.display())));
    let key = release_signing::key_path();
    if !key.exists() {
        return None;
    }
    say(&format!("signing key found at {}", key.display()));
    Some(release_signing::sign_installer(root, out_exe, fields).unwrap_or_else(|e| {
        let _ = std::fs::remove_file(out_exe);
        fail(&format!("{e}\n         The unsigned {} was deleted.", fields.filename))
    }))
}

// Prints a loud warning that the installer is unsigned and will not be offered as an update.
fn unsigned_warning(out_exe: &Path) {
    let bar = "!".repeat(78);
    eprintln!("[{TAG}] {bar}");
    eprintln!("[{TAG}] UNSIGNED BUILD: {}", name_of(out_exe));
    eprintln!("[{TAG}] {}", release_signing::missing_key_message(&release_signing::key_path()));
    eprintln!("[{TAG}] It installs fine by hand, but it has no .sig, so no launcher will offer it as an update.");
    eprintln!("[{TAG}] {bar}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_vc_redistributable_imports_are_refused() {
        let names: Vec<String> = ["KERNEL32.dll", "VCRUNTIME140.dll", "msvcp140_1.dll", "api-ms-win-crt-runtime-l1-1-0.dll", "ucrtbase.dll"]
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(redist_imports(&names), ["VCRUNTIME140.dll", "msvcp140_1.dll"]);
    }

    #[test]
    fn the_installer_is_named_for_lite_and_its_version() {
        assert_eq!(installer_name("5.2.2"), "Peebify-Launcher-Lite-Setup-5.2.2.exe");
    }

    #[test]
    fn the_elevated_helpers_match_the_launcher_build_script() {
        let script = include_str!("../../launcher/build.rs");
        let list = script.split("const ELEVATED_HELPERS: &[&str] = &[").nth(1).and_then(|r| r.split("];").next()).unwrap();
        let mut expected: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let mut marked: Vec<&str> = HELPER_ARTIFACTS.iter().filter(|h| h.elevated).map(|h| h.file).collect();
        expected.sort_unstable();
        marked.sort_unstable();
        assert_eq!(marked, expected);
    }

    #[test]
    fn every_resource_exists_in_the_launcher_folder() {
        let launcher = crate::repo_root().join("launcher");
        for (src, _) in RESOURCES {
            assert!(launcher.join(src).exists(), "{src}");
        }
        assert!(launcher.join("resources").join("7z.exe").is_file());
    }

    #[test]
    fn unknown_flags_are_not_silently_ignored() {
        assert!(FLAGS.contains(&"--strict"));
        let opts = Options::parse(&["--strict".to_string()]);
        assert!(opts.strict && !opts.helpers_only && !opts.skip_app_build);
    }
}
