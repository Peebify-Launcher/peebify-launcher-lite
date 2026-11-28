// ------------ Game Manifests Tests ------------
// Checksum parsing, file list entries, and the file, segment and chunk executors.

use crate::backend::system::fs_util::TempDir;
use super::*;

#[test]
fn checksums_round_trip_and_anything_else_checks_by_size() {
    let md5 = "5D41402ABC4B2A76B9719D911017C592";
    assert_eq!(Hash::parse(md5).expected(), md5.to_lowercase());
    assert_eq!(Hash::parse("crc64:1157254865370011820"), Hash::Crc64(1157254865370011820));
    assert_eq!(Hash::Crc64(0).expected(), "crc64:0");
    assert_eq!(Hash::parse("crc32:3421780262"), Hash::Crc32(3421780262));
    assert_eq!(Hash::Crc32(7).expected(), "crc32:7");
    for other in ["", "abc", "crc64:x", "crc32:-1", "crc32:4294967296", "zz41402abc4b2a76b9719d911017c592"] {
        assert_eq!(Hash::parse(other), Hash::None, "{other}");
    }
    assert_eq!(Hash::None.expected(), "");
}

#[test]
fn each_game_repairs_the_way_it_always_did() {
    let policy = |game: &dyn Fn(&Path) -> Policy| {
        let p = game(Path::new("no-such-install"));
        (p.latest, p.checksums, p.records, p.nested)
    };
    assert_eq!(policy(&|d| kuro::Kuro::default().policy(d)), (false, true, true, false), "an install nothing recorded");
    assert_eq!(policy(&|d| yostar::Yostar.policy(d)), (false, false, true, false));
    assert_eq!(policy(&|d| gf2::Gf2.policy(d)), (false, true, true, false), "an install nothing recorded");
    assert_eq!(policy(&|d| bluepoch::Bluepoch.policy(d)), (false, false, false, true));
    assert_eq!(policy(&|d| nte::Nte.policy(d)), (true, false, true, false));
    assert_eq!(policy(&|d| sophon::Sophon.policy(d)), (true, true, true, true));
    assert_eq!(policy(&|d| hypergryph::Hypergryph.policy(d)), (true, true, true, true), "an install nothing recorded");
    assert_eq!(policy(&|d| bd2::Bd2::default().policy(d)), (false, true, true, false), "an install nothing recorded");
    assert_eq!(policy(&|d| dna::Dna.policy(d)), (false, true, true, false));
}

#[test]
fn every_game_that_installs_a_local_index_writes_it_on_repair_too() {
    assert!(kuro::Kuro::default().keeps_local_index());
    assert!(yostar::Yostar.keeps_local_index());
    assert!(gf2::Gf2.keeps_local_index(), "a GF2 repair writes the index its install writes");
    assert!(bluepoch::Bluepoch.keeps_local_index());
    assert!(!sophon::Sophon.keeps_local_index());
    assert!(!nte::Nte.keeps_local_index());
    assert!(!hypergryph::Hypergryph.keeps_local_index());
    assert!(!bd2::Bd2::default().keeps_local_index());
    assert!(!dna::Dna.keeps_local_index());
}

#[test]
fn the_latest_version_is_read_from_the_feeds_version() {
    assert_eq!(gf2::Gf2.latest_version(&json!({ "version": " 1.2.3 ", "clientVersion": "9" })).as_deref(), Some("1.2.3"));
    assert_eq!(yostar::Yostar.latest_version(&json!({ "version": 7 })).as_deref(), Some("7"));
    assert_eq!(sophon::Sophon.latest_version(&json!({ "version": null })), None);
    assert_eq!(nte::Nte.latest_version(&json!({})), None);
}

#[test]
fn file_list_entries_read_either_size_and_their_own_url_first() {
    let listed = json!({ "dest": "Client/a.pak", "size": "12", "md5": "5d41402abc4b2a76b9719d911017c592" });
    let entry = Entry::from_json(&listed, "https://cdn.example/game/");
    assert_eq!((&*entry.path, entry.size), ("Client/a.pak", 12));
    assert_eq!(entry.url(), "https://cdn.example/game/Client/a.pak");
    let own = json!({ "dest": "b.pak", "size": 3, "fullUrl": "https://other.example/b.pak" });
    assert_eq!(Entry::from_json(&own, "https://cdn.example").url(), "https://other.example/b.pak");
    assert_eq!(Entry::from_json(&json!({ "dest": "c.pak" }), "").url(), "");
    assert_eq!(json_u64(Some(&json!(" 7 "))), Some(7));
    assert_eq!(json_u64(Some(&json!(null))), None);
    let shown = entry.to_json();
    assert_eq!(shown["size"], "12");
    assert_eq!(shown["fullUrl"], "https://cdn.example/game/Client/a.pak");
}

#[test]
fn url_entries_become_transfer_specs_under_the_install() {
    let dir = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
    let files = [
        Entry::new("Client/a.pak", 4, Hash::Crc64(9), "https://cdn.example/a.pak").live(),
        Entry::new("game.7z.001", 8, Hash::None, "https://cdn.example/game.7z.001"),
    ];
    let specs = file_specs(dir, &files, &None).unwrap().files;
    assert_eq!(specs[0].id, "Client/a.pak");
    assert_eq!(specs[0].path, dir.join("Client").join("a.pak"));
    assert_eq!((specs[0].size, specs[0].md5.as_str(), specs[0].live), (4, "crc64:9", true));
    assert_eq!((specs[1].md5.as_str(), specs[1].live), ("", false));
    assert_eq!(specs[1].url, "https://cdn.example/game.7z.001");
    assert!(file_specs(dir, &[Entry::new("../x", 1, Hash::None, "")], &None).is_err());
}

struct NoHooks;

impl peebify_transfer::control::Control for NoHooks {
    fn is_cancelled(&self) -> bool {
        false
    }
}

impl Hooks for NoHooks {
    fn event(&self, _event: Event) {}
}

fn md5_of(bytes: &[u8]) -> [u8; 16] {
    let mut md5 = [0u8; 16];
    hex::decode_to_slice(md5_hex(bytes), &mut md5).unwrap();
    md5
}

fn chunked(name: &str, compressed: bool, parts: &[&[u8]]) -> Entry {
    let mut offset = 0u64;
    let chunks: Vec<Chunk> = parts
        .iter()
        .map(|bytes| {
            let chunk = Chunk {
                name: hex::encode(md5_of(bytes)).into(),
                md5: md5_of(bytes),
                offset,
                compressed_size: bytes.len() as u64,
                size: bytes.len() as u64,
            };
            offset += bytes.len() as u64;
            chunk
        })
        .collect();
    let store = Arc::new(Store { prefix: "https://cdn.example.com/chunks/".into(), compressed });
    Entry {
        path: name.into(),
        size: offset,
        hash: Hash::Md5(md5_of(&parts.concat())),
        source: Source::Chunks { store, chunks: chunks.into() },
        live: false,
    }
}

fn chunk_offsets(entry: &Entry) -> Vec<u64> {
    match &entry.source {
        Source::Chunks { chunks, .. } => chunks.iter().map(|c| c.offset).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_chunked_entry_fetches_its_chunks() {
    let entry = chunked("Data/blob.blk", false, &[b"aaaa", b"bbbbbb"]);
    assert!(entry.chunked());
    assert_eq!(entry.url(), "");
    assert_eq!(entry.fetch_size(), 10);
    assert!(entry.to_json()["fullUrl"].is_null());
}

#[test]
fn a_scan_narrows_a_chunked_file_to_the_chunks_that_fail() {
    let dir = TempDir::new("chunk-scan");
    let entry = chunked("Data/blob.blk", false, &[b"aaaa", b"bbbb", b"cccc"]);
    let path = dir.0.join("Data").join("blob.blk");
    let scan = |scratch: &mut Vec<u8>| scan_chunks(&path, &entry, scratch, &AtomicBool::new(false), |_| {}).unwrap();
    let mut scratch = Vec::new();

    let (missing, check) = scan(&mut scratch).unwrap();
    assert_eq!((chunk_offsets(&missing), check), (vec![0, 4, 8], FileCheck::Missing));
    dir.write("Data/blob.blk", b"aaaa");
    assert_eq!(scan(&mut scratch).unwrap().1, FileCheck::SizeMismatch);

    dir.write("Data/blob.blk", b"aaaa\0\0\0\0cccc");
    let (gap, check) = scan(&mut scratch).unwrap();
    assert_eq!((chunk_offsets(&gap), check), (vec![4], FileCheck::HashMismatch));
    assert_eq!((gap.size, gap.fetch_size()), (12, 4));

    dir.write("Data/blob.blk", b"aaaabbbbcccc");
    assert!(scan(&mut scratch).is_none());
}

fn segmented(path: &str, parts: &[(&[u8], u64)]) -> Entry {
    let whole = parts.iter().flat_map(|(bytes, _)| bytes.iter().copied()).collect::<Vec<u8>>();
    let mut dst = 0;
    let segments: Vec<Segment> = parts
        .iter()
        .map(|(bytes, src)| {
            let part = Segment { src: *src, dst, size: bytes.len() as u64, md5: md5_of(bytes) };
            dst += part.size;
            part
        })
        .collect();
    Entry {
        path: path.into(),
        size: whole.len() as u64,
        hash: Hash::Md5(md5_of(&whole)),
        source: Source::Segments { object: "https://cdn.example/Res/pak".into(), parts: segments.into() },
        live: true,
    }
}

fn pieces(entry: &Entry) -> Vec<(u64, u64)> {
    match &entry.source {
        Source::Segments { parts, .. } => parts.iter().map(|p| (p.src, p.dst)).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn pieces_and_zips_are_fetched_into_their_files_and_empty_files_are_only_made() {
    let dir = Path::new(if cfg!(windows) { r"C:\game" } else { "/game" });
    let zipped = Entry {
        source: Source::Zip { url: "https://cdn.example/a.dll.zip".into(), size: 3, hash: Hash::Md5([1; 16]) },
        ..Entry::new("NTEGlobal/a.dll", 9, Hash::None, "")
    };
    let files = [segmented("big.pak", &[(b"head", 0), (b"tail", 40)]), segmented("none.bin", &[]), zipped];
    let specs = file_specs(dir, &files, &None).unwrap();
    assert_eq!(specs.empty, vec![("none.bin".into(), 0)]);
    let ranges: Vec<_> = specs.files.iter().map(|s| (s.id.as_str(), s.size, s.source_offset)).collect();
    assert_eq!(ranges, vec![("big.pak", 4, 0), ("big.pak", 4, 40), ("NTEGlobal/a.dll", 3, 0)]);
    assert_eq!(specs.files[0].url, "https://cdn.example/Res/pak");
    assert_eq!(specs.files[2].path, dir.join("NTEGlobal").join("a.dll.peebify-zip"));
    assert_eq!(specs.zips[0].1.as_ref(), "NTEGlobal/a.dll");
    assert_eq!(files[0].fetch_size(), 8);
    assert!(!files[2].in_place());
}

#[test]
fn a_scan_narrows_a_segmented_file_to_the_pieces_that_fail() {
    let dir = TempDir::new("segment-scan");
    let entry = segmented("big.pak", &[(b"first block", 0), (b"second block", 100)]);
    let path = dir.0.join("big.pak");
    let scan = |quick| scan_segments(&path, &entry, quick, &mut Vec::new(), &AtomicBool::new(false), |_| {}).unwrap();
    let narrowed = |found: Option<(Entry, FileCheck)>| found.map(|(e, check)| (pieces(&e), check));
    let second = vec![(100, 11)];

    assert_eq!(narrowed(scan(false)), Some((vec![(0, 0), (100, 11)], FileCheck::Missing)));
    dir.write("big.pak", b"first blockSECOND BLOCK");
    assert_eq!(narrowed(scan(false)), Some((second.clone(), FileCheck::HashMismatch)));
    assert_eq!(scan(true), None, "a quick check compares sizes only");
    dir.write("big.pak", b"first block");
    assert_eq!(narrowed(scan(false)), Some((second.clone(), FileCheck::HashMismatch)), "a short file keeps its good block");
    assert_eq!(scan(true).map(|(_, check)| check), Some(FileCheck::SizeMismatch));
    dir.write("big.pak", b"first blocksecond block and more");
    assert_eq!(narrowed(scan(false)), Some((second.clone(), FileCheck::HashMismatch)), "a long file is cut by its last block");

    dir.write("big.pak", b"first block\0\0\0\0\0\0\0\0\0\0\0\0");
    dir.write("big.pak.peebify-pending", b"");
    assert_eq!(narrowed(scan(true)), Some((second, FileCheck::HashMismatch)), "an unfinished file is checked block by block");
    assert!(pending_marker(&path).exists());
    dir.write("big.pak", b"first blocksecond block");
    assert_eq!(scan(true), None);
    assert!(!pending_marker(&path).exists(), "a whole file loses its marker");
    assert!(scan_segments(&path, &entry, false, &mut Vec::new(), &AtomicBool::new(true), |_| {}).is_err());
}

fn writer_for(dir: &TempDir, files: &[Entry]) -> (ChunkWriter, Arc<peebify_transfer::Ledger>) {
    let (targets, jobs, _) = build_chunk_jobs(files);
    let ledger = peebify_transfer::Ledger::new(None);
    let writer = ChunkWriter {
        install_dir: dir.0.clone(),
        jobs,
        targets,
        files: AssetFiles::new(None),
        hooks: Arc::new(NoHooks),
        ledger: Arc::clone(&ledger),
    };
    (writer, ledger)
}

#[tokio::test]
async fn one_fetched_chunk_lands_in_every_file_that_holds_it_and_finished_files_wait_for_the_ledger() {
    use peebify_transfer::ChunkSink;
    let dir = TempDir::new("chunk-writer");
    let files = [chunked("a.bin", false, &[b"hello ", b"world"]), chunked("sub/b.bin", false, &[b"world", b"!!"])];
    let (writer, ledger) = writer_for(&dir, &files);
    assert_eq!(writer.jobs.len(), 3, "the shared chunk is fetched once");

    for (index, job) in writer.jobs.iter().enumerate() {
        let body = [&b"hello "[..], b"world", b"!!"].into_iter().find(|b| md5_of(b) == job.md5).unwrap();
        writer.accept(index, bytes::Bytes::copy_from_slice(body)).unwrap();
    }
    let waiting = ledger.has_pending();
    let open_after = writer.files.open.lock().len();
    ledger.seal().await.unwrap();

    assert_eq!(std::fs::read(dir.0.join("a.bin")).unwrap(), b"hello world");
    assert_eq!(std::fs::read(dir.0.join("sub").join("b.bin")).unwrap(), b"world!!");
    assert!(waiting, "finished files wait for the ledger instead of a flush each");
    assert_eq!(open_after, 0);
}

#[test]
fn a_damaged_or_mismatched_chunk_is_sent_back_for_another_fetch() {
    use peebify_transfer::{ChunkError, ChunkSink};
    let dir = TempDir::new("chunk-damaged");
    let (writer, _ledger) = writer_for(&dir, &[chunked("a.bin", true, &[b"payload"])]);

    let garbage = writer.accept(0, bytes::Bytes::from_static(b"not zstd at all"));
    assert!(matches!(garbage, Err(ChunkError::Corrupt(ref why)) if why.contains("not valid zstd")), "{garbage:?}");

    let wrong = zstd::bulk::compress(b"PAYLOAD", 0).unwrap();
    let mismatch = writer.accept(0, bytes::Bytes::from(wrong));
    assert!(matches!(mismatch, Err(ChunkError::Corrupt(ref why)) if why.contains("failed verification")), "{mismatch:?}");

    let right = zstd::bulk::compress(b"payload", 0).unwrap();
    writer.accept(0, bytes::Bytes::from(right)).unwrap();
    assert_eq!(std::fs::read(dir.0.join("a.bin")).unwrap(), b"payload");
}
