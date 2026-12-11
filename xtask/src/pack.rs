// ------------ Payload Packing ------------
// Glues the payload onto the installer stub: a tar of the payload folder, xz with the x86 filter through 7z.exe, then
// a JSON manifest and the footer. The format version, magic and footer size are read from installer/src/payload.rs.

use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

const TAG: &str = "build-installer";
const PAYLOAD_SOURCE: &str = include_str!("../../installer/src/payload.rs");
const FOOTER_LAYOUT_LEN: usize = 80;
const XZ_ARGS: &[&str] = &["a", "-txz", "-mx=9", "-mf=BCJ", "-m0=LZMA2:fb=273:mc=10000", "-mmt=1", "-bso0", "-bsp0"];

#[derive(Debug, PartialEq, Eq)]
pub struct Format {
    pub version: u32,
    pub magic: [u8; 8],
}

// Returns the written value of a named public constant in Rust source, or nothing if absent.
fn constant<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    let line = source.lines().find(|l| l.trim_start().starts_with(&format!("pub const {name}:")))?;
    let value = line.split_once('=')?.1.trim();
    value.strip_suffix(';').map(str::trim)
}

// Reads the payload format from the installer source, refusing a footer size it cannot write.
pub fn format_from(source: &str) -> Result<Format, String> {
    let missing = |name: &str| format!("installer/src/payload.rs has no readable `pub const {name}`");
    let version = constant(source, "FORMAT_VERSION").and_then(|v| v.parse().ok()).ok_or_else(|| missing("FORMAT_VERSION"))?;
    let magic = constant(source, "FOOTER_MAGIC")
        .and_then(|v| v.strip_prefix("b\"")?.strip_suffix('"'))
        .and_then(|v| <[u8; 8]>::try_from(v.as_bytes()).ok())
        .ok_or_else(|| missing("FOOTER_MAGIC"))?;
    let len: usize = constant(source, "FOOTER_LEN").and_then(|v| v.parse().ok()).ok_or_else(|| missing("FOOTER_LEN"))?;
    if len != FOOTER_LAYOUT_LEN {
        return Err(format!(
            "installer/src/payload.rs says FOOTER_LEN is {len}, but xtask/src/pack.rs writes the {FOOTER_LAYOUT_LEN} byte \
             footer layout. Change both together."
        ));
    }
    Ok(Format { version, magic })
}

// Returns the payload format the installer stub expects, stopping the build when it cannot be read.
pub fn format() -> Format {
    format_from(PAYLOAD_SOURCE).unwrap_or_else(|e| crate::fail(TAG, &e))
}

// Formats a number as zero-padded octal ending in a null, as tar fields want.
fn octal(value: u64, width: usize) -> String {
    format!("{value:0>w$o}\0", w = width - 1)
}

// Writes text into the tar header at an offset, cut off at the header's end.
fn put(header: &mut [u8; 512], at: usize, text: &str) {
    let bytes = text.as_bytes();
    let end = (at + bytes.len()).min(512);
    header[at..end].copy_from_slice(&bytes[..end - at]);
}

// Builds a ustar header with its checksum, refusing names over 100 bytes and files too large.
pub fn tar_header(name: &str, size: u64, mtime: u64) -> Result<[u8; 512], String> {
    if name.len() > 100 {
        return Err(format!("payload path too long for the tar header: {name}"));
    }
    if size >= 1 << 33 {
        return Err(format!("payload file too large for the tar header: {name}"));
    }
    let mut header = [0u8; 512];
    put(&mut header, 0, name);
    put(&mut header, 100, &octal(0o644, 8));
    put(&mut header, 108, &octal(0, 8));
    put(&mut header, 116, &octal(0, 8));
    put(&mut header, 124, &octal(size, 12));
    put(&mut header, 136, &octal(mtime, 12));
    header[148..156].fill(b' ');
    put(&mut header, 156, "0");
    put(&mut header, 257, "ustar\000");
    let sum: u64 = header.iter().map(|&b| u64::from(b)).sum();
    put(&mut header, 148, &format!("{} ", octal(sum, 7)));
    Ok(header)
}

// Lists the payload files in a stable order sorted by their path parts.
pub fn sorted_files(dir: &Path) -> Vec<(std::path::PathBuf, u64)> {
    let mut files = crate::list_files(dir);
    let parts = |file: &Path| -> Vec<String> {
        file.strip_prefix(dir).unwrap_or(file).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect()
    };
    files.sort_by_key(|(file, _)| parts(file));
    files
}

// Returns a file's modified time in Unix seconds, or zero when it cannot be read.
fn mtime_seconds(file: &Path) -> u64 {
    std::fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

// Builds a tar archive of the given files in memory.
fn tar(dir: &Path, files: &[(std::path::PathBuf, u64)]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (file, size) in files {
        out.extend_from_slice(&tar_header(&crate::rel(dir, file), *size, mtime_seconds(file))?);
        out.extend(std::fs::read(file).map_err(|e| format!("could not read {} ({e})", file.display()))?);
        out.resize(out.len() + ((512 - (*size as usize % 512)) % 512), 0);
    }
    out.resize(out.len() + 1024, 0);
    Ok(out)
}

// Builds the JSON manifest the installer reads, keeping its field names in order.
pub fn manifest(format: &Format, version: &str, main_binary: &str, size_kb: u64, count: usize, created: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "formatVersion": format.version,
        "version": version,
        "mainBinary": main_binary,
        "estimatedSizeKb": size_kb,
        "fileCount": count,
        "createdAt": created,
    }))
    .expect("the manifest is plain JSON")
}

// Builds the footer that points at the payload and manifest and carries their SHA-256.
pub fn footer(format: &Format, stub_len: u64, compressed: &[u8], manifest: &[u8]) -> [u8; FOOTER_LAYOUT_LEN] {
    let sha256 = Sha256::new().chain_update(compressed).chain_update(manifest).finalize();
    let payload_offset = stub_len;
    let manifest_offset = payload_offset + compressed.len() as u64;
    let mut footer = [0u8; FOOTER_LAYOUT_LEN];
    footer[0..8].copy_from_slice(&format.magic);
    footer[8..12].copy_from_slice(&format.version.to_le_bytes());
    footer[16..24].copy_from_slice(&payload_offset.to_le_bytes());
    footer[24..32].copy_from_slice(&(compressed.len() as u64).to_le_bytes());
    footer[32..40].copy_from_slice(&manifest_offset.to_le_bytes());
    footer[40..48].copy_from_slice(&(manifest.len() as u64).to_le_bytes());
    footer[48..80].copy_from_slice(sha256.as_slice());
    footer
}

// Tells whether the bytes already end with a payload footer.
pub fn has_footer(format: &Format, bytes: &[u8]) -> bool {
    bytes.len() >= FOOTER_LAYOUT_LEN && bytes[bytes.len() - FOOTER_LAYOUT_LEN..][..8] == format.magic
}

pub struct Packing<'a> {
    pub stub: &'a Path,
    pub dir: &'a Path,
    pub out_exe: &'a Path,
    pub main_binary: &'a str,
    pub version: &'a str,
    pub seven_zip: &'a Path,
    pub work: &'a Path,
}

// Packs the payload folder onto the stub as tar and xz, then writes the manifest and footer.
pub fn pack_installer(p: &Packing) {
    let fail = |msg: String| -> ! { crate::fail(TAG, &msg) };
    let format = format();
    let files = sorted_files(p.dir);
    if !files.iter().any(|(file, _)| file.strip_prefix(p.dir).ok() == Some(Path::new(p.main_binary))) {
        fail(format!("main binary '{}' not found in the payload root", p.main_binary));
    }
    let stub = std::fs::read(p.stub).unwrap_or_else(|e| fail(format!("could not read {} ({e})", p.stub.display())));
    if has_footer(&format, &stub) {
        fail("the installer stub already has a payload appended".into());
    }

    let _ = std::fs::remove_dir_all(p.work);
    std::fs::create_dir_all(p.work).unwrap_or_else(|e| fail(format!("could not create {} ({e})", p.work.display())));
    let tar_file = p.work.join("payload.tar");
    let xz_file = p.work.join("payload.tar.xz");
    std::fs::write(&tar_file, tar(p.dir, &files).unwrap_or_else(|e| fail(e)))
        .unwrap_or_else(|e| fail(format!("could not write {} ({e})", tar_file.display())));
    let mut seven = Command::new(p.seven_zip);
    seven.args(XZ_ARGS).arg(&xz_file).arg(&tar_file);
    crate::run(TAG, seven);
    let compressed = std::fs::read(&xz_file).unwrap_or_else(|e| fail(format!("could not read {} ({e})", xz_file.display())));
    let _ = std::fs::remove_dir_all(p.work);

    let total: u64 = files.iter().map(|(_, size)| size).sum::<u64>() + stub.len() as u64;
    let created = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let manifest = manifest(&format, p.version, p.main_binary, total / 1024, files.len(), &created);
    let footer = footer(&format, stub.len() as u64, &compressed, &manifest);

    let mut out = stub.clone();
    out.extend_from_slice(&compressed);
    out.extend_from_slice(&manifest);
    out.extend_from_slice(&footer);
    std::fs::write(p.out_exe, out).unwrap_or_else(|e| fail(format!("could not write {} ({e})", p.out_exe.display())));
    println!(
        "[{TAG}] packed {} files: stub {}, payload {}",
        files.len(),
        crate::format_size(stub.len() as u64),
        crate::format_size(compressed.len() as u64)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_comes_from_the_installer_source() {
        assert_eq!(format_from(PAYLOAD_SOURCE).unwrap(), Format { version: 2, magic: *b"PBFYINST" });
    }

    #[test]
    fn a_footer_size_the_layout_does_not_know_is_refused() {
        let source = PAYLOAD_SOURCE.replace("pub const FOOTER_LEN: usize = 80;", "pub const FOOTER_LEN: usize = 96;");
        assert!(format_from(&source).unwrap_err().contains("FOOTER_LEN is 96"));
        assert!(format_from("pub const FOOTER_LEN: usize = 80;").unwrap_err().contains("FORMAT_VERSION"));
    }

    #[test]
    fn a_tar_header_matches_the_ustar_layout_and_its_checksum() {
        let header = tar_header("resources/7z.exe", 1234, 1_700_000_000).unwrap();
        assert_eq!(&header[..16], b"resources/7z.exe");
        assert_eq!(&header[100..108], b"0000644\0");
        assert_eq!(&header[124..136], b"00000002322\0");
        assert_eq!(&header[136..148], b"14524770400\0");
        assert_eq!(header[156], b'0');
        assert_eq!(&header[257..265], b"ustar\000");
        let stored = u64::from_str_radix(std::str::from_utf8(&header[148..154]).unwrap(), 8).unwrap();
        let mut blank = header;
        blank[148..156].fill(b' ');
        assert_eq!(stored, blank.iter().map(|&b| u64::from(b)).sum::<u64>());
        assert_eq!(&header[154..156], b"\0 ");
        assert!(tar_header(&"x".repeat(101), 0, 0).is_err());
    }

    #[test]
    fn the_footer_points_at_the_payload_and_manifest() {
        let format = Format { version: 2, magic: *b"PBFYINST" };
        let footer = footer(&format, 1000, b"xz", b"{}");
        assert_eq!(&footer[..8], b"PBFYINST");
        assert_eq!(u32::from_le_bytes(footer[8..12].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(footer[16..24].try_into().unwrap()), 1000);
        assert_eq!(u64::from_le_bytes(footer[24..32].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(footer[32..40].try_into().unwrap()), 1002);
        assert_eq!(u64::from_le_bytes(footer[40..48].try_into().unwrap()), 2);
        assert_eq!(footer[48..80], Sha256::digest(b"xz{}")[..]);
        let mut setup = vec![0u8; 10];
        setup.extend_from_slice(&footer);
        assert!(has_footer(&format, &setup) && !has_footer(&format, &[0u8; 90]));
    }

    #[test]
    fn the_manifest_keeps_the_installer_field_names_in_order() {
        let format = Format { version: 2, magic: *b"PBFYINST" };
        let json = manifest(&format, "5.2.2", "Peebify Launcher.exe", 42, 7, "2026-11-15T10:00:00.000Z");
        assert_eq!(
            String::from_utf8(json).unwrap(),
            r#"{"formatVersion":2,"version":"5.2.2","mainBinary":"Peebify Launcher.exe","estimatedSizeKb":42,"fileCount":7,"createdAt":"2026-11-15T10:00:00.000Z"}"#
        );
    }
}
