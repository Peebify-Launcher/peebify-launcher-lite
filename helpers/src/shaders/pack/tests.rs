// ------------ Shader Pack Tests ------------
// Reading packs whole, cut short or through a file, walks and scans, blobs written in place, unknown tags, lenient
// reads and records that end the good part.

use super::*;
use crate::shaders::d3d12::{self, ComputePso};

#[test]
fn records_round_trip() {
    let a = [1u8; 20];
    let b = [2u8; 20];
    let records = vec![
        Record::Blob { key: a, bytes: b"DXBC-bytes" },
        Record::Vertex { vs: a },
        Record::Pixel { vs: a, ps: b },
        Record::Compute { cs: b },
        Record::Pixel { vs: d3d12::NONE, ps: b },
        Record::Geometry { gs: a },
        Record::Tessellation { hs: a, ds: b },
        Record::Graphics12(Box::new(d3d12::sample_graphics())),
        Record::Compute12(ComputePso { root_signature: a, shader: b, node_mask: 0, flags: 0 }),
    ];
    let mut file = header();
    for r in &records {
        file.extend(encode(r));
    }
    assert_eq!(parse(&file).unwrap(), records);
    assert_eq!(header().len(), HEADER_LEN);
    let mut streamed = header();
    for r in &records {
        encode_into(&mut streamed, r).unwrap();
    }
    assert_eq!(streamed, file, "a record written straight to its file reads the same");
}

#[cfg(windows)]
#[test]
fn a_held_pack_keeps_what_it_read_and_cannot_be_cut_until_it_is_let_go() {
    let dir = std::env::temp_dir().join(format!("peebify-pack-view-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shared.pack");
    let mut file = header();
    file.extend(encode(&Record::Blob { key: [1; 20], bytes: b"held" }));
    std::fs::write(&path, &file).unwrap();
    let view = View::open(&path).unwrap();
    assert_eq!(view.bytes(), &file[..]);
    let mut grown = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    grown.write_all(&encode(&Record::Blob { key: [2; 20], bytes: b"later" })).unwrap();
    drop(grown);
    assert_eq!(view.bytes(), &file[..], "an append isn't seen");
    let cut = std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(HEADER_LEN as u64);
    assert_eq!(cut.unwrap_err().raw_os_error(), Some(1224), "Windows refuses to cut a mapped file");
    std::fs::write(dir.join("next.pack"), header()).unwrap();
    std::fs::rename(dir.join("next.pack"), &path).unwrap();
    assert_eq!(view.bytes(), &file[..], "a file renamed over it leaves what was held");
    drop(view);

    std::fs::write(&path, b"").unwrap();
    assert!(View::open(&path).unwrap().bytes().is_empty(), "an empty file is read instead");
    assert!(View::open(&dir.join("missing.pack")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pack_cut_mid_record_keeps_everything_before_the_cut() {
    let a = [1u8; 20];
    let b = [2u8; 20];
    let mut file = header();
    file.extend(encode(&Record::Blob { key: a, bytes: b"first" }));
    let whole = file.len();
    file.extend(encode(&Record::Blob { key: b, bytes: b"second" }));
    let cut = &file[..file.len() - 3];
    assert!(parse(cut).is_err());
    let (kept, skipped) = parse_lenient(cut).unwrap();
    assert_eq!((kept, skipped), (vec![Record::Blob { key: a, bytes: b"first" }], 0));

    let scan = scan_pack(&mut std::io::Cursor::new(cut)).unwrap();
    assert_eq!(scan.good as usize, whole);
    assert_eq!(scan.blobs, [a].into_iter().collect());
    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.good as usize, file.len());
    assert_eq!(scan.blobs.len(), 2);
    assert_eq!(scan_pack(&mut std::io::Cursor::new(&b"junk"[..])).unwrap().good, 0);
}

#[test]
fn a_scan_reads_the_same_through_a_buffer_or_a_file_as_from_memory_cut_tail_and_all() {
    let item = encode(&Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 }));
    let mut file = header();
    file.extend(encode(&Record::Blob { key: [1; 20], bytes: b"first" }));
    file.extend(&item);
    file.extend(vec![0u8; 3 * WALK_BUFFER]);
    file.extend(encode(&Record::Blob { key: [2; 20], bytes: &vec![9u8; 2 * WALK_BUFFER] }));
    file.extend(&encode(&Record::Blob { key: [3; 20], bytes: b"cut" })[..9]);
    let dir = std::env::temp_dir().join(format!("peebify-pack-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("recording.pack"), &file).unwrap();

    let fields = |scan: Scan| (scan.blobs.into_iter().collect::<std::collections::BTreeSet<_>>(), scan.items, scan.good);
    let memory = fields(scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap());
    let buffered = fields(scan_pack(&mut BufReader::with_capacity(16, std::io::Cursor::new(&file[..]))).unwrap());
    let on_disk = fields(scan_pack(&mut std::fs::File::open(dir.join("recording.pack")).unwrap()).unwrap());
    assert_eq!(memory.0.len(), 2);
    assert_eq!(memory.2 as usize, file.len() - 9, "the cut record is left out");
    assert_eq!(buffered, memory);
    assert_eq!(on_disk, memory);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_walk_hands_over_blob_places_and_whole_pipeline_records_up_to_the_size_asked() {
    let blob = [4u8; 20];
    let small = encode(&Record::Compute12(ComputePso { root_signature: blob, shader: blob, node_mask: 0, flags: 0 }));
    let big = encode(&Record::Graphics12(Box::new(d3d12::sample_graphics())));
    let mut file = header();
    file.extend(encode(&Record::Blob { key: blob, bytes: b"shader" }));
    file.extend(&big);
    file.extend(encode(&Record::Vertex { vs: blob }));
    file.extend(&small);
    let cut = file.len();
    file.extend(&small[..small.len() - 1]);

    let mut seen = Vec::new();
    let good = walk(std::io::Cursor::new(&file[..]), small.len(), |found| seen.push(found)).unwrap();
    assert_eq!(good as usize, cut, "the cut pipeline at the end is not handed over");
    assert_eq!(seen.len(), 2, "the big pipeline is passed over");
    let Found::Blob { key, at, len } = &seen[0] else { panic!("a blob comes first") };
    assert_eq!((*key, &file[*at as usize..(*at + *len) as usize]), (blob, &b"shader"[..]));
    let Found::Item { at, raw } = &seen[1] else { panic!("then the small pipeline") };
    assert_eq!(raw, &small);
    assert_eq!(&file[*at as usize..*at as usize + raw.len()], &small[..], "with where it starts");
}

#[test]
fn a_scan_finds_blob_keys_and_hashes_pipeline_records_the_way_the_launcher_does() {
    let blob = [4u8; 20];
    let pso = Record::Graphics12(Box::new(d3d12::sample_graphics()));
    let mut file = header();
    file.extend(encode(&Record::Blob { key: blob, bytes: b"shader" }));
    let item = encode(&pso);
    file.extend(&item);
    file.extend(encode(&Record::Vertex { vs: blob }));
    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.blobs, [blob].into_iter().collect());
    assert_eq!(scan.items, [sha1_of(&item)].into_iter().collect());
    assert_eq!(scan.good as usize, file.len());
}

#[test]
fn a_blob_written_in_place_matches_its_record_and_a_foreign_version_is_not_scanned() {
    let key = [3u8; 20];
    let mut written = Vec::new();
    write_blob(&mut written, &key, b"bytes").unwrap();
    assert_eq!(written, encode(&Record::Blob { key, bytes: b"bytes" }));

    let mut foreign = b"PBSHPACK".to_vec();
    foreign.extend(9u32.to_le_bytes());
    foreign.extend(&written);
    let scan = scan_pack(&mut std::io::Cursor::new(&foreign[..])).unwrap();
    assert_eq!((scan.good, scan.blobs.len()), (0, 0));
}

#[test]
fn unknown_tags_are_kept_whole_and_bad_items_rejected() {
    let mut file = header();
    let other = Record::Other { tag: b'Z', payload: b"from a newer build" };
    file.extend(encode(&other));
    assert_eq!(parse(&file).unwrap(), vec![other.clone()]);
    assert_eq!(encode(&parse(&file).unwrap()[0]), file[HEADER_LEN..]);

    let mut bad = header();
    bad.extend([TAG_PIXEL, 3, 0, 0, 0, 1, 2, 3]);
    assert!(parse(&bad).is_err());
    for (tag, len) in [(TAG_GEOMETRY, 40usize), (TAG_TESSELLATION, 20)] {
        let mut wrong = header();
        wrong.push(tag);
        wrong.extend((len as u32).to_le_bytes());
        wrong.extend(vec![1u8; len]);
        assert!(parse(&wrong).is_err(), "{}", tag as char);
    }
    assert!(parse(b"PBSHPACK\x09\0\0\0").is_err());
}

#[test]
fn a_lenient_read_skips_a_record_that_does_not_decode_and_keeps_the_rest() {
    let (a, b) = ([1u8; 20], [2u8; 20]);
    let mut file = header();
    file.extend(encode(&Record::Blob { key: a, bytes: b"first" }));
    file.extend([TAG_PIXEL, 3, 0, 0, 0, 1, 2, 3]);
    let mut broken = encode(&Record::Graphics12(Box::new(d3d12::sample_graphics())));
    broken.truncate(broken.len() - 4);
    let len = (broken.len() - 5) as u32;
    broken[1..5].copy_from_slice(&len.to_le_bytes());
    file.extend(&broken);
    file.extend(encode(&Record::Vertex { vs: b }));
    assert!(parse(&file).is_err(), "the strict read used by the warm still refuses it");
    let (kept, skipped) = parse_lenient(&file).unwrap();
    assert_eq!(kept, vec![Record::Blob { key: a, bytes: b"first" }, Record::Vertex { vs: b }]);
    assert_eq!(skipped, 2);

    let cut = &file[..file.len() - 1];
    let (kept, _) = parse_lenient(cut).unwrap();
    assert_eq!(kept, vec![Record::Blob { key: a, bytes: b"first" }], "a cut record still ends the read");
}

#[test]
fn a_pipeline_record_longer_than_any_pipeline_ends_the_good_part() {
    let key = [5u8; 20];
    let mut file = header();
    file.extend(encode(&Record::Blob { key, bytes: b"kept" }));
    let whole = file.len();
    file.push(TAG_GRAPHICS12);
    file.extend(((MAX_ITEM_BYTES - 4) as u32).to_le_bytes());
    file.extend(vec![7u8; MAX_ITEM_BYTES - 4]);
    file.extend(encode(&Record::Blob { key: [6; 20], bytes: b"after" }));

    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.good as usize, whole, "a writer appends where the damaged record starts");
    assert_eq!((scan.blobs, scan.items.len()), ([key].into_iter().collect(), 0));
    let mut seen = 0;
    let good = walk(std::io::Cursor::new(&file[..]), usize::MAX, |_| seen += 1).unwrap();
    assert_eq!((good as usize, seen), (whole, 1), "even a walk that asks for every pipeline stops there");
}

#[test]
fn a_pipeline_with_a_name_too_long_to_read_back_hides_nothing_after_it() {
    let mut long = d3d12::sample_graphics();
    long.input[0].name = "A".repeat(200);
    let after = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 });
    let mut file = header();
    file.extend(encode(&Record::Graphics12(Box::new(long))));
    file.extend(encode(&after));
    assert!(parse(&file).is_err());
    assert_eq!(parse_lenient(&file).unwrap(), (vec![after], 1));
}

#[test]
fn a_zero_filled_tail_ends_the_data() {
    let key = [5u8; 20];
    let mut file = header();
    file.extend(encode(&Record::Blob { key, bytes: b"kept" }));
    let whole = file.len();
    file.extend([0u8; 4096]);

    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.good as usize, whole, "a writer appends where the zeros start");
    assert_eq!(scan.blobs, [key].into_iter().collect());
    let kept = vec![Record::Blob { key, bytes: b"kept" }];
    assert_eq!(parse_lenient(&file).unwrap(), (kept.clone(), 0));
    assert_eq!(parse(&file).unwrap(), kept, "the strict read keeps what comes before the zeros");

    let mut cut = file.clone();
    cut.extend(&encode(&Record::Blob { key: [6; 20], bytes: b"cut" })[..9]);
    assert_eq!(scan_pack(&mut std::io::Cursor::new(&cut[..])).unwrap().good as usize, whole);
}

#[test]
fn records_an_older_build_appended_after_a_run_of_zeros_are_still_read() {
    let (a, b) = ([5u8; 20], [6u8; 20]);
    let item = encode(&Record::Compute12(ComputePso { root_signature: b, shader: b, node_mask: 0, flags: 0 }));
    let mut file = header();
    file.extend(encode(&Record::Blob { key: a, bytes: b"before" }));
    file.extend(vec![0u8; 5 * 30_000]);
    file.extend(encode(&Record::Blob { key: b, bytes: b"after the zeros" }));
    file.extend(&item);

    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.good as usize, file.len(), "nothing after the zeros is cut off");
    assert_eq!(scan.blobs, [a, b].into_iter().collect());
    assert_eq!(scan.items, [sha1_of(&item)].into_iter().collect());
    let records = vec![
        Record::Blob { key: a, bytes: b"before" },
        Record::Blob { key: b, bytes: b"after the zeros" },
        decode_framed(&item).unwrap(),
    ];
    assert_eq!(parse_lenient(&file).unwrap(), (records.clone(), 0));
    assert_eq!(parse(&file).unwrap(), records);

    let mut places = Vec::new();
    walk(std::io::Cursor::new(&file[..]), 0, |found| {
        if let Found::Blob { at, len, .. } = found {
            places.push(file[at as usize..(at + len) as usize].to_vec());
        }
    })
    .unwrap();
    assert_eq!(places, vec![b"before".to_vec(), b"after the zeros".to_vec()]);
}

#[test]
fn a_record_names_each_key_it_needs_once() {
    let (a, b) = ([1u8; 20], [2u8; 20]);
    assert_eq!(Record::Pixel { vs: a, ps: b }.keys(), vec![a, b]);
    assert_eq!(Record::Pixel { vs: a, ps: a }.keys(), vec![a]);
    assert_eq!(Record::Pixel { vs: d3d12::NONE, ps: b }.keys(), vec![b], "a vertex shader the warm makes needs no blob");
    assert_eq!(Record::Tessellation { hs: a, ds: b }.keys(), vec![a, b]);
    assert_eq!(Record::Geometry { gs: b }.keys(), vec![b]);
    let mut pso = d3d12::sample_graphics();
    pso.root_signature = a;
    pso.shaders = [a, b, d3d12::NONE, b, d3d12::NONE];
    assert_eq!(Record::Graphics12(Box::new(pso)).keys(), vec![a, b], "no empty stages and no repeats");
    assert_eq!(Record::Compute12(ComputePso { root_signature: d3d12::NONE, shader: b, node_mask: 0, flags: 0 }).keys(), vec![b]);
    assert!(Record::Blob { key: a, bytes: b"x" }.keys().is_empty());
    assert_eq!(Record::Compute12(ComputePso { root_signature: a, shader: b, node_mask: 0, flags: 0 }).roots(), vec![a]);
    assert!(Record::Compute12(ComputePso { root_signature: d3d12::NONE, shader: b, node_mask: 0, flags: 0 }).roots().is_empty());
    assert!(Record::Pixel { vs: a, ps: b }.roots().is_empty(), "Direct3D 11 has no root signatures");
}

#[test]
fn a_session_record_round_trips_and_every_reader_steps_over_it() {
    let key = [7u8; 20];
    let mark = session_record(" 1.2.0+hotfix ", SESSION_LAYERS);
    let Some(Record::Other { tag: TAG_SESSION, payload }) = decode_framed(&mark) else { panic!("an M record") };
    assert_eq!(parse_session(payload), Some(Session { label: "1.2.0+hotfix".into(), flags: SESSION_LAYERS }));

    let mut file = header();
    file.extend(encode(&Record::Blob { key, bytes: b"before" }));
    file.extend(&mark);
    file.extend(encode(&Record::Blob { key: [8; 20], bytes: b"after" }));
    let marked = file.len();
    file.extend(session_record("", 0));
    assert_eq!(parse(&file).unwrap().len(), 4);
    let (kept, skipped) = parse_lenient(&file).unwrap();
    assert_eq!((kept.iter().filter(|r| matches!(r, Record::Blob { .. })).count(), skipped), (2, 0));
    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!((scan.good as usize, scan.blobs.len()), (file.len(), 2), "a writer appends after the last mark");

    let mut sessions = Vec::new();
    walk(std::io::Cursor::new(&file[..marked]), 0, |found| {
        if let Found::Session(session) = found {
            sessions.push(session);
        }
    })
    .unwrap();
    assert_eq!(sessions, vec![Some(Session { label: "1.2.0+hotfix".into(), flags: SESSION_LAYERS })]);
}

#[test]
fn a_label_that_does_not_fit_is_left_empty_and_a_strange_mark_reads_as_unknown() {
    assert_eq!(version_label(" 5.1.0 "), Some("5.1.0"));
    assert_eq!(version_label("1.0 beta"), None);
    assert_eq!(version_label(&"9".repeat(MAX_LABEL + 1)), None);
    assert_eq!(version_label(""), None);
    let unfit = session_record("1.0 beta", 0);
    let Some(Record::Other { payload, .. }) = decode_framed(&unfit) else { panic!("an M record") };
    assert_eq!(parse_session(payload), Some(Session { label: String::new(), flags: 0 }));
    assert_eq!(parse_session(&[2, 0, 0]), None, "a format this build doesn't know");
    assert_eq!(parse_session(&[SESSION_FORMAT, 0, 3, b'1', b'.']), None, "a cut label");
    assert_eq!(parse_session(&[SESSION_FORMAT, 0, 1, b' ']), None);

    let mut file = header();
    file.extend(encode(&Record::Other { tag: TAG_SESSION, payload: &[SESSION_FORMAT; 40] }));
    let mut sessions = Vec::new();
    walk(std::io::Cursor::new(&file[..]), 0, |found| {
        if let Found::Session(session) = found {
            sessions.push(session);
        }
    })
    .unwrap();
    assert_eq!(sessions, vec![None]);
}

#[test]
fn a_state_object_is_an_item_every_reader_takes_like_a_pipeline_up_to_the_item_size() {
    use crate::shaders::d3d12::{state, StateObject, Subobject};
    let (library, root) = ([3u8; 20], [4u8; 20]);
    let object = StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil: library, exports: Vec::new() }],
    };
    let record = Record::State12(Box::new(object));
    assert!(record.is_item());
    assert_eq!(record.keys(), vec![root, library]);
    assert_eq!(record.roots(), vec![root], "the library is a shader, not a root signature");
    let raw = encode(&record);
    assert_eq!(raw[0], b'r', "a tag older builds pass over as a record from a newer build");
    assert_eq!(decode_framed(&raw), Some(record.clone()));

    let mut file = header();
    file.extend(encode(&Record::Blob { key: library, bytes: b"library" }));
    file.extend(&raw);
    assert_eq!(parse(&file).unwrap()[1], record);
    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.items, [sha1_of(&raw)].into_iter().collect(), "a writer knows it holds the object");

    let whole = file.len();
    file.push(TAG_STATE12);
    file.extend(((MAX_ITEM_BYTES - 4) as u32).to_le_bytes());
    file.extend(vec![0u8; MAX_ITEM_BYTES - 4]);
    assert_eq!(scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap().good as usize, whole);
    assert!(parse(&file).is_err());
}

fn element(name: &str, semantic_index: u32, format: u32, slot: u32, offset: u32) -> InputElement {
    InputElement { name: name.into(), semantic_index, format, slot, offset, class: 0, step: 0 }
}

fn sample_layout() -> Layout11 {
    Layout11 { vs: [7; 20], input: vec![element("POSITION", 0, 6, 0, 0), element("TEXCOORD", 0, 16, 0, u32::MAX)] }
}

#[test]
fn an_input_layout_is_an_item_every_reader_takes_and_its_bytes_are_pinned() {
    let record = Record::Layout11(Box::new(sample_layout()));
    assert!(record.is_item());
    assert_eq!(record.keys(), vec![[7; 20]]);
    assert!(record.roots().is_empty());
    let raw = encode(&record);
    assert_eq!(raw[0], b'L', "a tag older builds pass over as a record from a newer build");
    assert_eq!(decode_framed(&raw), Some(record.clone()));
    assert_eq!(
        raw.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        concat!(
            "4c60000000", "0707070707070707070707070707070707070707", "02000000",
            "08000000", "504f534954494f4e", "00000000", "06000000", "00000000", "00000000", "00000000", "00000000",
            "08000000", "544558434f4f5244", "00000000", "10000000", "00000000", "ffffffff", "00000000", "00000000",
        ),
        "the server checks the same bytes"
    );

    let mut file = header();
    file.extend(encode(&Record::Blob { key: [7; 20], bytes: b"vertex" }));
    file.extend(&raw);
    assert_eq!(parse(&file).unwrap()[1], record);
    let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
    assert_eq!(scan.items, [sha1_of(&raw)].into_iter().collect(), "a writer knows it holds the layout");
    let mut seen = Vec::new();
    walk(std::io::Cursor::new(&file[..]), MAX_ITEM_BYTES, |found| {
        if let Found::Item { raw, .. } = found {
            seen.push(raw);
        }
    })
    .unwrap();
    assert_eq!(seen, vec![raw]);
}

#[test]
fn an_input_layout_reads_back_only_within_what_direct3d_11_takes() {
    let fits = |change: &dyn Fn(&mut Layout11)| {
        let mut layout = sample_layout();
        change(&mut layout);
        decode_framed(&encode(&Record::Layout11(Box::new(layout)))).is_some()
    };
    assert!(fits(&|_| {}));
    assert!(fits(&|l| l.input = vec![element("A_1", 3, 255, 31, 0); MAX_LAYOUT_ELEMENTS]));
    assert!(fits(&|l| l.input[0].name = "N".repeat(MAX_SEMANTIC)));
    assert!(fits(&|l| (l.input[1].class, l.input[1].step) = (1, 4)), "per-instance data steps");
    assert!(!fits(&|l| l.vs = NONE), "a layout for no shader");
    assert!(!fits(&|l| l.input.clear()), "no elements");
    assert!(!fits(&|l| l.input = vec![element("A", 0, 6, 0, 0); MAX_LAYOUT_ELEMENTS + 1]));
    assert!(!fits(&|l| l.input[0].name = "N".repeat(MAX_SEMANTIC + 1)));
    assert!(!fits(&|l| l.input[0].name = String::new()));
    assert!(!fits(&|l| l.input[0].name = "TEX COORD".into()), "a space");
    assert!(!fits(&|l| l.input[0].name = "POSITIÖN".into()), "not ASCII");
    assert!(!fits(&|l| l.input[0].format = 0), "an unknown format");
    assert!(!fits(&|l| l.input[0].format = 256));
    assert!(!fits(&|l| l.input[0].slot = 32), "past the last slot");
    assert!(!fits(&|l| l.input[0].class = 2), "neither per-vertex nor per-instance");
    assert!(!fits(&|l| l.input[0].step = 1), "per-vertex data with a step rate");

    let raw = encode(&Record::Layout11(Box::new(sample_layout())));
    let reframed = |payload: &[u8]| {
        let mut out = vec![b'L'];
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(payload);
        out
    };
    assert!(decode_framed(&reframed(&[&raw[5..], &[0]].concat())).is_none(), "a byte past the last element");
    assert!(decode_framed(&reframed(&raw[5..raw.len() - 1])).is_none(), "cut inside the last element");
    let mut counted = raw[5..].to_vec();
    counted[20] = 3;
    assert!(decode_framed(&reframed(&counted)).is_none(), "more elements named than written");
    let mut file = header();
    file.extend(reframed(&counted));
    assert!(parse(&file).is_err());
    assert_eq!(parse_lenient(&file).unwrap(), (Vec::new(), 1), "a lenient read skips it");
}

#[test]
fn a_framed_record_decodes_only_when_its_length_is_right() {
    let item = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 });
    let raw = encode(&item);
    assert_eq!(decode_framed(&raw), Some(item));
    let mut longer = raw.clone();
    longer.push(0);
    assert!(decode_framed(&longer).is_none());
    assert!(decode_framed(&raw[..raw.len() - 1]).is_none());
    assert!(decode_framed(&raw[..4]).is_none());
}
