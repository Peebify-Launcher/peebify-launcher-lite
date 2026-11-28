// ------------ Installer Payload ------------
// The launcher files travel inside setup.exe: tar + xz (x86 filter) glued to the end, then a manifest and a footer
// with a SHA-256. xtask/src/pack.rs packs it, and install checks and unpacks it into the install folder.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type Decoder = lzma_rust2::XzReader<BufReader<CountingReader<SectionReader>>>;

pub const FOOTER_MAGIC: &[u8; 8] = b"PBFYINST";
pub const FORMAT_VERSION: u32 = 2;
pub const FOOTER_LEN: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footer {
    pub format_version: u32,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub manifest_offset: u64,
    pub manifest_len: u64,
    pub sha256: [u8; 32],
}

impl Footer {
    // Reads the footer fields from its fixed layout, or nothing when the magic tag is missing.
    pub fn from_bytes(buf: &[u8; FOOTER_LEN]) -> Option<Self> {
        if &buf[0..8] != FOOTER_MAGIC {
            return None;
        }
        let u32le = |r: std::ops::Range<usize>| u32::from_le_bytes(buf[r].try_into().unwrap());
        let u64le = |r: std::ops::Range<usize>| u64::from_le_bytes(buf[r].try_into().unwrap());
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&buf[48..80]);
        Some(Self {
            format_version: u32le(8..12),
            payload_offset: u64le(16..24),
            payload_len: u64le(24..32),
            manifest_offset: u64le(32..40),
            manifest_len: u64le(40..48),
            sha256,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayloadManifest {
    pub format_version: u32,
    pub version: String,
    pub main_binary: String,
    pub estimated_size_kb: u64,
    pub file_count: u64,
    pub created_at: String,
}

#[derive(Clone)]
pub struct Payload {
    pub exe_path: PathBuf,
    pub footer: Footer,
    pub manifest: PayloadManifest,
}

impl Payload {
    // Opens the payload glued to a setup exe, giving nothing for a plain stub and failing on a damaged one.
    pub fn open(exe: &Path) -> Result<Option<Payload>, String> {
        let mut f = File::open(exe).map_err(|e| format!("open {}: {e}", exe.display()))?;
        let total = f.seek(SeekFrom::End(0)).map_err(|e| format!("seek: {e}"))?;
        if total < FOOTER_LEN as u64 {
            return Ok(None);
        }
        f.seek(SeekFrom::End(-(FOOTER_LEN as i64)))
            .map_err(|e| format!("seek: {e}"))?;
        let mut buf = [0u8; FOOTER_LEN];
        f.read_exact(&mut buf)
            .map_err(|e| format!("read footer: {e}"))?;
        let Some(footer) = Footer::from_bytes(&buf) else {
            return Ok(None);
        };
        if footer.format_version != FORMAT_VERSION {
            return Err(format!(
                "payload format v{} is not supported by this stub (expected v{FORMAT_VERSION})",
                footer.format_version
            ));
        }
        let manifest_end = footer
            .manifest_offset
            .checked_add(footer.manifest_len)
            .ok_or("corrupt footer: manifest range overflows")?;
        let payload_end = footer
            .payload_offset
            .checked_add(footer.payload_len)
            .ok_or("corrupt footer: payload range overflows")?;
        if footer.manifest_offset != payload_end
            || manifest_end != total - FOOTER_LEN as u64
        {
            return Err("corrupt footer: section offsets are inconsistent".into());
        }

        f.seek(SeekFrom::Start(footer.manifest_offset))
            .map_err(|e| format!("seek manifest: {e}"))?;
        let mut manifest_bytes = vec![0u8; footer.manifest_len as usize];
        f.read_exact(&mut manifest_bytes)
            .map_err(|e| format!("read manifest: {e}"))?;
        let manifest: PayloadManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| format!("parse payload manifest: {e}"))?;
        if !is_plain_file_name(&manifest.main_binary) {
            return Err(format!(
                "payload manifest names {:?} as the launcher, which is not a plain file name",
                manifest.main_binary
            ));
        }

        Ok(Some(Payload {
            exe_path: exe.to_path_buf(),
            footer,
            manifest,
        }))
    }

    // Opens the payload attached to the running setup exe.
    pub fn open_current_exe() -> Result<Option<Payload>, String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        Self::open(&exe)
    }

    // Checks the payload and manifest against the footer's checksum.
    pub fn verify(&self) -> Result<(), String> {
        self.verify_with_progress(|_| {})
    }

    // Checks the payload against its checksum while reporting how far it got.
    pub fn verify_with_progress(&self, mut progress: impl FnMut(f32)) -> Result<(), String> {
        let mut f = File::open(&self.exe_path).map_err(|e| format!("open: {e}"))?;
        f.seek(SeekFrom::Start(self.footer.payload_offset))
            .map_err(|e| format!("seek: {e}"))?;
        let total = (self.footer.payload_len + self.footer.manifest_len).max(1);
        let mut remaining = self.footer.payload_len + self.footer.manifest_len;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            f.read_exact(&mut buf[..want])
                .map_err(|e| format!("read payload: {e}"))?;
            hasher.update(&buf[..want]);
            remaining -= want as u64;
            progress((total - remaining) as f32 / total as f32);
        }
        if hasher.finalize().as_slice() != self.footer.sha256 {
            return Err("payload checksum mismatch: the installer file is corrupt".into());
        }
        Ok(())
    }

    // Returns a reader that unpacks the xz stream, plus a counter of compressed bytes read so far.
    fn decoder(&self) -> Result<(Decoder, Arc<AtomicU64>), String> {
        let f = File::open(&self.exe_path).map_err(|e| format!("open: {e}"))?;
        let region = SectionReader::new(f, self.footer.payload_offset, self.footer.payload_len)
            .map_err(|e| format!("seek payload: {e}"))?;
        let counted = CountingReader::new(region);
        let counter = counted.counter();
        let reader = lzma_rust2::XzReader::new(BufReader::with_capacity(1 << 16, counted), false);
        Ok((reader, counter))
    }

    // Lists the files in the payload by reading it through to the end.
    pub fn list(&self) -> Result<Vec<String>, String> {
        let (reader, _) = self.decoder()?;
        let mut archive = tar::Archive::new(reader);
        let mut files = Vec::new();
        for entry in archive.entries().map_err(|e| format!("tar entries: {e}"))? {
            let mut entry = entry.map_err(|e| format!("tar entry: {e}"))?;
            let rel = entry
                .path()
                .map_err(|e| format!("tar path: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            std::io::copy(&mut entry, &mut std::io::sink()).map_err(|e| format!("read {rel}: {e}"))?;
            if entry.header().entry_type().is_file() {
                files.push(rel);
            }
        }
        std::io::copy(&mut archive.into_inner(), &mut std::io::sink())
            .map_err(|e| format!("payload end: {e}"))?;
        Ok(files)
    }

    // Unpacks the payload into a folder, refusing links and unsafe paths, and returns the files written.
    pub fn extract_to(
        &self,
        dest: &Path,
        cancel: &crate::msg::Cancel,
        mut progress: impl FnMut(f32),
    ) -> Result<Vec<String>, crate::msg::EngineError> {
        let payload_len = self.footer.payload_len.max(1);
        let (reader, counter) = self.decoder()?;
        let mut archive = tar::Archive::new(reader);

        std::fs::create_dir_all(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let mut written = Vec::new();
        for entry in archive.entries().map_err(|e| format!("tar entries: {e}"))? {
            cancel.check()?;
            let mut entry = entry.map_err(|e| format!("tar entry: {e}"))?;
            let rel = entry
                .path()
                .map_err(|e| format!("tar path: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(format!("refused to extract {rel}: it is not a plain file or folder").into());
            }
            if !entry
                .unpack_in(dest)
                .map_err(|e| format!("extract {rel}: {e}"))?
            {
                return Err(format!("refused to extract unsafe path: {rel}").into());
            }
            if entry.header().entry_type().is_file() {
                written.push(rel);
            }
            progress(
                (counter.load(std::sync::atomic::Ordering::Relaxed) as f32 / payload_len as f32)
                    .min(1.0),
            );
        }
        progress(1.0);
        Ok(written)
    }

    // Writes the setup exe without its payload, which becomes the installed uninstaller.
    pub fn write_stub_copy(&self, dest: &Path) -> Result<(), String> {
        let mut src = File::open(&self.exe_path).map_err(|e| format!("open: {e}"))?;
        let mut out = File::create(dest).map_err(|e| format!("create {}: {e}", dest.display()))?;
        let mut remaining = self.footer.payload_offset;
        let mut buf = vec![0u8; 1 << 20];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            src.read_exact(&mut buf[..want])
                .map_err(|e| format!("read stub: {e}"))?;
            out.write_all(&buf[..want])
                .map_err(|e| format!("write stub: {e}"))?;
            remaining -= want as u64;
        }
        Ok(())
    }
}

// Tells whether a name is a single plain file name with no folders, drive or stream part.
fn is_plain_file_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
        && !name.contains([':', '/', '\\'])
}

struct SectionReader {
    file: File,
    remaining: u64,
}

impl SectionReader {
    // Opens a reader over one section of the file, starting at its offset.
    fn new(mut file: File, offset: u64, len: u64) -> std::io::Result<Self> {
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            file,
            remaining: len,
        })
    }
}

impl Read for SectionReader {
    // Reads from the section and stops at its end, even when the file goes on.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.remaining as usize);
        let n = self.file.read(&mut buf[..want])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

struct CountingReader<R> {
    inner: R,
    count: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl<R> CountingReader<R> {
    // Wraps a reader so the bytes passing through it are counted.
    fn new(inner: R) -> Self {
        Self {
            inner,
            count: Default::default(),
        }
    }
    // Returns a shared handle to the running byte count, readable from elsewhere.
    fn counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        self.count.clone()
    }
}

impl<R: Read> Read for CountingReader<R> {
    // Reads from the wrapped reader and adds what came through to the count.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_with_the_retired_name_fields_still_parses() {
        let json = br#"{"formatVersion":1,"productName":"Peebify Launcher","publisher":"Peebify","version":"1.2.3","mainBinary":"peebify-launcher.exe","estimatedSizeKb":10,"fileCount":2,"createdAt":"2026-01-01T00:00:00Z"}"#;
        let manifest: PayloadManifest = serde_json::from_slice(json).unwrap();
        assert_eq!(manifest.version, "1.2.3");
        assert_eq!(manifest.main_binary, "peebify-launcher.exe");
    }

    #[test]
    fn main_binary_must_be_a_plain_file_name() {
        assert!(is_plain_file_name("Peebify Launcher.exe"));
        for bad in ["", ".", "..", r"..\x.exe", "a/b.exe", r"C:\x.exe", "C:x.exe", "x.exe:ads", r"\\s\x.exe"] {
            assert!(!is_plain_file_name(bad), "{bad}");
        }
    }

    fn setup_in_format(tag: &str, format_version: u32) -> PathBuf {
        let (stub, payload) = (b"MZ stub".as_slice(), b"packed".as_slice());
        let manifest = br#"{"formatVersion":2,"version":"1.2.3","mainBinary":"peebify-launcher.exe","estimatedSizeKb":1,"fileCount":1,"createdAt":""}"#;
        let mut footer = [0u8; FOOTER_LEN];
        footer[0..8].copy_from_slice(FOOTER_MAGIC);
        footer[8..12].copy_from_slice(&format_version.to_le_bytes());
        for (at, value) in [(16, stub.len()), (24, payload.len()), (32, stub.len() + payload.len()), (40, manifest.len())] {
            footer[at..at + 8].copy_from_slice(&(value as u64).to_le_bytes());
        }
        let path = std::env::temp_dir().join(format!("peebify-payload-test-{tag}-{}.exe", std::process::id()));
        std::fs::write(&path, [stub, payload, manifest.as_slice(), footer.as_slice()].concat()).unwrap();
        path
    }

    #[test]
    fn a_payload_in_a_format_this_stub_does_not_know_is_refused() {
        let known = setup_in_format("known", FORMAT_VERSION);
        assert_eq!(Payload::open(&known).unwrap().map(|p| p.manifest.version), Some("1.2.3".to_string()));
        for other in [FORMAT_VERSION - 1, FORMAT_VERSION + 1] {
            let setup = setup_in_format(&format!("v{other}"), other);
            assert_eq!(
                Payload::open(&setup).err(),
                Some(format!("payload format v{other} is not supported by this stub (expected v{FORMAT_VERSION})"))
            );
            let _ = std::fs::remove_file(setup);
        }
        let _ = std::fs::remove_file(known);
    }
}
