// ------------ Zip Members Tests ------------
// The zip index and member readers, the range reader across split packs, retry rules, and fetching members by range.

use std::sync::atomic::{AtomicBool, Ordering};
use std::path::PathBuf;
use io::Cursor;
use crate::backend::downloads::validator::{FileCheck, FileValidator};
use crate::backend::system::fs_util::TempDir;
use super::*;
use super::index::{CD_ENTRY_SIG, EOCD64_LOCATOR_SIG, EOCD64_SIG, EOCD_SIG, METHOD_DEFLATE, METHOD_STORED};

fn put16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn build_zip(items: &[(&str, &[u8])], zip64: bool, comment: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in items {
        let offset = out.len() as u32;
        let crc = crc32fast::hash(data);
        put32(&mut out, LOCAL_HEADER_SIG);
        put16(&mut out, 20);
        put16(&mut out, 0);
        put16(&mut out, METHOD_STORED);
        put32(&mut out, 0);
        put32(&mut out, crc);
        put32(&mut out, data.len() as u32);
        put32(&mut out, data.len() as u32);
        put16(&mut out, name.len() as u16);
        put16(&mut out, 0);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        put32(&mut central, CD_ENTRY_SIG);
        put16(&mut central, 20);
        put16(&mut central, 20);
        put16(&mut central, 0);
        put16(&mut central, METHOD_STORED);
        put32(&mut central, 0);
        put32(&mut central, crc);
        put32(&mut central, data.len() as u32);
        put32(&mut central, data.len() as u32);
        put16(&mut central, name.len() as u16);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put16(&mut central, 0);
        put32(&mut central, 0);
        put32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u64;
    let cd_size = central.len() as u64;
    out.extend_from_slice(&central);
    if zip64 {
        let eocd64_pos = out.len() as u64;
        put32(&mut out, EOCD64_SIG);
        put64(&mut out, 44);
        put16(&mut out, 45);
        put16(&mut out, 45);
        put32(&mut out, 0);
        put32(&mut out, 0);
        put64(&mut out, items.len() as u64);
        put64(&mut out, items.len() as u64);
        put64(&mut out, cd_size);
        put64(&mut out, cd_offset);
        put32(&mut out, EOCD64_LOCATOR_SIG);
        put32(&mut out, 0);
        put64(&mut out, eocd64_pos);
        put32(&mut out, 1);
    }
    put32(&mut out, EOCD_SIG);
    put16(&mut out, 0);
    put16(&mut out, 0);
    let count = if zip64 { 0xFFFF } else { items.len() as u16 };
    put16(&mut out, count);
    put16(&mut out, count);
    put32(&mut out, if zip64 { 0xFFFF_FFFF } else { cd_size as u32 });
    put32(&mut out, if zip64 { 0xFFFF_FFFF } else { cd_offset as u32 });
    put16(&mut out, comment.len() as u16);
    out.extend_from_slice(comment);
    out
}

fn sample() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("Data/", b""),
        ("Data/a.bin", b"alpha contents"),
        ("Data/b.bin", b"bravo"),
        ("root.txt", b"charlie charlie charlie"),
    ]
}

#[test]
fn central_directory_lists_files_and_skips_directories() {
    let zip = build_zip(&sample(), false, b"");
    let entries = read_central_directory(&mut Cursor::new(zip)).unwrap();
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["Data/a.bin", "Data/b.bin", "root.txt"]);
    assert_eq!(entries[0].size, 14);
    assert_eq!(entries[0].crc32, crc32fast::hash(b"alpha contents"));
}

#[test]
fn the_index_of_split_packs_on_disk_is_read_across_the_pieces() {
    for zip64 in [false, true] {
        let dir = TempDir::new(&format!("local-listing-{zip64}"));
        let zip = build_zip(&[("Endfield.exe", b"exe"), ("Endfield_Data/", b""), ("Endfield_Data\\VFS\\a.chk", b"chunk")], zip64, b"");
        let pieces: Vec<(PathBuf, u64)> = zip
            .chunks(zip.len().div_ceil(3))
            .enumerate()
            .map(|(i, piece)| (dir.write(&format!("game.zip.{:03}", i + 1), piece), piece.len() as u64))
            .collect();
        assert_eq!(local_listing(&pieces).unwrap(), ["Endfield.exe", "Endfield_Data/VFS/a.chk"]);

        let mut short = pieces.clone();
        short[1].1 += 1;
        assert!(local_listing(&short).is_err(), "a piece not at its download size is not read");
        assert!(local_listing(&pieces[..2]).is_err(), "a missing last piece has no index");
        assert!(local_listing(&[]).is_err());
    }
}

#[test]
fn central_directory_reads_zip64_locator() {
    let zip = build_zip(&sample(), true, b"");
    let entries = read_central_directory(&mut Cursor::new(zip)).unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[2].path, "root.txt");
}

#[test]
fn central_directory_rejects_a_corrupt_record() {
    let mut zip = build_zip(&sample(), false, b"");
    let cd_start = zip
        .windows(4)
        .position(|w| w == CD_ENTRY_SIG.to_le_bytes())
        .unwrap();
    let second = cd_start + 46 + "Data/".len();
    assert_eq!(&zip[second..second + 4], &CD_ENTRY_SIG.to_le_bytes());
    zip[second] = 0;
    let err = read_central_directory(&mut Cursor::new(zip)).unwrap_err();
    assert!(err.contains("parsed 1 of 4 records"), "{err}");
}

#[test]
fn central_directory_rejects_an_oversized_size() {
    let mut zip = build_zip(&sample(), false, b"");
    let size_at = zip.len() - 22 + 12;
    zip[size_at..size_at + 4].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    let err = read_central_directory(&mut Cursor::new(zip)).unwrap_err();
    assert!(err.contains("over the"), "{err}");
}

struct LargestAllocation;

thread_local! {
    static LARGEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn note_size(size: usize) {
    let _ = LARGEST.try_with(|largest| largest.set(largest.get().max(size)));
}

unsafe impl std::alloc::GlobalAlloc for LargestAllocation {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        note_size(layout.size());
        std::alloc::System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        note_size(layout.size());
        std::alloc::System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        note_size(new_size);
        std::alloc::System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        std::alloc::System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: LargestAllocation = LargestAllocation;

#[test]
fn a_forged_record_count_reserves_no_more_than_the_directory_holds() {
    let mut zip = build_zip(&[("", &b""[..])], true, b"");
    let count_at = zip.len() - 22 - 20 - 56 + 32;
    zip[count_at..count_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    LARGEST.with(|largest| largest.set(0));
    let err = read_central_directory(&mut Cursor::new(zip)).unwrap_err();
    let reserved = LARGEST.with(std::cell::Cell::get);
    assert!(err.contains("parsed 1 of"), "{err}");
    assert!(reserved < 1 << 20, "reserved {reserved} bytes");
}

#[test]
fn central_directory_ignores_signature_inside_comment() {
    let mut comment = b"note ".to_vec();
    comment.extend_from_slice(&EOCD_SIG.to_le_bytes());
    comment.extend_from_slice(&[0xAB; 30]);
    let zip = build_zip(&sample(), false, &comment);
    let entries = read_central_directory(&mut Cursor::new(zip)).unwrap();
    assert_eq!(entries.len(), 3);
}

#[test]
fn resolve_seek_rejects_negative_targets() {
    assert_eq!(resolve_seek(10, 100, SeekFrom::Current(-4)).unwrap(), 6);
    assert_eq!(resolve_seek(10, 100, SeekFrom::End(-1)).unwrap(), 99);
    assert!(resolve_seek(3, 100, SeekFrom::Current(-4)).is_err());
}

#[test]
fn extract_one_writes_the_entry() {
    let temp = TempDir::new("extract");
    let zip = build_zip(&sample(), false, b"");
    let mut reader = Cursor::new(zip);
    let entries = read_central_directory(&mut reader).unwrap();
    let extracted = extract_one(&mut reader, &entries[2], &temp.0, &RunGate::new(), &|_| {}, &|_| {}, None).unwrap();
    assert_eq!(
        extracted,
        Extracted {
            written: 23,
            downloaded: 23
        }
    );
    assert_eq!(
        std::fs::read(temp.0.join("root.txt")).unwrap(),
        b"charlie charlie charlie"
    );
}

#[tokio::test]
async fn a_zip_of_one_file_is_read_whole_or_unpacked_over_its_destination() {
    let temp = TempDir::new("one-member");
    let zip = build_zip(&[("inner.bin", b"payload payload")], false, b"");
    assert_eq!(read_member(zip.clone(), "inner.bin", 1 << 20).unwrap(), b"payload payload");
    assert_eq!(read_member(zip.clone(), "inner.bin", 4).unwrap(), b"payl", "unpacking stops at the limit");
    assert!(read_member(zip.clone(), "other.bin", 1 << 20).unwrap_err().contains("no other.bin"));

    let path = temp.0.join("one.zip");
    std::fs::write(&path, &zip).unwrap();
    let (gate, ledger) = (peebify_transfer::control::RunGate::new(), peebify_transfer::Ledger::new(None));
    extract_member(&path, "Runtime/inner.dll", &temp.0, &gate, &ledger).unwrap();
    ledger.seal().await.unwrap();
    assert_eq!(std::fs::read(temp.0.join("Runtime").join("inner.dll")).unwrap(), b"payload payload");

    std::fs::write(&path, build_zip(&sample(), false, b"")).unwrap();
    assert!(extract_member(&path, "x", &temp.0, &gate, &ledger).unwrap_err().contains("exactly one file"));
}

#[test]
fn extract_one_reports_compressed_bytes_as_progress() {
    let temp = TempDir::new("deflate");
    let data = b"delta delta delta delta ".repeat(512);
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    io::Write::write_all(&mut encoder, &data).unwrap();
    let packed = encoder.finish().unwrap();
    let name = "packed.bin";
    let crc = crc32fast::hash(&data);
    let mut zip = Vec::new();
    put32(&mut zip, LOCAL_HEADER_SIG);
    put16(&mut zip, 20);
    put16(&mut zip, 0);
    put16(&mut zip, METHOD_DEFLATE);
    put32(&mut zip, 0);
    put32(&mut zip, crc);
    put32(&mut zip, packed.len() as u32);
    put32(&mut zip, data.len() as u32);
    put16(&mut zip, name.len() as u16);
    put16(&mut zip, 0);
    zip.extend_from_slice(name.as_bytes());
    zip.extend_from_slice(&packed);
    let entry = CdEntry {
        path: name.to_string(),
        size: data.len() as u64,
        csize: packed.len() as u64,
        crc32: crc,
        method: METHOD_DEFLATE,
        flags: 0,
        header_start: 0,
    };
    let streamed = std::cell::Cell::new(0u64);
    let on_disk = std::cell::Cell::new(0u64);

    let extracted = extract_one(
        &mut Cursor::new(zip),
        &entry,
        &temp.0,
        &RunGate::new(),
        &|n| streamed.set(streamed.get() + n),
        &|n| on_disk.set(on_disk.get() + n),
        None,
    )
    .unwrap();

    assert!(packed.len() < data.len());
    assert_eq!(
        extracted,
        Extracted {
            written: data.len() as u64,
            downloaded: packed.len() as u64
        }
    );
    assert_eq!(streamed.get(), packed.len() as u64);
    assert_eq!(on_disk.get(), data.len() as u64);
    assert_eq!(std::fs::read(temp.0.join(name)).unwrap(), data);
}

#[test]
fn range_end_respects_the_entry_bound() {
    assert_eq!(range_end(0, 256, 10_000, None), 256);
    assert_eq!(range_end(9_900, 256, 10_000, None), 10_000);
    assert_eq!(range_end(100, 8_000, 10_000, Some(1_000)), 1_000);
    assert_eq!(range_end(1_000, 8_000, 10_000, Some(1_000)), 1_001);
}

type RangeLog = Arc<parking_lot::Mutex<Vec<(usize, u64, u64)>>>;

fn range_server(parts: Vec<Vec<u8>>, cut: usize) -> (String, RangeLog) {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let parts = Arc::new(parts);
    let served_log = Arc::clone(&log);
    std::thread::spawn(move || {
        let cut_once = Arc::new(AtomicBool::new(false));
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let (parts, log, cut_once) =
                (Arc::clone(&parts), Arc::clone(&served_log), Arc::clone(&cut_once));
            std::thread::spawn(move || {
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let part: usize = line.split(' ').nth(1).unwrap()[1..].parse().unwrap();
                let mut range = (0u64, 0u64);
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    let lower = header.to_ascii_lowercase();
                    if let Some(spec) = lower.strip_prefix("range: bytes=") {
                        let (a, b) = spec.trim().split_once('-').unwrap();
                        range = (a.parse().unwrap(), b.parse().unwrap());
                    }
                }
                log.lock().push((part, range.0, range.1 + 1));
                let data = &parts[part];
                let body = &data[range.0 as usize..=range.1 as usize];
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    range.0,
                    range.1,
                    data.len()
                );
                let _ = conn.write_all(head.as_bytes());
                let streamed = body.len() as u64 > REMOTE_PROBE_CHUNK;
                if streamed && !cut_once.swap(true, Ordering::SeqCst) {
                    let _ = conn.write_all(&body[..cut.min(body.len())]);
                    let _ = conn.flush();
                    let _ = conn.shutdown(std::net::Shutdown::Both);
                    return;
                }
                let _ = conn.write_all(body);
            });
        }
    });
    (base, log)
}

#[test]
fn failures_of_the_server_are_told_from_a_package_index_nobody_hosts_any_more() {
    let gone = "central directory parse failed: read tail: HTTP Error: 404 for URL https://cdn/a.zip.001";
    assert!(remote_is_gone(gone));
    assert!(!entry_retry_allowed(&format!("stream error for 'a': {gone}"), 0));
    let busy = "stream error for 'a': HTTP Error: 503 for URL https://cdn/a.zip.001";
    assert!(!remote_is_gone(busy));
    assert!(remote_unreachable(busy));
    assert!(entry_retry_allowed(busy, 0));
    for lost in [
        "read tail: Request error: error sending request",
        "stream error for 'a': Stream error: connection reset",
        "Download stalled. The connection went idle.",
    ] {
        assert!(remote_unreachable(lost), "{lost}");
        assert!(entry_retry_allowed(lost, 0), "{lost}");
    }
}

#[test]
fn remote_reader_streams_across_parts_and_resumes_after_a_cut() {
    let data: Vec<u8> = (0..4_500_000u32).map(|i| (i % 251) as u8).collect();
    let split = 3_000_000usize;
    let cut = 1_200_000usize;
    let (base, log) = range_server(vec![data[..split].to_vec(), data[split..].to_vec()], cut);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let packs: Arc<[Pack]> = vec![
        Pack { url: format!("{base}/0").into(), size: split as u64 },
        Pack { url: format!("{base}/1").into(), size: (data.len() - split) as u64 },
    ]
    .into();
    let mut reader = HttpRangeReader::open(packs, Detached::job(), runtime.handle().clone()).unwrap();
    reader.seek(SeekFrom::Start(100)).unwrap();
    let mut out = vec![0u8; data.len() - 100];
    reader.read_exact(&mut out).unwrap();
    assert!(out == data[100..], "streamed bytes differ from the source");

    let log = log.lock().clone();
    let probe_end = 100 + REMOTE_PROBE_CHUNK;
    assert_eq!(log[0], (0, 100, probe_end));
    assert_eq!(log[1], (0, probe_end, split as u64));
    assert_eq!(log[2], (0, probe_end + cut as u64, split as u64));
    assert_eq!(log[3], (1, 0, (data.len() - split) as u64));
    assert_eq!(log.len(), 4);
}

#[test]
fn entry_retry_only_covers_transient_failures() {
    assert!(entry_retry_allowed(
        "stream error for 'a': range request failed: connection reset",
        0
    ));
    assert!(entry_retry_allowed(
        "read local header of 'a': HTTP 503 for https://cdn/x",
        1
    ));
    assert!(!entry_retry_allowed(
        "read local header of 'a': HTTP 503 for https://cdn/x",
        ENTRY_REQUEUES
    ));
    assert!(!entry_retry_allowed("stream error for 'a': HTTP 404 for u", 0));
    assert!(!entry_retry_allowed(
        "stream error for 'a': CDN ignored the Range request (returned 200)",
        0
    ));
    assert!(!entry_retry_allowed("Operation cancelled by user.", 0));
    assert!(entry_retry_allowed("checksum mismatch after fetching 'a'", 0));
    assert!(!entry_retry_allowed("checksum mismatch after fetching 'a'", 1));
    assert!(!entry_retry_allowed("failed to finalize C:/x: locked", 0));
}

#[test]
fn structural_failures_are_recognised() {
    assert!(is_structural_failure(
        "central directory parse failed: truncated, parsed 1 of 4 records"
    ));
    assert!(is_structural_failure(
        "stream error for 'a': CDN ignored the Range request (returned 200)"
    ));
    assert!(!is_structural_failure(
        "stream error for 'a': range request failed: timed out"
    ));
    assert!(!is_structural_failure("HTTP 403 for https://cdn/x"));
}

#[test]
fn a_full_disk_is_explained_once() {
    let dir = Path::new("C:/Games/Endfield");
    let raw = "write error for 'a': There is not enough space on the disk. (os error 112)";
    let explained = disk_full_advice(dir, raw.to_string());
    assert!(explained.starts_with("Not enough disk space in "), "{explained}");
    assert!(explained.contains(raw));
    assert_eq!(
        crate::backend::system::fs_util::classify(&explained),
        crate::backend::system::fs_util::FailureKind::DiskFull
    );
    assert_eq!(disk_full_advice(dir, explained.clone()), explained);
    let other = "range request failed: timed out".to_string();
    assert_eq!(disk_full_advice(dir, other.clone()), other);
}

#[test]
fn a_read_that_fails_is_worded_by_what_it_means_to_the_user() {
    for gone in ["404", "403", "410"] {
        let said = index_failure(&format!("central directory parse failed: read tail: HTTP {gone} for https://cdn/x"));
        assert!(said.contains("no longer hosted") && said.contains("Update the game"), "{said}");
    }
    for offline in ["read tail: range request failed: dns error", "read tail: HTTP 503 for https://cdn/x"] {
        assert!(index_failure(offline).contains("could not be reached"), "{offline}");
    }
    let unusable = index_failure("central directory parse failed: no end-of-central-directory signature");
    assert!(unusable.contains("unusable package index"), "{unusable}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_members_asked_for_are_extracted_and_a_record_can_name_one_without_its_place() {
    let dir = TempDir::new("members");
    let zip = build_zip(&sample(), false, b"");
    let cut = zip.len() / 2;
    let (base, _) = range_server(vec![zip[..cut].to_vec(), zip[cut..].to_vec()], 0);
    let packs: Arc<[Pack]> = vec![
        Pack { url: format!("{base}/0").into(), size: cut as u64 },
        Pack { url: format!("{base}/1").into(), size: (zip.len() - cut) as u64 },
    ]
    .into();
    let job = Detached::job();
    let listed = listing(&packs, &job).await.unwrap();
    let names: Vec<&str> = listed.iter().map(|e| &*e.path).collect();
    assert_eq!(names, ["Data/a.bin", "Data/b.bin", "root.txt"]);
    assert_eq!(listed[0].hash, Hash::Crc32(crc32fast::hash(b"alpha contents")));
    assert!(matches!(listed[0].source, Source::Member { at: Some(_), .. }));

    let intact = dir.write("Data/a.bin", b"alpha contents");
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::OpenOptions::new().write(true).open(&intact).unwrap().set_modified(long_ago).unwrap();
    dir.write("Data/b.bin", b"BRAVO");
    let broken: Vec<Entry> = listed
        .iter()
        .filter(|e| {
            let path = dir.0.join(&*e.path);
            FileValidator::check(&path, e.size, &e.hash.expected(), None, |_| {}).unwrap() != FileCheck::Valid
        })
        .cloned()
        .collect();
    assert_eq!(broken.iter().map(|e| &*e.path).collect::<Vec<_>>(), ["Data/b.bin", "root.txt"]);

    fetch_members(&dir.0, &broken[..1], Arc::clone(&job), None).await.unwrap();
    fetch_members(&dir.0, &[broken[1].clone().member_of(&packs)], job, None).await.unwrap();

    assert_eq!(std::fs::read(dir.0.join("Data/b.bin")).unwrap(), b"bravo");
    assert_eq!(std::fs::read(dir.0.join("root.txt")).unwrap(), b"charlie charlie charlie");
    assert_eq!(std::fs::metadata(&intact).unwrap().modified().unwrap(), long_ago, "a member that checks out is left alone");
    let missing = Entry::new("Data/gone.bin", 1, Hash::Crc32(0), "").member_of(&packs);
    let error = fetch_members(&dir.0, &[missing], Detached::job(), None).await.unwrap_err();
    assert!(error.contains("not in the hosted packages"), "{error}");
}
