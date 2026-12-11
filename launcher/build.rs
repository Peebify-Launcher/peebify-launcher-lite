// ------------ Launcher Build Script ------------
// Passes the build type on (build-type in Cargo.toml's peebify metadata), embeds peebify.rc (icon, version info and the
// long path manifest) and, in a release build, records the SHA-256 of each elevated helper and of the DLLs they load.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use sha2::Digest;

const RESOURCES: &str = "peebify.rc";
const RESOURCE_INPUTS: &[&str] = &[RESOURCES, "icons/icon.ico", "windows-app.manifest"];

const ELEVATED_HELPERS: &[&str] = &["peebify-elevated.exe", "peebify-shader-rec.exe"];

const HOOK_DLLS: &[&str] = &["peebify_helpers.dll", "peebify_shader_recorder.dll"];

// Writes the helper hash table, passes the build type from Cargo.toml on and embeds the resources.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PEEBIFY_BUILD_TYPE");
    println!("cargo:rerun-if-changed=Cargo.toml");
    for input in RESOURCE_INPUTS {
        println!("cargo:rerun-if-changed={input}");
    }

    write_helper_hashes();

    if env::var("PEEBIFY_BUILD_TYPE").is_err() {
        if let Some(build_type) = build_type_from_manifest() {
            println!("cargo:rustc-env=PEEBIFY_BUILD_TYPE={build_type}");
        }
    }

    embed_resources();
}

// Embeds the icon, version info and long path manifest, failing the build when it cannot.
fn embed_resources() {
    let part = |name: &str| env::var(name).unwrap_or_else(|e| panic!("{name} is not set ({e})"));
    let macros = [
        format!("PEEBIFY_VERSION_MAJOR={}", part("CARGO_PKG_VERSION_MAJOR")),
        format!("PEEBIFY_VERSION_MINOR={}", part("CARGO_PKG_VERSION_MINOR")),
        format!("PEEBIFY_VERSION_PATCH={}", part("CARGO_PKG_VERSION_PATCH")),
        format!("PEEBIFY_VERSION_TEXT=\"{}\"", part("CARGO_PKG_VERSION")),
    ];
    if let Err(e) = embed_resource::compile_for_everything(RESOURCES, &macros).manifest_required() {
        panic!("could not embed {RESOURCES} ({e}); without it the launcher has no icon, no version info and is capped at MAX_PATH");
    }
}

// Reads beta or stable from the peebify metadata in Cargo.toml, or nothing for any other value.
fn build_type_from_manifest() -> Option<String> {
    let raw = fs::read_to_string(Path::new("Cargo.toml")).ok()?;
    let section = raw.split_once("\n[package.metadata.peebify]")?.1.split("\n[").next()?;
    let build_type = section.lines().find_map(|line| {
        let value = line.strip_prefix("build-type")?.trim_start().strip_prefix('=')?.trim();
        value.strip_prefix('"')?.strip_suffix('"')
    })?;
    matches!(build_type, "beta" | "stable").then(|| build_type.to_owned())
}

// Returns the profile folder three levels above the build output folder, where the helpers are built.
fn profile_dir(out_dir: &Path) -> PathBuf {
    out_dir
        .ancestors()
        .nth(3)
        .unwrap_or_else(|| panic!("could not find the profile folder above {}", out_dir.display()))
        .to_path_buf()
}

// Hashes each named helper file into table rows, failing when one has not been built yet.
fn helper_table(dir: &Path, names: &[&str]) -> Result<String, String> {
    let mut entries = String::new();
    for name in names {
        let path = dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = fs::read(&path).map_err(|e| {
            format!(
                "{name} is missing from {} ({e}). Build the helpers before the launcher (cargo build-exe does), so a release launcher knows the helpers it runs as administrator.",
                dir.display()
            )
        })?;
        let digest = sha2::Sha256::digest(&bytes);
        let bytes = digest.iter().map(|b| format!("0x{b:02x}")).collect::<Vec<_>>().join(", ");
        entries.push_str(&format!("    ({name:?}, [{bytes}]),\n"));
    }
    Ok(entries)
}

// Writes the helper names and, in a release build only, the SHA-256 hashes of the helpers and the DLLs they load.
fn write_helper_hashes() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is not set"));
    let release = env::var("PROFILE").as_deref() == Ok("release");
    let table = |names: &[&str]| match release {
        true => helper_table(&profile_dir(&out_dir), names).unwrap_or_else(|message| panic!("{message}")),
        false => String::new(),
    };
    let (entries, dlls) = (table(ELEVATED_HELPERS), table(HOOK_DLLS));
    let (count, dll_count) = (entries.lines().count(), dlls.lines().count());
    let names = ELEVATED_HELPERS.iter().map(|name| format!("{name:?}")).collect::<Vec<_>>().join(", ");
    let table = format!(
        "static HELPER_NAMES: [&str; {}] = [{names}];\n\
         static HELPER_HASHES: [(&str, [u8; 32]); {count}] = [\n{entries}];\n\
         static DLL_HASHES: [(&str, [u8; 32]); {dll_count}] = [\n{dlls}];\n",
        ELEVATED_HELPERS.len()
    );
    let file = out_dir.join("helper_hashes.rs");
    fs::write(&file, table).unwrap_or_else(|e| panic!("could not write {} ({e})", file.display()));
}
