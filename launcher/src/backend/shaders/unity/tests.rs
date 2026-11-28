// ------------ Unity Shader Reader Tests ------------
// LZ4, finding shader blobs by shape, the serialized and UnityFS formats with their limits and stops, Direct3D 11
// programs only, and the graphics APIs a build lists.

use super::*;
use super::bundles::align;

fn lz4_literals(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let n = data.len();
    if n < 15 {
        out.push((n as u8) << 4);
    } else {
        out.push(0xf0);
        let mut rest = n - 15;
        while rest >= 255 {
            out.push(255);
            rest -= 255;
        }
        out.push(rest as u8);
    }
    out.extend_from_slice(data);
    out
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-unity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn lz4_handles_literals_and_overlapping_matches() {
    assert_eq!(lz4_block(&lz4_literals(b"hello"), 5).unwrap(), b"hello");
    let block = [0x33, b'a', b'b', b'c', 3, 0, 0x10, b'z'];
    assert_eq!(lz4_block(&block, 11).unwrap(), b"abcabcabcaz");
    let overlap = [0x1f, b'x', 1, 0, 2, 0x10, b'y'];
    let mut expected = vec![b'x'; 22];
    expected.push(b'y');
    assert_eq!(lz4_block(&overlap, 23).unwrap(), expected);
    assert!(lz4_block(&block, 12).is_none());
    assert!(lz4_block(&[0x10, b'a', 9, 0], 10).is_none());
    let long = vec![7u8; 300];
    assert_eq!(lz4_block(&lz4_literals(&long), 300).unwrap(), long);
}

type Pieces = Vec<(Vec<u8>, u32)>;

fn blob_object(prefix: &[u8], platforms: &[(u32, Pieces)], nested: bool) -> Vec<u8> {
    let mut obj = prefix.to_vec();
    let push = |obj: &mut Vec<u8>, v: u32| obj.extend(v.to_le_bytes());
    push(&mut obj, platforms.len() as u32);
    for (id, _) in platforms {
        push(&mut obj, *id);
    }
    let mut blob: Vec<u8> = Vec::new();
    let mut columns: [Vec<Vec<u32>>; 3] = Default::default();
    for (_, pieces) in platforms {
        let mut rows: [Vec<u32>; 3] = Default::default();
        for (raw, decompressed) in pieces {
            rows[0].push(blob.len() as u32);
            rows[1].push(raw.len() as u32);
            rows[2].push(*decompressed);
            blob.extend(raw);
        }
        for (column, row) in columns.iter_mut().zip(rows) {
            column.push(row);
        }
    }
    for column in &columns {
        push(&mut obj, platforms.len() as u32);
        for values in column {
            if nested {
                push(&mut obj, values.len() as u32);
            }
            for value in values {
                push(&mut obj, *value);
            }
        }
    }
    push(&mut obj, blob.len() as u32);
    obj.extend(blob);
    obj
}

#[test]
fn finds_a_flat_or_nested_blob_by_shape() {
    let payload = b"....DXBCnot-a-real-container....".to_vec();
    let compressed = lz4_literals(&payload);
    for nested in [false, true] {
        let obj = blob_object(&[0xAA; 12], &[(4, vec![(compressed.clone(), payload.len() as u32)])], nested);
        let pieces = find_blob(&obj, false).expect("blob found");
        assert_eq!(pieces, vec![payload.clone()]);
    }
}

#[test]
fn only_direct3d_11_pieces_are_decoded_whether_packed_or_stored() {
    let dx = dxbc();
    let packed = (lz4_literals(&dx), dx.len() as u32);
    let spirv = vec![0x03, 0x02, 0x23, 0x07, 1, 2, 3, 4];
    for nested in [true, false] {
        let stored_vulkan =
            blob_object(&[], &[(4, vec![packed.clone()]), (18, vec![(spirv.clone(), spirv.len() as u32)])], nested);
        assert_eq!(find_blob(&stored_vulkan, false), Some(vec![dx.clone()]), "a stored Vulkan piece");
        let empty_gl = blob_object(&[], &[(15, vec![(Vec::new(), 0)]), (4, vec![packed.clone()])], nested);
        assert_eq!(find_blob(&empty_gl, false), Some(vec![dx.clone()]), "an empty GL piece");
        let stored = blob_object(&[], &[(4, vec![(dx.clone(), dx.len() as u32)])], nested);
        assert_eq!(find_blob(&stored, false), Some(vec![dx.clone()]), "a stored piece is taken as it is");
    }
    let segments = blob_object(&[], &[(4, vec![packed.clone(), (dx.clone(), dx.len() as u32)])], true);
    assert_eq!(find_blob(&segments, false), Some(vec![dx.clone(), dx.clone()]));
    let too_many = blob_object(&[], &[(4, vec![packed.clone(); MAX_SEGMENTS + 1])], true);
    assert!(find_blob(&too_many, false).is_none());
}

#[test]
fn a_decoy_with_the_right_shape_but_no_lz4_inside_is_passed_over() {
    let dx = dxbc();
    let packed = (lz4_literals(&dx), dx.len() as u32);
    for nested in [true, false] {
        let decoy = blob_object(&[], &[(4, vec![(vec![0xff; 8], 64)])], nested);
        let real = blob_object(&[], &[(4, vec![packed.clone()])], nested);
        assert_eq!(find_blob(&[decoy, real].concat(), false), Some(vec![dx.clone()]), "nested: {nested}");
    }
}

#[test]
fn a_vulkan_only_shader_has_no_direct3d_11_programs() {
    let spirv = vec![0x03u8, 0x02, 0x23, 0x07, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
    let object = blob_object(&[], &[(18, vec![(lz4_literals(&spirv), spirv.len() as u32)])], true);
    assert!(find_blob(&object, false).is_none());
    assert!(shader_containers(&object, false).is_empty());
}

fn dxbc() -> Vec<u8> {
    let mut container = b"DXBC".to_vec();
    container.extend([0u8; 16]);
    for value in [1u32, 44, 1, 36] {
        container.extend(value.to_le_bytes());
    }
    container.extend(b"SHEX");
    container.extend(0u32.to_le_bytes());
    container
}

fn serialized_as(version: u32, classes: &[i32], objects: &[(i32, Vec<u8>)]) -> Vec<u8> {
    serialized_with(version, classes, objects, false)
}

fn serialized_with(version: u32, classes: &[i32], objects: &[(i32, Vec<u8>)], tree: bool) -> Vec<u8> {
    let mut meta = b"2021.3.0f1\0".to_vec();
    meta.extend(19u32.to_le_bytes());
    meta.push(u8::from(tree));
    meta.extend((classes.len() as i32).to_le_bytes());
    for class in classes {
        meta.extend(class.to_le_bytes());
        meta.push(0);
        if version >= 17 {
            meta.extend(0u16.to_le_bytes());
        }
        if *class == 114 {
            meta.extend([0u8; 16]);
        }
        meta.extend([0u8; 16]);
        if tree {
            let node = if version >= 19 { 32 } else { 24 };
            meta.extend(2i32.to_le_bytes());
            meta.extend(5i32.to_le_bytes());
            meta.extend(vec![0xab; 2 * node + 5]);
            if version >= 21 {
                meta.extend(1i32.to_le_bytes());
                meta.extend([0xcd; 4]);
            }
        }
    }
    meta.extend((objects.len() as i32).to_le_bytes());
    let mut offset = 0u64;
    for (type_index, object) in objects {
        meta.resize(meta.len().div_ceil(4) * 4, 0);
        meta.extend(1u64.to_le_bytes());
        match version >= 22 {
            true => meta.extend(offset.to_le_bytes()),
            false => meta.extend((offset as u32).to_le_bytes()),
        }
        meta.extend((object.len() as u32).to_le_bytes());
        meta.extend(type_index.to_le_bytes());
        if version < 17 {
            meta.extend(0u16.to_le_bytes());
            meta.push(0);
        }
        offset += object.len() as u64;
    }
    let header = if version >= 22 { 48 } else { 20 };
    let data_offset = align(header + meta.len() as u64, 16);
    let len = data_offset + offset;
    let mut out = Vec::new();
    if version >= 22 {
        for value in [0, 0, version, 0] {
            out.extend(value.to_be_bytes());
        }
        out.extend([0u8; 4]);
        out.extend((meta.len() as u32).to_be_bytes());
        out.extend(len.to_be_bytes());
        out.extend(data_offset.to_be_bytes());
        out.extend(0u64.to_be_bytes());
    } else {
        for value in [meta.len() as u32, len as u32, version, data_offset as u32] {
            out.extend(value.to_be_bytes());
        }
        out.extend([0u8; 4]);
    }
    out.extend(meta);
    out.resize(data_offset as usize, 0);
    for (_, object) in objects {
        out.extend(object);
    }
    out
}

fn serialized(objects: &[Vec<u8>]) -> Vec<u8> {
    let objects: Vec<(i32, Vec<u8>)> = objects.iter().map(|object| (0, object.clone())).collect();
    serialized_as(17, &[CLASS_SHADER], &objects)
}

pub(in crate::backend) fn shader_file(seed: u8) -> Vec<u8> {
    let mut shader = dxbc();
    shader[4] = seed;
    serialized(&[shader])
}

fn bundle_as(format: u32, nodes: &[(String, Vec<u8>)], info_kind: u32) -> Vec<u8> {
    let stream: Vec<u8> = nodes.iter().flat_map(|(_, node)| node.iter().copied()).collect();
    let mut info = vec![0u8; 16];
    info.extend(1i32.to_be_bytes());
    info.extend((stream.len() as u32).to_be_bytes());
    info.extend((stream.len() as u32).to_be_bytes());
    info.extend(0u16.to_be_bytes());
    info.extend((nodes.len() as i32).to_be_bytes());
    let mut at = 0u64;
    for (name, node) in nodes {
        info.extend(at.to_be_bytes());
        info.extend((node.len() as u64).to_be_bytes());
        info.extend(4u32.to_be_bytes());
        info.extend(name.as_bytes());
        info.push(0);
        at += node.len() as u64;
    }
    let packed = if info_kind == 0 { info.clone() } else { lz4_literals(&info) };
    let mut out = b"UnityFS\0".to_vec();
    out.extend(format.to_be_bytes());
    out.extend(b"5.x.x\x002019.4.0f1\0");
    let head_len = out.len() as u64 + 20;
    let header_end = if format >= 7 { align(head_len, 16) } else { head_len } as usize;
    let total = header_end + packed.len() + stream.len();
    out.extend((total as u64).to_be_bytes());
    for value in [packed.len() as u32, info.len() as u32, info_kind] {
        out.extend(value.to_be_bytes());
    }
    out.resize(header_end, 0);
    out.extend(packed);
    out.extend(stream);
    out
}

fn unityfs(format: u32, blocks: &[(&[u8], u16)], nodes: &[(&str, u64, u64)], info_kind: u32, flags: u32) -> Vec<u8> {
    let packed: Vec<Vec<u8>> = blocks
        .iter()
        .map(|(data, kind)| match kind {
            0 => data.to_vec(),
            2 | 3 => lz4_literals(data),
            _ => vec![0x5d; 13],
        })
        .collect();
    let mut info = vec![0u8; 16];
    info.extend((blocks.len() as i32).to_be_bytes());
    for ((data, kind), raw) in blocks.iter().zip(&packed) {
        info.extend((data.len() as u32).to_be_bytes());
        info.extend((raw.len() as u32).to_be_bytes());
        info.extend(kind.to_be_bytes());
    }
    info.extend((nodes.len() as i32).to_be_bytes());
    for (name, offset, size) in nodes {
        info.extend(offset.to_be_bytes());
        info.extend(size.to_be_bytes());
        info.extend(4u32.to_be_bytes());
        info.extend(name.as_bytes());
        info.push(0);
    }
    let info_packed = match info_kind {
        0 => info.clone(),
        1 => vec![0x5d; 32],
        _ => lz4_literals(&info),
    };
    let mut out = b"UnityFS\0".to_vec();
    out.extend(format.to_be_bytes());
    out.extend(b"5.x.x\x002019.4.0f1\0");
    let head_len = out.len() as u64 + 20;
    let header_end = if format >= 7 { align(head_len, 16) } else { head_len } as usize;
    let at_end = flags & 0x80 != 0;
    let mut data_at = if at_end { header_end } else { header_end + info_packed.len() };
    if flags & 0x200 != 0 {
        data_at = align(data_at as u64, 16) as usize;
    }
    let data = packed.concat();
    let total = data_at + data.len() + if at_end { info_packed.len() } else { 0 };
    out.extend((total as u64).to_be_bytes());
    for value in [info_packed.len() as u32, info.len() as u32, info_kind | flags] {
        out.extend(value.to_be_bytes());
    }
    out.resize(header_end, 0);
    if !at_end {
        out.extend(&info_packed);
    }
    out.resize(data_at, 0);
    out.extend(data);
    if at_end {
        out.extend(info_packed);
    }
    out
}

fn bundle(nodes: &[Vec<u8>]) -> Vec<u8> {
    let named: Vec<(String, Vec<u8>)> =
        nodes.iter().enumerate().map(|(index, node)| (format!("CAB-{index}"), node.clone())).collect();
    bundle_as(6, &named, 0)
}

struct Stopping<'a> {
    bytes: Vec<u8>,
    reads: usize,
    stop_at: usize,
    stop: &'a AtomicBool,
}

impl Source for Stopping<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        self.reads += 1;
        if self.reads == self.stop_at {
            self.stop.store(true, Ordering::Relaxed);
        }
        self.bytes.get(at as usize..at as usize + len).map(<[u8]>::to_vec)
    }
}

#[test]
fn a_stop_inside_a_bundle_or_a_serialized_file_reads_as_stopped() {
    let dir = temp("stop");
    let (plain, packed) = (dir.join("level0"), dir.join("data.unity3d"));
    std::fs::write(&plain, serialized(&[dxbc(), dxbc()])).unwrap();
    std::fs::write(&packed, bundle(&[serialized(&[dxbc()]), serialized(&[dxbc(), dxbc()])])).unwrap();
    let (go, stop) = (AtomicBool::new(false), AtomicBool::new(true));
    assert!(matches!(scan_file(&plain, &go), FileShaders::Shaders(groups) if groups.len() == 2));
    assert!(matches!(scan_file(&packed, &go), FileShaders::Shaders(groups) if groups.len() == 3));
    assert!(matches!(scan_file(&plain, &stop), FileShaders::Stopped), "a file cut short isn't noted as read");
    assert!(matches!(scan_file(&packed, &stop), FileShaders::Stopped));
    let _ = std::fs::remove_dir_all(&dir);

    let midway = AtomicBool::new(false);
    let mut source = Stopping { bytes: serialized(&[dxbc(), dxbc(), dxbc()]), reads: 0, stop_at: 3, stop: &midway };
    let groups = read_serialized(&mut source, &midway).unwrap();
    assert_eq!((groups.len(), source.reads), (1, 3), "the stop is seen before the next object is read");
}

#[test]
fn serialized_formats_16_17_and_22_are_read_and_a_bad_type_index_skips_only_its_object() {
    let dir = temp("formats");
    let go = AtomicBool::new(false);
    let classes = [CLASS_SHADER, CLASS_COMPUTE_SHADER, CLASS_BUILD_SETTINGS];
    for version in [16, 17, 22] {
        let file = serialized_as(version, &classes, &[(0, dxbc()), (1, dxbc()), (2, vec![0; 16])]);
        let path = dir.join(format!("level{version}"));
        std::fs::write(&path, &file).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2), "{version}");
        std::fs::write(&path, &file[..file.len() - 1]).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::NotUnity), "{version} one byte short");
    }
    let path = dir.join("level9");
    std::fs::write(&path, serialized_as(17, &classes, &[(0, dxbc()), (7, dxbc()), (-1, dxbc()), (1, dxbc())])).unwrap();
    assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unityfs_7_and_8_with_lz4hc_info_are_read_and_a_block_that_expands_too_far_is_refused() {
    let dir = temp("bundles");
    let go = AtomicBool::new(false);
    let path = dir.join("shaders.bundle");
    for format in [7, 8] {
        let file = bundle_as(format, &[("CAB-0".into(), serialized(&[dxbc()]))], 3);
        std::fs::write(&path, &file).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 1), "{format}");
        std::fs::write(&path, &file[..file.len() - 1]).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Unreadable(_)), "{format} one byte short");
    }
    let file = bundle(&[serialized(&[dxbc()])]);
    let info = file.windows(20).position(|w| w[..16] == [0; 16] && w[16..] == [0, 0, 0, 1]).unwrap() + 20;
    let packed = u32::from_be_bytes(file[info + 4..info + 8].try_into().unwrap());
    for (extra, opens) in [(64, true), (65, false)] {
        let mut claimed = file.clone();
        claimed[info..info + 4].copy_from_slice(&(packed * 256 + extra).to_be_bytes());
        claimed[info + 8..info + 10].copy_from_slice(&2u16.to_be_bytes());
        std::fs::write(&path, &claimed).unwrap();
        let found = scan_file(&path, &go);
        assert_eq!(matches!(found, FileShaders::NoShaders), opens, "{extra}");
        assert_eq!(matches!(found, FileShaders::Unreadable(_)), !opens, "{extra}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serialized_formats_with_type_trees_are_read_by_each_formats_node_size_and_dependencies() {
    let dir = temp("trees");
    let go = AtomicBool::new(false);
    let classes = [114, CLASS_SHADER, CLASS_COMPUTE_SHADER];
    for version in [16, 17, 19, 21, 22] {
        let file = serialized_with(version, &classes, &[(1, dxbc()), (0, vec![0; 24]), (2, dxbc())], true);
        let path = dir.join(format!("level{version}"));
        std::fs::write(&path, &file).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2), "{version}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stored_and_an_lz4_block_read_as_one_stream_with_the_block_info_at_either_end_and_the_data_aligned() {
    let dir = temp("blocks");
    let go = AtomicBool::new(false);
    let path = dir.join("shaders.bundle");
    let (first, second) = (serialized(&[dxbc()]), serialized(&[dxbc(), dxbc()]));
    let stream = [first.clone(), second.clone()].concat();
    let split = first.len() / 2;
    let nodes = [("CAB-0", 0, first.len() as u64), ("CAB-1", first.len() as u64, second.len() as u64)];
    for format in [7, 8] {
        for flags in [0, 0x80, 0x200, 0x280] {
            for info_kind in [0, 3] {
                let blocks = [(&stream[..split], 0), (&stream[split..], 3)];
                std::fs::write(&path, unityfs(format, &blocks, &nodes, info_kind, flags)).unwrap();
                let found = scan_file(&path, &go);
                let read = matches!(found, FileShaders::Shaders(groups) if groups.len() == 3);
                assert!(read, "format {format}, flags {flags:#x}, block info kind {info_kind}");
            }
        }
    }
    let plain = unityfs(7, &[(&stream[..], 0)], &nodes, 0, 0);
    assert!(unityfs(7, &[(&stream[..], 0)], &nodes, 0, 0x200).len() > plain.len(), "the data start moves to 16");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_bundle_past_its_limits_or_packed_with_lzma_reads_as_far_as_it_can() {
    let dir = temp("limits");
    let go = AtomicBool::new(false);
    let path = dir.join("shaders.bundle");
    let node = serialized(&[dxbc()]);
    let whole = [("CAB-0", 0, node.len() as u64)];
    let read = |file: Vec<u8>| {
        std::fs::write(&path, file).unwrap();
        scan_file(&path, &go)
    };
    let mut huge = unityfs(7, &[(&node[..], 2)], &whole, 0, 0);
    let info = huge.windows(20).position(|w| w[..16] == [0; 16] && w[16..] == [0, 0, 0, 1]).unwrap() + 20;
    huge[info..info + 4].copy_from_slice(&(MAX_BLOCK + 1).to_be_bytes());
    assert!(matches!(read(huge), FileShaders::Unreadable(_)), "a packed block over 256 MB");
    let lzma_info = unityfs(7, &[(&node[..], 0)], &whole, 1, 0);
    assert!(matches!(read(lzma_info), FileShaders::Unreadable(_)), "LZMA block info");
    let lzma_block = unityfs(7, &[(&node[..], 1)], &whole, 3, 0);
    assert!(matches!(read(lzma_block), FileShaders::NoShaders), "an LZMA data block under LZ4 block info");
    let past = [("CAB-0", 0, node.len() as u64), ("CAB-1", node.len() as u64, 1)];
    let skipped = read(unityfs(7, &[(&node[..], 0)], &past, 0, 0));
    assert!(matches!(skipped, FileShaders::Shaders(groups) if groups.len() == 1), "a node past the stream is skipped");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_locked_file_reads_as_failed_and_a_bundle_it_cant_parse_as_unreadable() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = temp("locked");
    let go = AtomicBool::new(false);
    let path = dir.join("level0");
    std::fs::write(&path, serialized(&[dxbc()])).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    assert!(matches!(scan_file(&path, &go), FileShaders::Failed(why) if !why.is_empty()));
    drop(held);
    assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(_)));
    let garbage = dir.join("garbage.bundle");
    std::fs::write(&garbage, [&b"UnityFS\0"[..], &[0xee; 120]].concat()).unwrap();
    assert!(matches!(scan_file(&garbage, &go), FileShaders::Unreadable(why) if why == NOT_A_BUNDLE));
    let node = serialized(&[dxbc()]);
    let whole = bundle(&[node.clone()]);
    std::fs::write(&garbage, &whole[..whole.len() - node.len() - 1]).unwrap();
    assert!(matches!(scan_file(&garbage, &go), FileShaders::Unreadable(_)), "cut short inside its block info");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn candidate_files_follow_a_junction_and_name_a_folder_that_cant_be_listed() {
    let dir = temp("junction");
    let (data, elsewhere) = (dir.join("Game_Data"), dir.join("elsewhere"));
    std::fs::create_dir_all(data.join("aa")).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(data.join("aa").join("one.bundle"), [1u8; 8]).unwrap();
    std::fs::write(data.join("aa").join("skipped.txt"), [1u8; 8]).unwrap();
    std::fs::write(elsewhere.join("two.bundle"), [1u8; 8]).unwrap();
    let link = data.join("linked");
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&elsewhere).output();
    assert!(made.is_ok_and(|out| out.status.success()));
    let (files, unlisted) = candidate_files(&data);
    assert_eq!(files, vec![data.join("aa").join("one.bundle"), link.join("two.bundle")]);
    assert!(unlisted.is_empty());
    let gone = dir.join("gone");
    let (none, missing) = candidate_files(&gone);
    assert!(none.is_empty());
    assert!(matches!(missing.as_slice(), [(folder, why)] if *folder == gone && !why.is_empty()));
    let _ = std::fs::remove_dir(&link);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hidden_and_system_folders_and_files_are_still_read() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
    };
    let mark = |path: &Path, attributes: u32| {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
    };
    let dir = temp("hidden");
    let data = dir.join("Game_Data");
    std::fs::create_dir_all(&data).unwrap();
    let (hidden, system) = (data.join("level0"), data.join("level1"));
    std::fs::write(&hidden, serialized(&[dxbc()])).unwrap();
    std::fs::write(&system, serialized(&[dxbc()])).unwrap();
    mark(&data, FILE_ATTRIBUTE_HIDDEN);
    mark(&hidden, FILE_ATTRIBUTE_HIDDEN);
    mark(&system, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
    let go = AtomicBool::new(false);
    let (files, _) = candidate_files(&data);
    assert_eq!(files, vec![hidden.clone(), system.clone()]);
    assert!(files.iter().all(|file| matches!(scan_file(file, &go), FileShaders::Shaders(_))));
    for path in [&hidden, &system, &data] {
        mark(path, FILE_ATTRIBUTE_NORMAL);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn settings(apis: &[u32]) -> Vec<u8> {
    let mut object = vec![0u8; 24];
    object.extend((apis.len() as u32).to_le_bytes());
    for api in apis {
        object.extend(api.to_le_bytes());
    }
    object
}

#[test]
fn the_build_lists_its_renderers_in_the_order_the_player_tries_them() {
    assert_eq!(graphics_apis(&settings(&[18, 2]), false), Some(vec!["dx12", "dx11"]));
    assert_eq!(graphics_apis(&settings(&[2, 21]), false), Some(vec!["dx11", "vulkan"]));
    assert_eq!(graphics_apis(&settings(&[7]), false), None);
    let dir = temp("build");
    let managers = serialized_as(17, &[CLASS_SHADER, CLASS_BUILD_SETTINGS], &[(0, dxbc()), (1, settings(&[2, 18]))]);
    std::fs::write(dir.join(MANAGERS), &managers).unwrap();
    assert_eq!(build_apis(&dir), vec!["dx11", "dx12"]);
    std::fs::remove_file(dir.join(MANAGERS)).unwrap();
    std::fs::write(dir.join("data.unity3d"), bundle_as(7, &[(MANAGERS.into(), managers)], 3)).unwrap();
    assert_eq!(build_apis(&dir), vec!["dx11", "dx12"], "inside data.unity3d");
    std::fs::remove_file(dir.join("data.unity3d")).unwrap();
    assert!(build_apis(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_last_runs_api_is_its_logs_first_version_line_under_the_app_info_names() {
    assert_eq!(app_info("Company\r\nProduct Name"), Some(("Company".into(), "Product Name".into())));
    assert_eq!(app_info("  Studio  \nGame\n"), Some(("Studio".into(), "Game".into())));
    assert_eq!(app_info("Only one line"), None);
    assert_eq!(app_info("..\r\nGame"), None);
    assert_eq!(app_info("a\\b\r\nGame"), None);
    let log = "Initialize engine version: 2021.3.8f1\r\nDirect3D:\r\n    Version:  Direct3D 11.0 [level 11.1]\r\n";
    assert_eq!(log_api(log), Some("dx11"));
    assert_eq!(log_api("Version: Direct3D 12 [level 12.1]\r\n"), Some("dx12"));
    assert_eq!(log_api("  Version:  Vulkan API version 1.3"), Some("vulkan"));
    assert_eq!(log_api("HGSetupCustomVulkan\r\nVersion: 1.2.3\r\n"), None, "an Endfield-style log names none");
}

#[test]
fn rejects_non_serialized_headers() {
    assert!(!looks_serialized(b"UnityFS\0aaaaaaaaaaaaaaaa", 100));
    let mut head = vec![0u8; 48];
    head[0..4].copy_from_slice(&100u32.to_be_bytes());
    head[4..8].copy_from_slice(&1000u32.to_be_bytes());
    head[8..12].copy_from_slice(&17u32.to_be_bytes());
    head[12..16].copy_from_slice(&200u32.to_be_bytes());
    assert!(looks_serialized(&head, 1000));
    assert!(!looks_serialized(&head, 999));
    let mut newer = vec![0u8; 48];
    newer[20..24].copy_from_slice(&100u32.to_be_bytes());
    newer[24..32].copy_from_slice(&1000u64.to_be_bytes());
    newer[32..40].copy_from_slice(&200u64.to_be_bytes());
    for (version, read) in [(22u32, true), (64, true), (65, false)] {
        newer[8..12].copy_from_slice(&version.to_be_bytes());
        assert_eq!(looks_serialized(&newer, 1000), read, "{version}");
    }
}

#[test]
fn only_a_bundle_or_a_serialized_file_may_hold_shaders_and_one_that_cant_be_opened_is_not_judged() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = temp("sniff");
    let go = AtomicBool::new(false);
    let (cache, level, bundled) = (dir.join("data_0"), dir.join("level0"), dir.join("shaders.bundle"));
    std::fs::write(&cache, [7u8; 300]).unwrap();
    std::fs::write(&level, serialized(&[dxbc()])).unwrap();
    std::fs::write(&bundled, [&BUNDLE_MAGIC[..], &[0xee; 60]].concat()).unwrap();
    assert_eq!(may_hold_shaders(&cache), Some(false));
    assert!(matches!(scan_file(&cache, &go), FileShaders::NotUnity));
    assert_eq!((may_hold_shaders(&level), may_hold_shaders(&bundled)), (Some(true), Some(true)));
    std::fs::write(&cache, b"tiny").unwrap();
    assert_eq!(may_hold_shaders(&cache), Some(false));
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&level).unwrap();
    assert_eq!(may_hold_shaders(&level), None);
    drop(held);
    assert_eq!(may_hold_shaders(&dir.join("gone")), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_object_offset_that_overflows_skips_the_object_instead_of_panicking() {
    let dir = temp("overflow");
    let entry = [1u64.to_le_bytes(), 0u64.to_le_bytes()].concat();
    let past = |mut file: Vec<u8>| {
        let at = file.windows(16).position(|w| w == entry).unwrap() + 8;
        file[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        file
    };
    let path = dir.join("level0");
    std::fs::write(&path, past(serialized_as(22, &[CLASS_SHADER], &[(0, dxbc())]))).unwrap();
    assert!(matches!(scan_file(&path, &AtomicBool::new(false)), FileShaders::NoShaders));
    std::fs::write(dir.join(MANAGERS), past(serialized_as(22, &[CLASS_BUILD_SETTINGS], &[(0, settings(&[2]))])))
        .unwrap();
    assert!(build_apis(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
