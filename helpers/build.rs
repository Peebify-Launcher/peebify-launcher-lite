// ------------ Helpers Build Script ------------
// Stamps each helper with the Peebify icon (up to 48 px where no consent prompt shows it), version info and manifest.
// The shader warm gets the segment heap for NVIDIA, its NT-heap build for AMD does not; both export Agility SDK data.

const ADMIN_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

const OVERLAY_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <!-- Window rects must come back in true physical pixels, or every overlay
           position calculation is wrong on a scaled display. -->
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

const WARM_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <heapType xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">SegmentHeap</heapType>
    </windowsSettings>
  </application>
</assembly>
"#;

const WARM_NT_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 / 11 -->
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

// Runs as administrator for elevated games though its manifest doesn't ask for it, so it gets the same DLL search.
const ELEVATED_ON_DEMAND: &str = "peebify-shader-rec";

const BINARIES: &[(&str, &str, &str)] = &[
    ("peebify-elevated", "Peebify Helper", ADMIN_MANIFEST),
    ("peebify-overlay-helper", "Peebify Overlay", OVERLAY_MANIFEST),
    ("peebify-shader-rec", "Peebify Shader Recorder", OVERLAY_MANIFEST),
    ("peebify-shader-warm", "Peebify Shader Warm", WARM_MANIFEST),
    ("peebify-shader-warm-nt", "Peebify Shader Warm", WARM_NT_MANIFEST),
];

// Writes a path with its backslashes doubled for a resource script.
fn rc_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

// Turns a version into the four comma-separated numbers a version resource takes.
fn version_numbers(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.').map(|part| part.trim().parse::<u16>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    format!("{}, {}, {}, 0", next(), next(), next())
}

// Builds the resource script that embeds the icon, the manifest and the version info block.
fn resource_script(icon: &std::path::Path, manifest: &std::path::Path, description: &str, version: &str) -> String {
    let numbers = version_numbers(version);
    format!(
        r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Peebify"
            VALUE "FileDescription", "{description}"
            VALUE "FileVersion", "{version}"
            VALUE "LegalCopyright", "Copyright (c) Peebify"
            VALUE "ProductName", "Peebify Launcher"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = rc_path(icon),
        manifest = rc_path(manifest),
    )
}

// Returns the icon file with only its pictures up to 48 pixels, for helpers no consent prompt ever shows.
fn small_icon(full: &[u8]) -> Option<Vec<u8>> {
    let count = usize::from(u16::from_le_bytes([*full.get(4)?, *full.get(5)?]));
    let entries: Vec<&[u8]> = (0..count).map(|at| full.get(6 + 16 * at..22 + 16 * at)).collect::<Option<_>>()?;
    let kept: Vec<&[u8]> = entries.into_iter().filter(|entry| (1..=48).contains(&entry[0])).collect();
    let mut head = vec![0, 0, 1, 0];
    head.extend_from_slice(&u16::try_from(kept.len()).ok()?.to_le_bytes());
    let mut body = Vec::new();
    let mut offset = 6 + 16 * kept.len();
    for entry in kept {
        let size = u32::from_le_bytes(entry[8..12].try_into().ok()?) as usize;
        let at = u32::from_le_bytes(entry[12..16].try_into().ok()?) as usize;
        head.extend_from_slice(&entry[..12]);
        head.extend_from_slice(&u32::try_from(offset).ok()?.to_le_bytes());
        body.extend_from_slice(full.get(at..at + size)?);
        offset += size;
    }
    head.extend_from_slice(&body);
    Some(head)
}

// Writes a manifest and resource script for each helper the enabled features build, and links them in.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../launcher/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=PEEBIFY_VERSION");
    let version = std::env::var("PEEBIFY_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let overlay = std::env::var_os("CARGO_FEATURE_OVERLAY_RUNTIME").is_some();
    let warm = std::env::var_os("CARGO_FEATURE_SHADER_WARM").is_some();

    let icon = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../launcher/icons/icon.ico");
    let small = out_dir.join("small-icon.ico");
    let full = std::fs::read(&icon).unwrap_or_else(|error| panic!("failed to read the helper icon: {error}"));
    let small_bytes = small_icon(&full).filter(|bytes| bytes[4] > 0);
    let small_bytes = small_bytes.expect("the helper icon has no picture up to 48 px");
    if let Err(error) = std::fs::write(&small, small_bytes) {
        panic!("failed to write the small helper icon: {error}");
    }
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    for &(binary, description, manifest) in BINARIES {
        let warm_binary = binary.starts_with("peebify-shader-warm");
        if (binary == "peebify-overlay-helper" && !overlay) || (warm_binary && !warm) {
            continue;
        }
        let prompts = manifest == ADMIN_MANIFEST || binary == ELEVATED_ON_DEMAND;
        if msvc && prompts {
            println!("cargo:rustc-link-arg-bin={binary}=/DEPENDENTLOADFLAG:0x800");
        }
        if msvc && warm_binary {
            println!("cargo:rustc-link-arg-bin={binary}=/EXPORT:D3D12SDKVersion,DATA");
            println!("cargo:rustc-link-arg-bin={binary}=/EXPORT:D3D12SDKPath,DATA");
        }
        let manifest_file = out_dir.join(format!("{binary}.manifest"));
        if let Err(error) = std::fs::write(&manifest_file, manifest) {
            panic!("failed to write {binary}'s manifest: {error}");
        }
        let rc = out_dir.join(format!("{binary}.rc"));
        let icon = if prompts { &icon } else { &small };
        if let Err(error) = std::fs::write(&rc, resource_script(icon, &manifest_file, description, &version)) {
            panic!("failed to write {binary}'s resources: {error}");
        }
        embed_resource::compile_for(&rc, [binary], embed_resource::NONE)
            .manifest_required()
            .unwrap();
    }
}
