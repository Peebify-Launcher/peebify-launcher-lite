// ------------ File Validator and Install Records Tests ------------
// File checks, the install marker, the install record with its migration and leftovers, scan records and part sweeps.

use std::time::Duration;
use crate::backend::system::fs_util::TempDir;
use super::*;
use super::record::{
    verdict, Verdict, BD2_RECORD_FILE, INSTALL_RECORD_FORMAT, SCAN_RECORD_FILE, SCAN_RECORD_FORMAT, SOPHON_RECORD_FILE,
    SPLIT_RECORD_FILE,
};
use super::super::manifest::{Manifest, Pack};

fn recorded(files: &[Entry]) -> Record {
    Record { files: files.iter().map(RecordEntry::of).collect(), ..Record::default() }
}

const HELLO_MD5: &str = "5d41402abc4b2a76b9719d911017c592";

fn check(path: &Path, size: u64, md5: &str) -> FileCheck {
    FileValidator::check(path, size, md5, None, |_| {}).unwrap()
}

#[test]
fn each_failure_reports_its_own_reason() {
    let dir = TempDir::new("reasons");
    let file = dir.0.join("hello.bin");
    std::fs::write(&file, b"hello").unwrap();

    assert_eq!(check(&dir.0.join("absent.bin"), 5, HELLO_MD5), FileCheck::Missing);
    assert_eq!(check(&file, 6, HELLO_MD5), FileCheck::SizeMismatch);
    assert_eq!(
        check(&file, 5, "00000000000000000000000000000000"),
        FileCheck::HashMismatch
    );
    assert_eq!(check(&file, 5, &HELLO_MD5.to_uppercase()), FileCheck::Valid);
}

#[test]
fn a_crc32_checksum_is_checked_like_any_other() {
    let dir = TempDir::new("crc32");
    let file = dir.write("hello.bin", b"hello");
    let crc = crc32fast::hash(b"hello");
    assert_eq!(check(&file, 5, &format!("crc32:{crc}")), FileCheck::Valid);
    assert_eq!(check(&file, 5, &format!("crc32:{}", crc ^ 1)), FileCheck::HashMismatch);
}

#[test]
fn a_resource_without_a_checksum_is_checked_by_size() {
    let dir = TempDir::new("no-md5");
    let file = dir.0.join("client.7z");
    std::fs::write(&file, b"hello").unwrap();

    assert_eq!(check(&file, 5, ""), FileCheck::Valid);
    assert_eq!(check(&file, 6, ""), FileCheck::SizeMismatch);
    assert_eq!(check(&dir.0.join("absent.7z"), 5, ""), FileCheck::Missing);
}

#[test]
fn a_cancelled_hash_is_an_error_not_a_verdict() {
    let dir = TempDir::new("cancel");
    let file = dir.0.join("hello.bin");
    std::fs::write(&file, b"hello").unwrap();
    let cancelled = AtomicBool::new(true);

    let result = FileValidator::check(&file, 5, HELLO_MD5, Some(&cancelled), |_| {});
    assert_eq!(result, Err("Validation cancelled".to_string()));
}

#[test]
fn discarding_in_a_foreign_folder_removes_part_sidecars_and_keeps_game_files() {
    let dir = TempDir::new("discard-foreign");
    dir.write(INSTALL_MARKER_FILE, br#"{"ownedDir": false}"#);
    let game_file = dir.write("Game/data.pak", b"live");
    let part = dir.write("Game/new.pak.part", b"partial");
    let sidecar = dir.write("Game/new.pak.part.segments.json", b"{}");

    let (removed, _) = discard_partial_install_for(dir.path(), "wuwa");

    assert_eq!(removed, 3);
    assert!(game_file.exists());
    assert!(!part.exists());
    assert!(!sidecar.exists());
    assert!(!dir.path().join(INSTALL_MARKER_FILE).exists());
}

#[test]
fn another_games_owned_marker_does_not_let_a_discard_remove_the_folder() {
    let dir = TempDir::new("discard-other-game");
    dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "hsr", "ownedDir": true}"#);
    let user_file = dir.write("ReShade/preset.ini", b"mine");
    let part = dir.write("Game/new.pak.part", b"partial");
    dir.write("Game/new.pak.part.id.json", b"{}");

    discard_partial_install_for(dir.path(), "wuwa");

    assert!(user_file.exists());
    assert!(!part.exists());
}

#[test]
fn the_games_own_marker_lets_a_discard_remove_the_folder() {
    let dir = TempDir::new("discard-own-game");
    dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "wuwa", "ownedDir": true}"#);
    dir.write("Game/data.pak", b"partial");

    discard_partial_install_for(dir.path(), "wuwa");

    assert!(!dir.path().exists());
}

#[test]
fn preparing_over_another_games_marker_takes_it_over_without_owning_the_folder() {
    let dir = TempDir::new("prepare-other-game");
    dir.write(INSTALL_MARKER_FILE, br#"{"gameId": "hsr", "ownedDir": true}"#);

    prepare_install_dir(dir.path(), "wuwa").unwrap();

    let marker = read_install_marker(dir.path()).unwrap();
    assert_eq!(marker["gameId"], "wuwa");
    assert_eq!(marker["ownedDir"], false);
}

const MD5_A: &str = "0cc175b9c0f1b6a831c399e269772661";
const MD5_B: &str = "92eb5ffee6ae2fec3ad71c777531578f";

#[test]
fn only_an_untouched_file_at_its_recorded_checksum_skips_the_check() {
    let entry = RecordEntry { path: "client/a.pak".to_string(), size: 10, hash: MD5_A.to_string(), mtime: Some(77) };
    let at = |size, hash: &str, on_disk| verdict(Some(&entry), size, hash, on_disk);
    let upper = MD5_A.to_uppercase();
    assert_eq!(at(10, MD5_A, Some((10, 77))), Verdict::Trusted);
    assert_eq!(at(10, &upper, Some((10, 77))), Verdict::Trusted);
    assert_eq!(at(10, MD5_B, Some((10, 77))), Verdict::Stale);
    for (size, hash, on_disk) in [
        (10, "", Some((10, 77))),
        (11, MD5_A, Some((11, 77))),
        (10, MD5_A, Some((9, 77))),
        (10, MD5_A, Some((10, 78))),
        (10, MD5_B, Some((10, 78))),
        (10, MD5_A, None),
    ] {
        assert_eq!(at(size, hash, on_disk), Verdict::Check, "{size} {hash} {on_disk:?}");
    }
    assert_eq!(verdict(None, 10, MD5_A, Some((10, 77))), Verdict::Check);
    let unstamped = RecordEntry { mtime: None, ..entry.clone() };
    assert_eq!(verdict(Some(&unstamped), 10, MD5_A, Some((10, 77))), Verdict::Check);
}

#[test]
fn the_planner_trusts_untouched_files_until_an_update_holds_the_record() {
    let dir = TempDir::new("install-record");
    dir.write("Client/a.pak", b"aaaaaaaaaa");
    dir.write("Client/b.pak", b"bbbbbbbbbb");
    let c = dir.write("Client/c.pak", b"cccccccccc");
    let entry = |path: &str, md5: &str| Entry::new(path, 10, Hash::parse(md5), "");
    let installed = [entry("Client/a.pak", MD5_A), entry("Client/b.pak", MD5_A), entry("Client/c.pak", MD5_A)];
    let mut record = Record::of(dir.path(), "1.0", &installed);
    record.save(dir.path()).unwrap();
    let later = std::fs::metadata(&c).unwrap().modified().unwrap() + Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(&c).unwrap().set_modified(later).unwrap();

    let next = [entry("client\\A.pak", MD5_A), entry("Client/b.pak", MD5_B), entry("Client/c.pak", MD5_A)];
    let triage = Record::load(dir.path()).triage(dir.path(), &next);
    assert_eq!(triage.trusted, HashSet::from([manifest_key("Client/a.pak")]));
    assert_eq!(triage.stale, HashSet::from([manifest_key("Client/b.pak")]));

    Record::hold(dir.path(), "1.1");
    let held = Record::load(dir.path());
    assert_eq!(held.pending.as_deref(), Some("1.1"));
    assert_eq!(held.files.len(), 3, "a held record still lists what to prune");
    assert!(held.triage(dir.path(), &next).trusted.is_empty());
}

#[test]
fn a_chunked_install_trusts_files_recorded_at_their_checksum_and_size_even_mid_update() {
    let dir = TempDir::new("vouches");
    dir.write("Data/a.blk", &[0u8; 10]);
    dir.write("Data/b.blk", b"bbbb");
    let entry = |path: &str, size, md5: &str| Entry::new(path, size, Hash::parse(md5), "");
    let mut record = recorded(&[entry("Data/b.blk", 10, MD5_A)]);
    record.files.push(RecordEntry { path: "Data/a.blk".into(), size: 10, hash: MD5_A.to_uppercase(), mtime: None });
    record.pending = Some("2.0".to_string());

    let next = [entry("Data/a.blk", 10, MD5_A), entry("Data/b.blk", 10, MD5_A), entry("Data/c.blk", 10, MD5_A)];
    let both = HashSet::from([manifest_key("Data/a.blk"), manifest_key("Data/b.blk")]);
    assert_eq!(record.unchanged(&next), both, "a new file awaits the update");
    assert_eq!(record.vouches(dir.path(), &next), HashSet::from([manifest_key("Data/a.blk")]), "b is short on disk");
    for other in [entry("Data/a.blk", 10, MD5_B), entry("Data/a.blk", 11, MD5_A), entry("Data/a.blk", 10, "")] {
        assert!(record.unchanged(&[other]).is_empty());
    }
}

#[test]
fn a_sophon_install_is_read_from_its_record_with_its_tag_and_categories() {
    let dir = TempDir::new("sophon-migration");
    let applied = json!({
        "format": "sophon-v1",
        "tag": " 5.3.0 ",
        "audioLanguages": ["ja-jp"],
        "categories": [
            { "matchingField": "game", "manifestId": "m1", "files": [{ "path": "GenshinImpact.exe", "size": 10, "md5": MD5_A }] },
            { "matchingField": "ja-jp", "manifestId": "m2", "files": [{ "path": "Audio/ja.pck", "size": 4, "md5": MD5_B }] },
        ],
    });
    dir.write(SOPHON_RECORD_FILE, applied.to_string().as_bytes());

    let mut record = Record::load(dir.path());
    assert_eq!((record.version.as_str(), record.groups.as_slice()), ("5.3.0", &["game".to_string(), "ja-jp".to_string()][..]));
    assert_eq!(record.unchanged(&[Entry::new("Audio/ja.pck", 4, Hash::parse(MD5_B), "")]).len(), 1);
    record.save(dir.path()).unwrap();
    assert!(!dir.path().join(SOPHON_RECORD_FILE).exists(), "the install record replaces the Sophon record");
    let saved = Record::load(dir.path());
    assert_eq!((saved.version, saved.groups, saved.files.len()), (record.version, record.groups, 2));

    dir.write(SOPHON_RECORD_FILE, br#"{"format":"other","tag":"2.0.0","categories":[]}"#);
    std::fs::remove_file(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
    assert!(Record::load(dir.path()).version.is_empty(), "a record of another format is ignored");
}

#[test]
fn an_older_install_is_read_from_its_scan_record_and_local_index() {
    let dir = TempDir::new("record-migration");
    dir.write("Client/a.pak", b"aaaaaaaaaa");
    let stamp = on_disk_stamp(dir.path(), "Client/a.pak").unwrap().1;
    let scanned = json!({ "format": SCAN_RECORD_FORMAT, "files": [{ "path": "client/a.pak", "size": 10, "hash": MD5_A, "mtime": stamp }] });
    dir.write(SCAN_RECORD_FILE, scanned.to_string().as_bytes());
    let listed = [
        Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "https://cdn.example/Client/a.pak"),
        Entry::new("Client/old.pak", 4, Hash::parse(MD5_B), ""),
    ];
    write_local_index(dir.path(), &listed);
    write_local_index(dir.path(), &[]);
    assert_eq!(read_index_file(&dir.path().join(LOCAL_INDEX_FILE)), listed, "an empty list is never written over it");

    let record = Record::load(dir.path());
    assert_eq!(record.files.len(), 2);
    let trusted = record.triage(dir.path(), &[Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "")]);
    assert_eq!(trusted.trusted.len(), 1, "the scan record's modified time carries over");
    let old = record.files.iter().find(|f| f.path == "Client/old.pak").unwrap();
    assert_eq!((old.size, old.mtime), (4, None));
    assert_eq!(record.entries().len(), 2);

    Record::of(dir.path(), "2.0", &[]).save(dir.path()).unwrap();
    assert!(!dir.path().join(SCAN_RECORD_FILE).exists(), "the install record replaces the scan record");
    assert!(Record::load(dir.path()).files.is_empty());
}

#[test]
fn an_install_from_the_split_zip_record_keeps_its_files_checksums_and_archive() {
    let dir = TempDir::new("split-migration");
    let packs = json!([{ "url": "https://cdn.example/g.zip.001", "size": 9 }]);
    let old = json!({
        "format": "hypergryph-split-zip-v1", "version": " 1.0.2 ", "packs": packs,
        "files": [{ "path": "Data/a.bin", "size": 5, "crc32": 3 }],
    });
    dir.write(SPLIT_RECORD_FILE, old.to_string().as_bytes());
    write_local_index(dir.path(), &[Entry::new("Bundles/b.bundle", 4, Hash::parse(MD5_A), "")]);

    let mut record = Record::load(dir.path());
    assert_eq!((record.version.as_str(), record.packs.len(), record.files.len()), ("1.0.2", 1, 2));
    let listed = record.entries();
    assert_eq!(listed.iter().find(|f| &*f.path == "Data/a.bin").map(|f| f.hash), Some(Hash::Crc32(3)));
    record.save(dir.path()).unwrap();
    assert!(!dir.path().join(SPLIT_RECORD_FILE).exists(), "the install record replaces the split zip record");
    let saved = Record::load(dir.path());
    assert_eq!((saved.version, saved.packs, saved.files.len()), (record.version, record.packs, 2));

    forget_record(dir.path(), Vec::new());
    std::fs::remove_file(dir.path().join(LOCAL_INDEX_FILE)).unwrap();
    dir.write(SPLIT_RECORD_FILE, br#"{"format":"other","version":"9","packs":[],"files":[]}"#);
    assert!(Record::load(dir.path()).is_empty(), "a record of another format is ignored");
    forget_record(dir.path(), Vec::new());
    assert!(!dir.path().join(SPLIT_RECORD_FILE).exists() && !dir.path().join(INSTALL_RECORD_FILE).exists());
}

#[tokio::test]
async fn leftovers_ride_along_with_the_record_until_a_job_clears_them() {
    let dir = TempDir::new("record-leftovers");
    dir.write("Client/a.pak", b"aaaaaaaaaa");
    let manifest = Manifest { version: "2.0".to_string(), entries: vec![Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), "")], ..Manifest::default() };
    let waiting = vec![RecordEntry { path: "Client/old.pak".to_string(), size: 4, hash: MD5_B.to_string(), mtime: Some(7) }];

    let tidied = |leftovers: &[RecordEntry], files| Tidied { leftovers: leftovers.to_vec(), unknown: Unknown { files, bytes: files * 10 } };
    record_install(dir.path(), &manifest, Some(tidied(&waiting, 3))).await;
    let saved = std::fs::read_to_string(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
    assert!(saved.contains("\"leftovers\"") && saved.contains("\"unknown\""), "{saved}");
    assert_eq!(Record::load(dir.path()).leftovers(), waiting);
    assert_eq!(Record::load(dir.path()).unknown(), Some(Unknown { files: 3, bytes: 30 }));
    assert!(!Record::load(dir.path()).files().iter().any(|f| f.path == "Client/old.pak"), "a leftover is not an installed file");

    record_install(dir.path(), &manifest, None).await;
    assert_eq!(Record::load(dir.path()).leftovers(), waiting, "a job that cleaned nothing keeps the list");
    assert_eq!(Record::load(dir.path()).unknown().map(|unknown| unknown.files), Some(3));
    Record::hold(dir.path(), "2.1");
    assert_eq!(Record::load(dir.path()).leftovers(), waiting);

    keep_tidied(dir.path(), tidied(&[], 0)).await;
    let cleared = std::fs::read_to_string(dir.path().join(INSTALL_RECORD_FILE)).unwrap();
    assert!(!cleared.contains("leftovers") && Record::load(dir.path()).files().len() == 1, "{cleared}");
    assert_eq!(Record::load(dir.path()).unknown(), Some(Unknown::default()));
    assert!(Record::load(dir.path()).held(), "saving the list leaves the rest of the record as it was");

    forget_record(dir.path(), waiting.clone());
    let ledger = Record::load(dir.path());
    assert!(ledger.is_empty() && ledger.version.is_empty());
    assert_eq!((ledger.leftovers(), Record::version_at(dir.path())), (&waiting[..], None));
    forget_record(dir.path(), Vec::new());
    assert!(!dir.path().join(INSTALL_RECORD_FILE).exists());

    keep_tidied(dir.path(), tidied(&[], 2)).await;
    assert!(!dir.path().join(INSTALL_RECORD_FILE).exists(), "nothing to remember writes no record");
    let old = json!({ "format": INSTALL_RECORD_FORMAT, "version": "1.0", "files": [{ "path": "a", "size": 1, "hash": MD5_A }] });
    dir.write(INSTALL_RECORD_FILE, old.to_string().as_bytes());
    assert!(Record::load(dir.path()).leftovers().is_empty(), "a record from before the list still loads");
    assert_eq!(Record::load(dir.path()).unknown(), None, "and says nothing was counted yet");
    let stamped = RecordEntry::of(&Entry::new("Client/a.pak", 10, Hash::parse(MD5_A), ""));
    assert!(!stamped.untouched(dir.path()), "an entry without a modified time is never taken as untouched");
    let on_disk = Record::of(dir.path(), "2.0", &manifest.entries);
    assert!(on_disk.files()[0].untouched(dir.path()));
}

#[test]
fn the_version_alone_reads_the_same_as_the_whole_record_in_every_format() {
    let same = |dir: &Path| {
        let version = Record::version_at(dir);
        assert_eq!(version.clone().unwrap_or_default(), Record::load(dir).version, "{}", dir.display());
        version
    };
    let current = TempDir::new("version-current");
    let files = (0..50_000u64)
        .map(|i| RecordEntry { path: format!("Data/{i}.bin"), size: i, hash: MD5_A.into(), mtime: Some(i) })
        .collect();
    Record { version: "3.1.0".into(), pending: Some("3.2.0".into()), files, ..Record::default() }
        .save(current.path())
        .unwrap();
    assert_eq!(same(current.path()).as_deref(), Some("3.1.0"));
    assert_eq!(Record::load(current.path()).files.len(), 50_000);

    let sophon = TempDir::new("version-sophon");
    let applied = json!({ "format": "sophon-v1", "tag": " 5.3.0 ", "categories": [{ "matchingField": "game", "files": [] }] });
    sophon.write(SOPHON_RECORD_FILE, applied.to_string().as_bytes());
    assert_eq!(same(sophon.path()).as_deref(), Some("5.3.0"));
    sophon.write(INSTALL_RECORD_FILE, br#"{"format":"other","version":"9.9","files":[]}"#);
    assert_eq!(same(sophon.path()).as_deref(), Some("5.3.0"), "an install record of another format is migrated past");

    let split = TempDir::new("version-split");
    let old = json!({ "format": "hypergryph-split-zip-v1", "version": " 1.0.2 ", "packs": [], "files": [{ "path": "a", "size": 1, "crc32": 3 }] });
    split.write(SPLIT_RECORD_FILE, old.to_string().as_bytes());
    assert_eq!(same(split.path()).as_deref(), Some("1.0.2"));
    split.write(INSTALL_RECORD_FILE, br#"{"format":"peebify-install-v1","version":"9.9"}"#);
    assert_eq!(same(split.path()).as_deref(), Some("1.0.2"), "a record without its file list is migrated past");

    let bd2 = TempDir::new("version-bd2");
    bd2.write(BD2_RECORD_FILE, br#"{"version":" 00412 ","files":[{"path":"a","size":1,"crc":"ff"}]}"#);
    assert_eq!(same(bd2.path()).as_deref(), Some("00412"));

    let scanned = TempDir::new("version-scan");
    let record = json!({ "format": SCAN_RECORD_FORMAT, "files": [{ "path": "a", "size": 1, "hash": MD5_A }] });
    scanned.write(SCAN_RECORD_FILE, record.to_string().as_bytes());
    write_local_index(scanned.path(), &[Entry::new("b", 4, Hash::parse(MD5_B), "")]);
    assert_eq!(same(scanned.path()), None, "the scan record and local index name no version");
    assert_eq!(same(TempDir::new("version-none").path()), None);
}

#[tokio::test]
async fn a_manifest_that_only_lists_members_is_recorded_with_their_archive_and_adopted_installs_read_back() {
    let dir = TempDir::new("record-listed");
    let packs: Arc<[Pack]> = vec![Pack { url: "https://cdn.example/g.zip.001".into(), size: 9 }].into();
    let member = |path: &str, data: &[u8]| {
        dir.write(path, data);
        Entry::new(path, data.len() as u64, Hash::Crc32(crc32fast::hash(data)), "").member_of(&packs)
    };
    let manifest = Manifest {
        version: "2.0.0".to_string(),
        listed: vec![member("Data/a.bin", b"alpha"), member("Data/b.bin", b"bravo!")],
        containers: vec![super::super::manifest::Container::default()],
        ..Manifest::default()
    };
    assert_eq!((manifest.files().count(), manifest.installed().len()), (0, 2), "listed files are recorded, not fetched");

    record_install(dir.path(), &manifest, None).await;

    let record = super::recorded(dir.path()).await;
    assert_eq!((record.version.as_str(), record.packs.clone()), ("2.0.0", packs.to_vec()));
    let read: Vec<(String, Hash)> = record.entries().iter().map(|f| (f.path.to_string(), f.hash)).collect();
    assert!(read.contains(&("Data/b.bin".to_string(), Hash::Crc32(crc32fast::hash(b"bravo!")))), "{read:?}");
    assert_eq!(record.triage(dir.path(), &manifest.installed()).trusted.len(), 2);
}

#[test]
fn the_size_sweep_flags_short_and_missing_files_and_parts_are_cleared() {
    let dir = TempDir::new("size-sweep");
    dir.write("Client/ok.pak", b"aaaa");
    dir.write("Client/short.pak", b"aa");
    let part = dir.write("Client/ok.pak.part", b"a");
    let short = undersized_files(
        dir.path(),
        vec![
            ("Client/ok.pak".to_string(), 4),
            ("Client/short.pak".to_string(), 4),
            ("Client/missing.pak".to_string(), 4),
        ],
    );
    assert_eq!(
        short,
        HashSet::from(["Client/short.pak".to_string(), "Client/missing.pak".to_string()])
    );
    remove_part_files(dir.path(), &["Client/ok.pak".to_string()]);
    assert!(!part.exists());
    assert!(dir.path().join("Client/ok.pak").exists());
}

#[test]
fn finishing_a_file_clears_its_part_and_every_record_beside_it() {
    let dir = TempDir::new("part-records");
    let names = [
        "Client/a.pak.part",
        "Client/a.pak.part.segments.json",
        "Client/a.pak.part.segments.json.tmp",
        "Client/a.pak.part.id.json",
        "Client/a.pak.part.id.json.tmp",
    ];
    let written: Vec<PathBuf> = names.iter().map(|n| dir.write(n, b"x")).collect();
    let game_file = dir.write("Client/a.pak", b"data");

    remove_part_files(dir.path(), &["Client/a.pak".to_string()]);

    for path in &written {
        assert!(!path.exists(), "{} was left behind", path.display());
    }
    assert!(game_file.exists());
}

#[test]
fn the_sweep_removes_old_repair_and_unpack_temps_only() {
    let dir = TempDir::new("temp-sweep");
    let repair = dir.write("Client/a.pak.peebify_tmp", b"x");
    let nte = dir.write("Client/b.pak.peebify-tmp", b"x");
    let reconcile = dir.write("Game/c.bin.512.peebify-part", b"x");
    let game_file = dir.write("Client/a.pak", b"x");

    assert_eq!(sweep_orphaned_parts(dir.path(), Duration::from_secs(3600)).0, 0);
    assert_eq!(sweep_orphaned_parts(dir.path(), Duration::ZERO).0, 3);

    assert!(!repair.exists() && !nte.exists() && !reconcile.exists());
    assert!(game_file.exists());
}

#[test]
fn the_sweep_takes_a_bare_part_only_with_proof_and_never_from_saves_or_mods() {
    let dir = TempDir::new("part-proof");
    let known = dir.write("Client/a.pak.part", b"x");
    let sidecar = dir.write("Client/b.pak.part", b"x");
    let identity = dir.write("Client/b.pak.part.id.json", b"{}");
    let named = dir.write("Client/c.bin.512.peebify-part", b"x");
    let mine = dir.write("Notes/chapter.part", b"mine");
    let saved = dir.write("Saved/Config/d.pak.peebify-part", b"x");
    let modded = dir.write("Mods/e.pak.part", b"x");
    let modded_id = dir.write("Mods/e.pak.part.id.json", b"{}");
    let mut record = recorded(&[Entry::new("Client/a.pak", 1, Hash::None, "")]);
    record.save(dir.path()).unwrap();

    sweep_orphaned_parts(dir.path(), Duration::ZERO);

    assert!(!known.exists() && !sidecar.exists() && !identity.exists() && !named.exists());
    assert!(mine.exists(), "a file of the user's that ends in .part was removed");
    assert!(saved.exists() && modded.exists() && modded_id.exists(), "a saves or mods folder was swept");

    dir.write(INSTALL_MARKER_FILE, br#"{"ownedDir": false}"#);
    discard_partial_install_for(dir.path(), "wuwa");
    assert!(mine.exists() && saved.exists() && modded.exists());
}
