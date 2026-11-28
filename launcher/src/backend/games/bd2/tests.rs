// ------------ Brown Dust II Tests ------------
// Unpacking a package, the install's version and record, the leftover packages and the settings file.

use std::path::PathBuf;
use crate::backend::downloads::validator::{FileCheck, FileValidator};
use super::*;

#[test]
fn the_size_fallback_adds_the_zip_trailer_to_the_listed_size() {
    assert_eq!(fallback_download_bytes(373_564_702), 373_564_786);
    assert_eq!(fallback_download_bytes(0), 0);
}

fn crc_of(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

fn broken(dir: &Path, files: &[Entry]) -> Vec<String> {
    files
        .iter()
        .filter(|f| FileValidator::check(&dir.join(&*f.path), f.size, &f.hash.expected(), None, |_| {}) != Ok(FileCheck::Valid))
        .map(|f| f.path.to_string())
        .collect()
}

#[derive(Default)]
struct ZipBuilder {
    body: Vec<u8>,
    central: Vec<u8>,
    entries: u16,
}

impl ZipBuilder {
    fn add(&mut self, name: &str, data: &[u8], flags: u16) {
        self.add_raw(name, data, 0, crc_of(data), data.len() as u32, flags);
    }

    fn add_raw(
        &mut self,
        name: &str,
        stored: &[u8],
        method: u16,
        crc: u32,
        uncompressed: u32,
        flags: u16,
    ) {
        let offset = self.body.len() as u32;
        let name = name.as_bytes();
        self.body.extend_from_slice(&LOCAL_FILE_SIG.to_le_bytes());
        self.body.extend_from_slice(&20u16.to_le_bytes());
        self.body.extend_from_slice(&flags.to_le_bytes());
        self.body.extend_from_slice(&method.to_le_bytes());
        self.body.extend_from_slice(&0u32.to_le_bytes());
        self.body.extend_from_slice(&crc.to_le_bytes());
        self.body
            .extend_from_slice(&(stored.len() as u32).to_le_bytes());
        self.body.extend_from_slice(&uncompressed.to_le_bytes());
        self.body
            .extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body.extend_from_slice(name);
        self.body.extend_from_slice(stored);

        self.central
            .extend_from_slice(&CENTRAL_DIR_SIG.to_le_bytes());
        self.central.extend_from_slice(&20u16.to_le_bytes());
        self.central.extend_from_slice(&20u16.to_le_bytes());
        self.central.extend_from_slice(&flags.to_le_bytes());
        self.central.extend_from_slice(&method.to_le_bytes());
        self.central.extend_from_slice(&0u32.to_le_bytes());
        self.central.extend_from_slice(&crc.to_le_bytes());
        self.central
            .extend_from_slice(&(stored.len() as u32).to_le_bytes());
        self.central.extend_from_slice(&uncompressed.to_le_bytes());
        self.central
            .extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u16.to_le_bytes());
        self.central.extend_from_slice(&0u32.to_le_bytes());
        self.central.extend_from_slice(&offset.to_le_bytes());
        self.central.extend_from_slice(name);
        self.entries += 1;
    }

    fn finish(mut self) -> Vec<u8> {
        let offset = self.body.len() as u32;
        let size = self.central.len() as u32;
        self.body.append(&mut self.central);
        self.body.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body.extend_from_slice(&self.entries.to_le_bytes());
        self.body.extend_from_slice(&self.entries.to_le_bytes());
        self.body.extend_from_slice(&size.to_le_bytes());
        self.body.extend_from_slice(&offset.to_le_bytes());
        self.body.extend_from_slice(&0u16.to_le_bytes());
        self.body
    }
}

fn inner_zip(entries: &[(&str, &[u8])], flags: u16) -> Vec<u8> {
    let mut zip = ZipBuilder::default();
    for (name, data) in entries {
        zip.add(name, data, flags);
    }
    zip.finish()
}

fn wrap_as_package(inner: &[u8], version: &str) -> Vec<u8> {
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(inner).unwrap();
    let compressed = encoder.finish().unwrap();

    let entry = format!("{version}.tied");
    let entry = entry.as_bytes();
    let mut out = Vec::new();
    out.extend_from_slice(&LOCAL_FILE_SIG.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&crc_of(inner).to_le_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
    out.extend_from_slice(&(inner.len() as u32).to_le_bytes());
    out.extend_from_slice(&(entry.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(entry);
    out.extend_from_slice(&compressed);
    out.extend_from_slice(&CENTRAL_DIR_SIG.to_le_bytes());
    out
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "peebify-bd2-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sample() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("BrownDust II.exe", b"MZ fake client bytes".as_slice()),
        ("BrownDust II_Data/", b"".as_slice()),
        ("BrownDust II_Data/level0", b"unity scene payload".as_slice()),
        ("UnityPlayer.dll", b"engine payload".as_slice()),
    ]
}

#[test]
fn unpacks_a_nested_package_and_records_every_file() {
    let inner = inner_zip(&sample(), 0);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("src");
    let out = Scratch::new("out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let files = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect("a well-formed package unpacks");

    assert_eq!(files.len(), 3, "directories are not catalogued as files");
    assert_eq!(
        std::fs::read(out.path().join("BrownDust II.exe")).unwrap(),
        b"MZ fake client bytes"
    );
    assert!(out.path().join("BrownDust II_Data").is_dir());
    assert_eq!(
        std::fs::read(out.path().join("BrownDust II_Data/level0")).unwrap(),
        b"unity scene payload"
    );

    assert!(broken(out.path(), &files).is_empty(), "freshly unpacked files must verify");
    std::fs::write(out.path().join("UnityPlayer.dll"), b"engine payloaD").unwrap();
    std::fs::remove_file(out.path().join("BrownDust II.exe")).unwrap();
    assert_eq!(broken(out.path(), &files), ["BrownDust II.exe", "UnityPlayer.dll"], "a missing file and one of the same size");
}

#[test]
fn realigns_after_entries_that_leave_compressed_bytes_unread() {
    let payload = b"deflated payload deflated payload deflated payload".as_slice();
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(payload).unwrap();
    let mut deflated = encoder.finish().unwrap();
    deflated.extend_from_slice(b"PAD!");
    let mut padded = b"stored".to_vec();
    padded.extend_from_slice(b"PAD!");

    let mut zip = ZipBuilder::default();
    zip.add_raw("dir/", b"junk", 0, 0, 0, 0);
    zip.add_raw("dir/a.bin", &deflated, 8, crc_of(payload), payload.len() as u32, 0);
    zip.add_raw("dir/b.bin", &padded, 0, crc_of(b"stored"), 6, 0);
    zip.add("dir/c.bin", b"tail", 0);
    let inner = zip.finish();
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("realign-src");
    let out = Scratch::new("realign-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let files = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect("leftover entry bytes are skipped, not read as the next header");

    assert_eq!(files.len(), 3);
    assert_eq!(std::fs::read(out.path().join("dir/a.bin")).unwrap(), payload);
    assert_eq!(std::fs::read(out.path().join("dir/b.bin")).unwrap(), b"stored");
    assert_eq!(std::fs::read(out.path().join("dir/c.bin")).unwrap(), b"tail");
}

#[test]
fn a_truncated_inner_header_is_marked_damaged() {
    let mut inner = inner_zip(&sample(), 0);
    inner.truncate(10);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("trunc-src");
    let out = Scratch::new("trunc-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let err = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect_err("a stream that ends inside a file header must fail");
    assert!(err.contains("package file header"), "{err}");
    assert!(is_damaged_package_error(&err), "{err}");
}

#[test]
fn writes_only_the_wanted_entries_but_still_catalogues_all() {
    let inner = inner_zip(&sample(), 0);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("subset-src");
    let out = Scratch::new("subset-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let wanted: HashSet<String> = HashSet::from(["UnityPlayer.dll".to_string()]);
    let cancel = AtomicBool::new(false);
    let files = extract_package(
        &archive,
        out.path(),
        Some(&wanted),
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect("a subset unpack succeeds");

    assert_eq!(files.len(), 3, "the manifest still covers every file");
    assert!(out.path().join("UnityPlayer.dll").is_file());
    assert!(!out.path().join("BrownDust II.exe").exists());
}

#[test]
fn rejects_a_package_whose_checksum_does_not_match() {
    let inner = inner_zip(&sample(), 0);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("crc-src");
    let out = Scratch::new("crc-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let err = extract_package(
        &archive,
        out.path(),
        None,
        0xDEAD_BEEF,
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect_err("a wrong tied_crc must fail");
    assert!(err.contains("failed its checksum"), "{err}");
    assert!(is_damaged_package_error(&err), "{err}");
}

#[test]
fn rejects_a_package_whose_unpacked_size_does_not_match() {
    let inner = inner_zip(&sample(), 0);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("size-src");
    let out = Scratch::new("size-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let err = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64 + 1,
        &cancel,
        |_| {},
    )
    .expect_err("a wrong unziped_size must fail");
    assert!(err.contains("the manifest promised"), "{err}");
}

#[test]
fn refuses_an_entry_that_escapes_the_install_folder() {
    let inner = inner_zip(&[("../escaped.txt", b"nope".as_slice())], 0);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("slip-src");
    let out = Scratch::new("slip-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let err = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect_err("a path escaping the install folder must be refused");
    assert!(err.contains(".."), "{err}");
}

#[test]
fn refuses_an_entry_that_uses_a_trailing_data_descriptor() {
    let inner = inner_zip(&[("thing.bin", b"payload".as_slice())], 0x0008);
    let package = wrap_as_package(&inner, "20260905000");
    let src = Scratch::new("dd-src");
    let out = Scratch::new("dd-out");
    let archive = src.write("20260905000.tied.dat", &package);

    let cancel = AtomicBool::new(false);
    let err = extract_package(
        &archive,
        out.path(),
        None,
        crc_of(&inner),
        inner.len() as u64,
        &cancel,
        |_| {},
    )
    .expect_err("a streamed entry must be refused rather than mis-parsed");
    assert!(err.contains("data descriptor"), "{err}");
}

#[test]
fn an_older_peebify_record_gives_the_version_and_the_checked_files() {
    let out = Scratch::new("record");
    out.write(
        "peebify_bd2_files.json",
        br#"{"version":"20260905000","files":[{"path":"a.bin","size":7,"crc":"F0A0E438"},{"path":"sub/b.bin","size":9,"crc":"00000001"}]}"#,
    );

    assert_eq!(installed_version(out.path()).as_deref(), Some("20260905000"));
    let files = validator::Record::load(out.path()).entries();
    assert_eq!(files.len(), 2);
    assert_eq!((&*files[0].path, files[0].size, files[0].hash), ("a.bin", 7, Hash::Crc32(0xF0A0_E438)));
    assert_eq!(files[1].hash, Hash::Crc32(1));
}

#[test]
fn adopts_the_version_from_a_package_left_by_the_official_starter() {
    let out = Scratch::new("adopt");
    std::fs::write(out.path().join("20260827002.tied.dat"), b"old").unwrap();
    std::fs::write(out.path().join("20260905000.tied.dat"), b"new").unwrap();
    std::fs::write(out.path().join("notes.tied.dat"), b"not a version").unwrap();

    assert_eq!(
        installed_version(out.path()).as_deref(),
        Some("20260905000")
    );
}

#[test]
fn a_package_left_by_a_failed_peebify_update_does_not_count_as_installed() {
    let out = Scratch::new("adopt_marker");
    out.write("20260905000.tied.dat", b"new");
    out.write(crate::backend::downloads::validator::INSTALL_MARKER_FILE, b"{}");

    assert_eq!(installed_version(out.path()), None);
}

struct Named;

impl Unpacker for Named {
    fn is_package(&self, name: &str) -> bool {
        Tied { crc: 0, bytes: 0 }.is_package(name)
    }

    fn unpack<'a>(&'a self, _: &'a Arc<JobCore>, _: &'a Path, _: &'a Path, _: Option<&'a HashSet<String>>) -> BoxFuture<'a, Result<Unpacked, String>> {
        Box::pin(async { Err(String::new()) })
    }
}

#[test]
fn packages_of_other_builds_go_and_nothing_else() {
    let out = Scratch::new("stale");
    let old = out.write("20260827002.tied.dat", b"old");
    let old_part = out.write("20260827002.tied.dat.part", b"partial");
    let current = out.write("20260905000.tied.dat", b"cur");
    let notes = out.write("notes.tied.dat", b"keep");
    let container = Container {
        parts: vec![Entry::new("20260905000.tied.dat", 3, Hash::None, "")],
        unpack: Some(Arc::new(Named)),
        room: 0,
    };

    crate::backend::downloads::extract::remove_other_packages(out.path(), &container);
    assert!(!old.exists() && !old_part.exists());
    assert!(current.exists() && notes.exists());
}

#[test]
fn only_a_plain_package_file_name_is_taken_from_the_manifest() {
    assert_eq!(
        package_file_name("/20260905000.tied.dat").as_deref(),
        Ok("20260905000.tied.dat")
    );
    assert_eq!(
        package_file_name("files/Game_v2-1.tied.dat").as_deref(),
        Ok("Game_v2-1.tied.dat")
    );
    for bad in [
        "",
        "/",
        "files/",
        ".",
        "..",
        "files/..",
        r"..\..\x.dat",
        "C:x.dat",
        "x.dat.",
        ".hidden",
        "a b.dat",
    ] {
        assert!(package_file_name(bad).is_err(), "{bad:?} was accepted");
    }
}

#[test]
fn launcher_settings_are_written_from_the_manifest_and_required() {
    let out = Scratch::new("settings");
    write_launcher_settings(out.path(), &json!({ "service": "bd2", "ver": 1 })).unwrap();
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(out.path().join(SETTINGS_FILE)).unwrap())
            .unwrap();
    assert_eq!(written["service"], "bd2");
    assert_eq!(written["ver"], 1);
    assert!(!out.path().join(format!("{SETTINGS_FILE}.tmp")).exists());

    let err = write_launcher_settings(out.path(), &Value::Null).unwrap_err();
    assert!(err.contains(SETTINGS_FILE), "{err}");
}

#[test]
fn merges_an_extends_chain_with_the_child_winning() {
    let mut merged = json!({});
    for doc in [
        json!({
            "download_url": "https://example.test/base",
            "exe_file": "BrownDust II.exe",
            "install_path": "Browndust2_10000001",
            "settings": { "service": "bd2_gpg", "ver": 1 },
            "last_file": { "file": "/1.tied.dat", "tied_crc": "AABBCCDD" }
        }),
        json!({
            "install_path": "BrownDust2_10000002",
            "settings": { "service": "bd2" }
        }),
    ] {
        merge_into(&mut merged, doc);
    }

    assert_eq!(merged["install_path"], "BrownDust2_10000002");
    assert_eq!(merged["settings"]["service"], "bd2");
    assert_eq!(merged["settings"]["ver"], 1, "untouched parent keys survive");
    assert_eq!(merged["exe_file"], "BrownDust II.exe");
    assert_eq!(merged["last_file"]["tied_crc"], "AABBCCDD");
}

#[test]
fn manifest_version_prefers_last_file_and_ignores_package_details() {
    let full = json!({
        "last_version": "20260101000",
        "last_file": { "version": "20260905000", "tied_crc": "not hex" }
    });
    assert_eq!(manifest_version(&full).unwrap(), "20260905000");
    let fallback = json!({ "last_version": "20260101000", "last_file": {} });
    assert_eq!(manifest_version(&fallback).unwrap(), "20260101000");
    assert!(manifest_version(&json!({ "last_file": { "version": "" } })).is_err());
}

fn real_fixture() -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/bd2-fixture/20260905000.tied.dat");
    path.is_file().then_some(path)
}

#[test]
fn unpacks_the_published_package_when_the_fixture_is_present() {
    let Some(package) = real_fixture() else {
        eprintln!("target/bd2-fixture is empty; skipping the published-package check");
        return;
    };
    let out = Scratch::new("real");
    let cancel = AtomicBool::new(false);
    let mut ticks = 0usize;
    let files = extract_package(
        &package,
        out.path(),
        None,
        0xF0A0_E438,
        892_948_987,
        &cancel,
        |_| ticks += 1,
    )
    .expect("the published package unpacks");

    assert_eq!(files.len(), 2207);
    assert!(ticks > 50, "a long unpack reports progress");
    assert_eq!(
        std::fs::metadata(out.path().join("BrownDust II.exe"))
            .unwrap()
            .len(),
        677_512
    );

    let broken = broken(out.path(), &files);
    assert!(broken.is_empty(), "{} files failed", broken.len());
}
