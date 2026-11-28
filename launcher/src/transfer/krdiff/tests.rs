// ------------ Kuro Patch Tests ------------
// A tiny krpdiff writer for synthetic cases, plus the real 3.7.1 to 3.8.0 sample when it is on disk.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use super::*;
use crate::control::Control;
use crate::fsx::md5_hex;
use crate::testing::scratch_dir;

// ------------ Hooks ------------

#[derive(Default)]
struct Hooks {
    written: AtomicU64,
    events: AtomicU64,
    cancel_after: Option<u64>,
    cancelled: AtomicBool,
}

impl Control for Hooks {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl FileHooks for Hooks {
    fn event(&self, event: FileEvent) {
        if let FileEvent::Written { delta } = event {
            let total = self.written.fetch_add(delta, Ordering::SeqCst) + delta;
            self.events.fetch_add(1, Ordering::SeqCst);
            if self.cancel_after.is_some_and(|limit| total >= limit) {
                self.cancelled.store(true, Ordering::SeqCst);
            }
        }
    }
}

// ------------ Writing Patches ------------

enum Piece {
    Old(u64, u64),
    Fresh(Vec<u8>),
}

struct Spec {
    old: Vec<(&'static str, Vec<u8>)>,
    new: Vec<(&'static str, u64)>,
    pieces: Vec<Piece>,
    wrap: bool,
    packed: bool,
    bad_checksum: Option<usize>,
}

fn pack(out: &mut Vec<u8>, value: u64, high: u8, tag_bits: u32) {
    let mut rest = Vec::new();
    let mut v = value;
    while v >> (7 - tag_bits) != 0 {
        rest.push((v & 0x7f) as u8);
        v >>= 7;
    }
    let high = if tag_bits == 0 { 0 } else { high << (8 - tag_bits) };
    let more = if rest.is_empty() { 0 } else { 1u8 << (7 - tag_bits) };
    out.push(high | v as u8 | more);
    for (i, group) in rest.iter().rev().enumerate() {
        out.push(group | if i + 1 < rest.len() { 0x80 } else { 0 });
    }
}

fn put(out: &mut Vec<u8>, value: u64) {
    pack(out, value, 0, 0);
}

fn compress(bytes: &[u8], packed: bool) -> (Vec<u8>, u64) {
    if !packed {
        return (bytes.to_vec(), 0);
    }
    let out = zstd::stream::encode_all(bytes, 3).unwrap();
    let len = out.len() as u64;
    (out, len)
}

fn fadler(bytes: &[u8]) -> u64 {
    let mut sum = Fadler::new();
    sum.update(bytes);
    sum.value()
}

fn path_list(files: &[&str]) -> (Vec<u8>, Vec<u64>, u64) {
    let mut names = vec![String::new()];
    let mut steps = Vec::new();
    let mut last: Option<u64> = None;
    for file in files {
        if let Some((dir, _)) = file.rsplit_once('/') {
            let dir = format!("{dir}/");
            if !names.contains(&dir) {
                names.push(dir);
            }
        }
        names.push(file.to_string());
        let at = names.len() as u64 - 1;
        steps.push(match last {
            None => at,
            Some(prev) => at - prev - 1,
        });
        last = Some(at);
    }
    let mut bytes = Vec::new();
    for name in &names {
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
    }
    (bytes, steps, names.len() as u64)
}

fn build(spec: &Spec) -> (Vec<u8>, Vec<Vec<u8>>) {
    let old_all: Vec<u8> = spec.old.iter().flat_map(|(_, bytes)| bytes.clone()).collect();
    let old_size = old_all.len() as u64;
    let mut new_all = Vec::new();
    let mut fresh = Vec::new();
    let mut covers = Vec::new();
    let mut gap = 0u64;
    let mut read_end = 0i64;
    for piece in &spec.pieces {
        match piece {
            Piece::Fresh(bytes) => {
                new_all.extend_from_slice(bytes);
                fresh.extend_from_slice(bytes);
                gap += bytes.len() as u64;
            }
            Piece::Old(pos, len) => {
                new_all.extend_from_slice(&old_all[*pos as usize..(*pos + *len) as usize]);
                let mut delta = *pos as i64 - read_end;
                if spec.wrap {
                    delta += if delta < 0 { old_size as i64 } else { -(old_size as i64) };
                }
                pack(&mut covers, delta.unsigned_abs(), u8::from(delta < 0), 1);
                put(&mut covers, gap);
                put(&mut covers, *len);
                gap = 0;
                read_end = (*pos + *len) as i64;
            }
        }
    }
    let new_size: u64 = spec.new.iter().map(|(_, size)| size).sum();
    assert_eq!(new_all.len() as u64, new_size);
    let mut new_files = Vec::new();
    let mut at = 0usize;
    for (_, size) in &spec.new {
        new_files.push(new_all[at..at + *size as usize].to_vec());
        at += *size as usize;
    }

    let old_names: Vec<&str> = spec.old.iter().map(|(name, _)| *name).collect();
    let new_names: Vec<&str> = spec.new.iter().map(|(name, _)| *name).collect();
    let (old_paths, old_steps, old_path_count) = path_list(&old_names);
    let (new_paths, new_steps, new_path_count) = path_list(&new_names);
    let mut head = Vec::new();
    head.extend_from_slice(&old_paths);
    head.extend_from_slice(&new_paths);
    old_steps.iter().for_each(|v| put(&mut head, *v));
    new_steps.iter().for_each(|v| put(&mut head, *v));
    spec.old.iter().for_each(|(_, bytes)| put(&mut head, bytes.len() as u64));
    spec.new.iter().for_each(|(_, size)| put(&mut head, *size));
    for (i, bytes) in new_files.iter().enumerate() {
        let sum = fadler(bytes);
        put(&mut head, if spec.bad_checksum == Some(i) { sum ^ 1 } else { sum });
    }

    let (head_stored, head_packed) = compress(&head, spec.packed);
    let mut out = b"HDIFF19&zstd&fadler64\0".to_vec();
    out.extend_from_slice(&[1, 1]);
    let fields = [
        old_path_count,
        old_paths.len() as u64,
        new_path_count,
        new_paths.len() as u64,
        spec.old.len() as u64,
        old_size,
        spec.new.len() as u64,
        new_size,
        0,
        0,
        0,
        0,
        0,
        0,
        head.len() as u64,
        head_packed,
        8,
    ];
    fields.iter().for_each(|v| put(&mut out, *v));
    out.extend_from_slice(&[0u8; 32]);
    out.extend_from_slice(&head_stored);

    let cover_count = spec.pieces.iter().filter(|p| matches!(p, Piece::Old(..))).count() as u64;
    let (cover_stored, cover_packed) = compress(&covers, spec.packed);
    let mut rle = Vec::new();
    pack(&mut rle, new_size.saturating_sub(1), 0, 2);
    let (data_stored, data_packed) = compress(&fresh, spec.packed);
    out.extend_from_slice(b"HDIFF13&zstd\0");
    let parts = [
        new_size,
        old_size,
        cover_count,
        covers.len() as u64,
        cover_packed,
        rle.len() as u64,
        0,
        0,
        0,
        fresh.len() as u64,
        data_packed,
    ];
    parts.iter().for_each(|v| put(&mut out, *v));
    out.extend_from_slice(&cover_stored);
    out.extend_from_slice(&rle);
    out.extend_from_slice(&data_stored);
    (out, new_files)
}

fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

fn sample_spec() -> Spec {
    Spec {
        old: vec![("Client/Content/a.pak", noise(1, 5000)), ("Client/b.sig", noise(2, 700)), ("c.bin", noise(3, 1300))],
        new: vec![("Client/Content/a.pak", 4100), ("Client/b.sig", 0), ("Client/Saved/d.pak", 3200)],
        pieces: vec![
            Piece::Old(4200, 1500),
            Piece::Fresh(noise(9, 300)),
            Piece::Old(100, 2000),
            Piece::Old(6900, 100),
            Piece::Fresh(noise(10, 500)),
            Piece::Old(5500, 1200),
            Piece::Old(0, 1600),
            Piece::Fresh(noise(11, 100)),
        ],
        wrap: false,
        packed: true,
        bad_checksum: None,
    }
}

struct Case {
    dir: PathBuf,
    patch: PathBuf,
    bases: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
    expected: Vec<Vec<u8>>,
}

fn setup(tag: &str, spec: &Spec) -> Case {
    let dir = scratch_dir(tag);
    let (bytes, expected) = build(spec);
    let patch = dir.join("group.krpdiff");
    std::fs::write(&patch, bytes).unwrap();
    let mut bases = Vec::new();
    for (name, bytes) in &spec.old {
        let path = dir.join("old").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        bases.push(path);
    }
    let outputs = spec.new.iter().map(|(name, _)| dir.join("new").join(format!("{name}.peebify-new"))).collect();
    Case { dir, patch, bases, outputs, expected }
}

fn assert_no_outputs(case: &Case) {
    for path in &case.outputs {
        assert!(!path.exists(), "{} was left behind", path.display());
    }
}

// ------------ Synthetic Patches ------------

#[test]
fn applies_a_multi_file_patch() {
    let spec = sample_spec();
    let case = setup("krdiff-multi", &spec);
    let info = inspect(&case.patch).unwrap();
    let old: Vec<_> = info.old.iter().map(|f| (f.path.as_str(), f.size)).collect();
    let new: Vec<_> = info.new.iter().map(|f| (f.path.as_str(), f.size)).collect();
    assert_eq!(old, vec![("Client/Content/a.pak", 5000), ("Client/b.sig", 700), ("c.bin", 1300)]);
    assert_eq!(new, vec![("Client/Content/a.pak", 4100), ("Client/b.sig", 0), ("Client/Saved/d.pak", 3200)]);
    assert!(info.new_dirs.contains(&"Client/Saved/".to_string()));
    assert_eq!((info.old_size, info.new_size, info.covers), (7000, 7300, 5));

    let hooks = Hooks::default();
    let applied = apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap();
    assert_eq!(applied.bytes, 7300);
    assert_eq!(hooks.written.load(Ordering::SeqCst), 7300);
    for ((path, want), got) in case.outputs.iter().zip(&case.expected).zip(&applied.outputs) {
        assert_eq!(&std::fs::read(path).unwrap(), want);
        assert_eq!(got.md5, md5_hex(want));
        assert_eq!(got.size, want.len() as u64);
    }
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn applies_stored_sections_and_wrapping_copies() {
    for (wrap, packed) in [(true, true), (true, false), (false, false)] {
        let spec = Spec { wrap, packed, ..sample_spec() };
        let case = setup("krdiff-wrap", &spec);
        let applied = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap();
        for (path, want) in case.outputs.iter().zip(&case.expected) {
            assert_eq!(&std::fs::read(path).unwrap(), want, "wrap {wrap} packed {packed}");
        }
        assert_eq!(applied.outputs.len(), 3);
        let _ = std::fs::remove_dir_all(&case.dir);
    }
}

#[test]
fn refuses_a_base_of_the_wrong_size() {
    let case = setup("krdiff-base", &sample_spec());
    std::fs::write(&case.bases[1], noise(2, 701)).unwrap();
    let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::BaseSize { index: 1, expected: 700, actual: 701, .. }), "{err}");
    assert_no_outputs(&case);
    let err = apply(&case.patch, &case.bases[..2], &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::FileCount { side: "old", declared: 3, given: 2 }), "{err}");
    let mut outputs = case.outputs.clone();
    outputs[2] = case.bases[0].clone();
    let err = apply(&case.patch, &case.bases, &outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::OutputIsBase(_)), "{err}");
    assert_eq!(std::fs::read(&case.bases[0]).unwrap(), noise(1, 5000));
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn a_wrong_checksum_fails_and_cleans_up() {
    let spec = Spec { bad_checksum: Some(2), ..sample_spec() };
    let case = setup("krdiff-sum", &spec);
    let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::Checksum { index: 2, .. }), "{err}");
    assert_no_outputs(&case);
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn damaged_new_data_is_caught() {
    let spec = Spec { packed: false, ..sample_spec() };
    let case = setup("krdiff-flip", &spec);
    let mut bytes = std::fs::read(&case.patch).unwrap();
    let last = bytes.len() - 50;
    bytes[last] ^= 0x40;
    std::fs::write(&case.patch, bytes).unwrap();
    let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::Checksum { index: 2, .. }), "{err}");
    assert_no_outputs(&case);
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn a_truncated_patch_is_refused() {
    let case = setup("krdiff-cut", &sample_spec());
    let bytes = std::fs::read(&case.patch).unwrap();
    std::fs::write(&case.patch, &bytes[..bytes.len() - 20]).unwrap();
    let err = inspect(&case.patch).unwrap_err();
    assert!(matches!(err, KrDiffError::Corrupt(_)), "{err}");
    std::fs::write(&case.patch, &bytes[..40]).unwrap();
    assert!(matches!(inspect(&case.patch).unwrap_err(), KrDiffError::Corrupt(_)));
    let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::Corrupt(_)), "{err}");
    assert_no_outputs(&case);
    std::fs::write(&case.patch, b"PK\x03\x04 not a patch at all").unwrap();
    assert!(matches!(inspect(&case.patch).unwrap_err(), KrDiffError::BadMagic(_)));
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn cancelling_stops_and_cleans_up() {
    let old = noise(5, 3 << 20);
    let spec = Spec {
        old: vec![("big.pak", old)],
        new: vec![("big.pak", (3 << 20) + 1000), ("big.sig", 24)],
        pieces: vec![Piece::Old(0, 3 << 20), Piece::Fresh(noise(6, 1024))],
        wrap: false,
        packed: true,
        bad_checksum: None,
    };
    let case = setup("krdiff-cancel", &spec);
    let hooks = Hooks { cancel_after: Some(1 << 20), ..Hooks::default() };
    let err = apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap_err();
    assert!(matches!(err, KrDiffError::Cancelled), "{err}");
    assert_eq!(hooks.written.load(Ordering::SeqCst), 1 << 20);
    assert_no_outputs(&case);
    let hooks = Hooks::default();
    apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap();
    assert!(hooks.events.load(Ordering::SeqCst) >= 4);
    let _ = std::fs::remove_dir_all(&case.dir);
}

#[test]
fn byte_level_diffs_are_unsupported() {
    let case = setup("krdiff-rle", &sample_spec());
    let mut bytes = std::fs::read(&case.patch).unwrap();
    let body = bytes.windows(13).position(|w| w == b"HDIFF13&zstd\0").unwrap();
    let mut fields = &bytes[body + 13..];
    let values: Vec<u64> = (0..11).map(|_| varint(&mut fields).unwrap()).collect();
    let rle_at = bytes.len() - fields.len() + values[4] as usize;
    bytes[rle_at] |= 0x80;
    std::fs::write(&case.patch, bytes).unwrap();
    let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
    assert!(matches!(err, KrDiffError::Unsupported(_)), "{err}");
    assert_no_outputs(&case);
    let _ = std::fs::remove_dir_all(&case.dir);
}

// ------------ Real Samples ------------

fn samples() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../_agent-work/p7/samples/kuro");
    dir.join("t_g3.krpdiff").is_file().then_some(dir)
}

#[test]
fn applies_the_real_wuthering_waves_sample() {
    let Some(dir) = samples() else {
        eprintln!("skipped: the Kuro samples are not on disk");
        return;
    };
    let patch = dir.join("t_g3.krpdiff");
    let info = inspect(&patch).unwrap();
    assert_eq!(info.old.len(), 1);
    assert_eq!(info.new.len(), 1);
    let base = dir.join("t_old").join(&info.old[0].path);
    let target = dir.join("t_new").join(&info.new[0].path);
    if !base.is_file() || !target.is_file() {
        eprintln!("skipped: the old or new sample file is missing");
        return;
    }
    let out_dir = scratch_dir("krdiff-real");
    let output = out_dir.join("out.pak");
    let hooks = Hooks::default();
    let started = Instant::now();
    let applied = apply(&patch, &[base], std::slice::from_ref(&output), &hooks).unwrap();
    let secs = started.elapsed().as_secs_f64();
    eprintln!(
        "krdiff: {} bytes in {secs:.3} s ({:.0} MB/s), {} covers",
        applied.bytes,
        applied.bytes as f64 / secs / 1e6,
        info.covers
    );
    assert_eq!(applied.outputs[0].size, 107_258_735);
    assert!(applied.outputs[0].md5.starts_with("3a73cb09"), "{}", applied.outputs[0].md5);
    let want = crate::fsx::md5_file(&target, &mut || false, &mut |_| {}).unwrap();
    assert_eq!(applied.outputs[0].md5, want);
    assert_eq!(hooks.written.load(Ordering::SeqCst), 107_258_735);
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn inspects_the_other_samples() {
    let Some(dir) = samples() else {
        eprintln!("skipped: the Kuro samples are not on disk");
        return;
    };
    for name in ["g0.krpdiff", "gcm.krpdiff"] {
        let path = dir.join("indexes").join(name);
        if !path.is_file() {
            continue;
        }
        let info = inspect(&path).unwrap();
        assert!(!info.old.is_empty() && !info.new.is_empty(), "{name}");
        assert_eq!(info.old.iter().map(|f| f.size).sum::<u64>(), info.old_size);
        assert_eq!(info.new.iter().map(|f| f.size).sum::<u64>(), info.new_size);
        eprintln!(
            "{name}: {} old -> {} new, {} covers, first {:?} {} -> {:?} {}",
            info.old.len(),
            info.new.len(),
            info.covers,
            info.old[0].path,
            info.old[0].size,
            info.new[0].path,
            info.new[0].size
        );
    }
}
