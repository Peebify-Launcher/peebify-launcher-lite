// ------------ Shared Shader Uploads Tests ------------
// What goes up and in what order: blobs before the items that use them, clean sessions of the installed version,
// input layouts, AMD and Intel sessions, and what the server will hold.

use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
use peebify_helpers::shaders::pack::{Record, SESSION_LAYERS};
use crate::backend::shaders::cloud::tests::{container, key_of, temp};
use crate::backend::shaders::download::OLD_SENT_FILE;
use crate::backend::shaders::download::tests::{compute, scanned};
use crate::backend::shaders::index::tests::listed;
use crate::backend::shaders::library::LIBRARY_FILE;
use super::*;

const BEFORE: Takes = Takes { file_refs: false, states: false, layouts: false };
const NOW: Takes = Takes { file_refs: true, states: true, layouts: true };

fn keys_of(
    path: &Path,
    index: &[Listed],
    label: &str,
    takes: Takes,
    stored: impl Fn(&Key) -> bool,
    in_library: impl Fn(&Key) -> bool,
) -> Vec<Key> {
    unsent(path, index, label, takes, &Refused::default(), stored, in_library).iter().map(Local::key).collect()
}

fn sent(body: &[u8]) -> Vec<Key> {
    let mut at = 0;
    std::iter::from_fn(|| {
        let len = record_len(&body[at..]).ok()?;
        at += len;
        Some(decode_entry(&body[at - len..at]).unwrap().key)
    })
    .collect()
}

#[test]
fn only_recordings_nobody_shared_and_shared_pack_lacks_go_up_blobs_first() {
    let dir = temp("upload");
    let (a, b, c, e, f) = (container(8), container(9), container(10), container(11), container(12));
    let (ka, kb, kc, ke, kf) = (key_of(&a), key_of(&b), key_of(&c), key_of(&e), key_of(&f));
    let ready = compute(ka, kc);
    let lacking = compute(ka, [9; 20]);
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", 0));
    recording.extend(pack::encode(&ready));
    for (key, bytes) in [(ka, &a), (kb, &b), (ke, &e), (kf, &f)] {
        recording.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    recording.extend(pack::encode(&lacking));
    recording.extend(pack::encode(&Record::Blob { key: ka, bytes: &a }));
    std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
    let mut library = pack::header();
    library.extend(pack::encode(&Record::Blob { key: ke, bytes: &e }));
    std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
    std::fs::write(dir.join(OLD_SENT_FILE), kb).unwrap();
    let index = [listed(1, kc, 0, 1, 0, 1, 1), listed(2, kf, 0, 1, 1, 1, 1)];

    let sink = scanned(&dir);
    let path = dir.join(RECORDING_FILE);
    let list = unsent(&path, &index, "1.0", NOW, &Refused::default(), |key| sink.stored(key), |key| sink.in_library(key));
    let keys: Vec<Key> = list.iter().map(Local::key).collect();
    assert_eq!(
        keys,
        vec![ka, kb, key_of(&pack::encode(&ready))],
        "not what the index lists or the files hold; what was sent before but the server lost goes up again"
    );
    let other = keys_of(&path, &index, "1.1", NOW, |key| sink.stored(key), |key| sink.in_library(key));
    assert!(other.is_empty(), "recorded under another version");

    let (body, next) = build_batch(&path, &list, 0, &mut HashSet::new());
    assert_eq!(next, 3);
    let first = record_len(&body).unwrap();
    assert_eq!(decode_entry(&body[..first]).unwrap().raw, a);
    let second = first + record_len(&body[first..]).unwrap();
    assert_eq!(decode_entry(&body[first..second]).unwrap().raw, b);
    let item = decode_entry(&body[second..]).unwrap();
    assert_eq!((item.kind, item.raw), (KIND_ITEM, pack::encode(&ready)), "an item is read back from where it sits");
    let kinds = vec![(KIND_BLOB, ka), (KIND_BLOB, kb), (KIND_ITEM, key_of(&pack::encode(&ready)))];
    assert_eq!(batch_keys(&body), kinds);
    let refused = Uploaded { refused: true, ..Uploaded::default() };
    assert_eq!(turned_away(&kinds, &refused), vec![ka, kb], "a refused batch: its shaders are out for this pass");
    let named = Uploaded { rejected_keys: vec![ka, kinds[2].1], ..Uploaded::default() };
    assert_eq!(turned_away(&kinds, &named), vec![ka], "only the shaders the answer named");
    let mut failed: HashSet<Key> = turned_away(&kinds, &named).into_iter().collect();
    let (body, _) = build_batch(&path, &list, 0, &mut failed);
    assert!(batch_keys(&body).iter().all(|(_, key)| *key != kinds[2].1), "the item naming it stays");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_ray_tracing_state_object_and_its_library_go_up_only_once_peebify_net_takes_that_kind() {
    let dir = temp("upload-state");
    let (a, b, root) = (container(30), container(31), container(32));
    let (ka, kb, kr) = (key_of(&a), key_of(&b), key_of(&root));
    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::GlobalRoot(kr), Subobject::Library { dxil: kb, exports: Vec::new() }],
    }));
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", 0));
    for (key, bytes) in [(ka, &a), (kb, &b), (kr, &root)] {
        recording.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    recording.extend(pack::encode(&object));
    recording.extend(pack::encode(&compute(ka, ka)));
    let path = dir.join(RECORDING_FILE);
    std::fs::write(&path, &recording).unwrap();
    let (local, held) = read_local(&path, BEFORE);
    let items: Vec<Key> = local.iter().filter(|local| matches!(local, Local::Item { .. })).map(Local::key).collect();
    assert_eq!(items, vec![key_of(&pack::encode(&compute(ka, ka)))]);
    assert_eq!(held, HashSet::from([kr, kb]));
    let shared = key_of(&pack::encode(&compute(ka, ka)));
    let before = keys_of(&path, &[], "1.0", BEFORE, |_| false, |_| false);
    assert_eq!(before, vec![ka, shared], "the root signature and DXIL library only the state object names stay");

    let (local, held) = read_local(&path, NOW);
    let Some(Local::Item { refs, roots, .. }) = local.iter().find(|l| l.key() == key_of(&pack::encode(&object))) else {
        panic!("the state object is an item once the server takes it");
    };
    assert_eq!((refs.clone(), roots.clone(), held.is_empty()), (vec![kr, kb], vec![kr], true));
    let now = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
    assert_eq!(now, vec![ka, kb, kr, key_of(&pack::encode(&object)), shared], "with the blobs it names");
    let (body, _) = build_batch(&path, &unsent(&path, &[], "1.0", NOW, &Refused::default(), |_| false, |_| false), 0, &mut HashSet::new());
    assert_eq!(sent(&body), now, "a state object checks out the way the server checks it");

    let shared_too = compute(ka, kb);
    let mut both = std::fs::read(&path).unwrap();
    both.extend(pack::encode(&shared_too));
    std::fs::write(&path, &both).unwrap();
    assert!(keys_of(&path, &[], "1.0", BEFORE, |_| false, |_| false).contains(&kb), "a blob a shared item also names goes up");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_entry_carries_the_session_mark_before_it() {
    let dir = temp("upload-marks");
    let (a, b, c) = (container(20), container(21), container(22));
    let mut recording = pack::header();
    recording.extend(pack::encode(&Record::Blob { key: key_of(&a), bytes: &a }));
    recording.extend(pack::session_record("1.0", 0));
    recording.extend(pack::encode(&Record::Blob { key: key_of(&b), bytes: &b }));
    recording.extend(pack::encode(&compute(key_of(&b), key_of(&b))));
    recording.extend(pack::session_record("1.1", SESSION_LAYERS));
    recording.extend(pack::encode(&Record::Blob { key: key_of(&c), bytes: &c }));
    std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();

    let (local, _) = read_local(&dir.join(RECORDING_FILE), NOW);
    let marks: Vec<Option<Session>> = local.iter().map(|l| l.session().cloned()).collect();
    let first = Some(Session { label: "1.0".into(), flags: 0 });
    let second = Some(Session { label: "1.1".into(), flags: SESSION_LAYERS });
    assert_eq!(marks, vec![None, first.clone(), first, second]);
    let _ = std::fs::remove_dir_all(&dir);
}

fn item(n: u8, refs: Vec<Key>, roots: Vec<Key>, session: Option<Arc<Session>>) -> Local {
    Local::Item { kind: KIND_ITEM, key: [n; 20], at: 0, len: 0, refs, roots, session }
}

#[test]
fn only_clean_sessions_of_the_installed_version_go_up_with_the_older_blobs_their_items_name() {
    let mark = |label: &str, flags| Some(Arc::new(Session { label: label.into(), flags }));
    let blob = |n: u8, session| Local::Blob { key: [n; 20], at: 0, len: 1, session };
    let local = vec![
        blob(1, None),
        blob(2, mark("1.0", 0)),
        blob(3, mark("1.0", 0)),
        blob(4, mark("1.0", SESSION_LAYERS)),
        blob(5, mark("1.1", 0)),
        item(10, vec![[2; 20], [5; 20]], Vec::new(), mark("1.1", 0)),
        item(11, vec![[1; 20]], Vec::new(), mark("1.1", 0)),
        item(12, vec![[4; 20]], Vec::new(), mark("1.1", 0)),
        item(13, vec![[2; 20]], Vec::new(), mark("1.0", 0)),
        item(14, vec![[5; 20]], Vec::new(), mark("1.1", SESSION_LAYERS)),
        item(15, vec![[6; 20]], Vec::new(), mark("1.1", 0)),
    ];
    let listed = HashSet::from([[6u8; 20]]);
    let none = HashSet::new();
    let chosen = choose_unsent(local, &none, |_| false, |_| false, &listed, "1.1", true);
    let keys: Vec<u8> = chosen.iter().map(|l| l.key()[0]).collect();
    assert_eq!(
        keys,
        vec![2, 5, 10, 15],
        "an older clean blob only because a current item names it; nothing from before a mark, a flagged \
             session or another version, and an item may name what the index already lists"
    );
}

#[test]
fn an_input_layout_goes_once_its_vertex_shader_is_listed_or_goes_with_it_even_from_an_amd_session() {
    let mark = |label: &str, flags| Some(Arc::new(Session { label: label.into(), flags }));
    let laid = |n: u8, vs: u8, session| Local::Item {
        kind: KIND_LAYOUT,
        key: [n; 20],
        at: 0,
        len: 0,
        refs: vec![[vs; 20]],
        roots: Vec::new(),
        session,
    };
    let local = vec![
        Local::Blob { key: [1; 20], at: 0, len: 10, session: mark("1.1", 0) },
        Local::Blob { key: [2; 20], at: 0, len: 10, session: mark("1.1", SESSION_OTHER_GPU) },
        laid(10, 1, mark("1.1", 0)),
        laid(11, 2, mark("1.1", 0)),
        laid(12, 3, mark("1.1", 0)),
        laid(13, 4, mark("1.1", 0)),
        laid(14, 3, mark("1.1", SESSION_OTHER_GPU)),
        laid(15, 3, mark("1.0", 0)),
        laid(16, 3, mark("1.1", SESSION_LAYERS)),
        laid(17, 3, mark("1.1", SESSION_OTHER_GPU | SESSION_LAYERS)),
        laid(18, 3, mark("1.0", SESSION_OTHER_GPU)),
    ];
    let none = HashSet::new();
    let in_files = |key: &Key| *key == [4; 20];
    let listed = HashSet::from([[3u8; 20]]);
    let chosen = choose_unsent(local, &none, |_| false, in_files, &listed, "1.1", true);
    let keys: Vec<u8> = chosen.iter().map(|l| l.key()[0]).collect();
    assert_eq!(
        keys,
        vec![1, 10, 12, 14],
        "its shader goes first or is listed; an AMD session shares its layouts but not its shaders, a layout never \
             names the game's files, and nothing from a modded session or another version"
    );
}

#[test]
fn an_amd_session_shares_its_input_layouts_but_never_its_pipelines_or_shaders() {
    use crate::backend::shaders::download::tests::layout;
    let dir = temp("upload-amd");
    let (vs, own) = (container(24), container(25));
    let (kv, ko) = (key_of(&vs), key_of(&own));
    let laid = pack::encode(&layout(kv));
    let recording = |flags| {
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", flags));
        for (key, bytes) in [(kv, &vs), (ko, &own)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        recording.extend(pack::encode(&compute(kv, kv)));
        recording.extend(pack::encode(&compute(ko, ko)));
        recording.extend(&laid);
        recording.extend(pack::encode(&layout(ko)));
        recording
    };
    let path = dir.join(RECORDING_FILE);
    let index = [listed(1, kv, 0, 1, 0, 10, vs.len() as u32)];
    std::fs::write(&path, recording(SESSION_OTHER_GPU)).unwrap();
    let list = unsent(&path, &index, "1.0", NOW, &Refused::default(), |_| false, |_| false);
    let keys: Vec<Key> = list.iter().map(Local::key).collect();
    assert_eq!(keys, vec![key_of(&laid)], "the layout of a shader the index lists");
    let (body, _) = build_batch(&path, &list, 0, &mut HashSet::new());
    assert_eq!(batch_keys(&body), vec![(KIND_LAYOUT, key_of(&laid))]);
    let unlisted = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
    assert!(unlisted.is_empty(), "its own shaders never go, so neither does a layout that would need them");
    std::fs::write(&path, recording(SESSION_OTHER_GPU | SESSION_LAYERS)).unwrap();
    assert!(keys_of(&path, &index, "1.0", NOW, |_| false, |_| false).is_empty(), "nor anything recorded with mods");
    std::fs::write(&path, recording(0)).unwrap();
    let clean = keys_of(&path, &index, "1.0", NOW, |_| false, |_| false);
    assert_eq!(clean.len(), 5, "an NVIDIA session of the same recording shares its shader and pipelines too");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_intel_session_saves_no_input_layouts_so_nothing_it_records_goes_up() {
    let dir = temp("upload-intel");
    let shader = container(26);
    let key = key_of(&shader);
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", SESSION_OTHER_GPU));
    recording.extend(pack::encode(&Record::Blob { key, bytes: &shader }));
    recording.extend(pack::encode(&compute(key, key)));
    let path = dir.join(RECORDING_FILE);
    std::fs::write(&path, &recording).unwrap();
    let index = [listed(1, key, 0, 1, 0, 10, shader.len() as u32)];
    assert!(keys_of(&path, &index, "1.0", NOW, |_| false, |_| false).is_empty(), "not even what the index lists");
    assert!(keys_of(&path, &[], "1.0", NOW, |_| false, |_| false).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn input_layouts_are_read_from_the_recording_only_once_the_server_takes_them() {
    use crate::backend::shaders::download::tests::layout;
    let dir = temp("upload-layouts");
    let vs = container(23);
    let raw = pack::encode(&layout(key_of(&vs)));
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", 0));
    recording.extend(pack::encode(&Record::Blob { key: key_of(&vs), bytes: &vs }));
    recording.extend(&raw);
    let path = dir.join(RECORDING_FILE);
    std::fs::write(&path, &recording).unwrap();
    let (before, _) = read_local(&path, Takes { layouts: false, ..NOW });
    assert!(before.iter().all(|l| l.kind() == KIND_BLOB), "an older server never gets a layout");
    let listed = [listed(1, key_of(&vs), 0, 1, 0, 10, vs.len() as u32)];
    assert_eq!(keys_of(&path, &listed, "1.0", NOW, |_| false, |_| false), vec![key_of(&raw)]);
    let list = unsent(&path, &listed, "1.0", NOW, &Refused::default(), |_| false, |_| false);
    let (body, _) = build_batch(&path, &list, 0, &mut HashSet::new());
    assert_eq!(batch_keys(&body), vec![(KIND_LAYOUT, key_of(&raw))], "checked the way the server checks it");
    let with = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
    assert_eq!(with, vec![key_of(&vs), key_of(&raw)], "its shader goes first when the index doesn't list it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_item_goes_only_with_blobs_the_server_will_hold() {
    let current = Some(Arc::new(Session { label: "1.1".into(), flags: 0 }));
    let blob = |n: u8, len| Local::Blob { key: [n; 20], at: 0, len, session: current.clone() };
    let local = vec![
        blob(1, 10),
        blob(2, 10),
        blob(3, MAX_BLOB_BYTES + 1),
        item(10, vec![[1; 20], [2; 20]], Vec::new(), current.clone()),
        item(11, vec![[1; 20]], Vec::new(), current.clone()),
        item(12, vec![[3; 20]], Vec::new(), current.clone()),
    ];
    let none = HashSet::new();
    let in_library = |key: &Key| *key == [2; 20];
    let keys = |listed: &HashSet<Key>| -> Vec<u8> {
        let chosen = choose_unsent(local.clone(), &none, in_library, |_| false, listed, "1.1", false);
        chosen.iter().map(|l| l.key()[0]).collect()
    };
    assert_eq!(keys(&none), vec![1, 11], "not with a blob shared.pack or the game's files hold, nor one too large");
    assert_eq!(keys(&HashSet::from([[2u8; 20]])), vec![1, 10, 11], "unless the index already lists it");
}

#[test]
fn a_pipeline_naming_game_file_shaders_goes_by_key_once_peebify_net_takes_that_but_never_without_its_root() {
    let current = Some(Arc::new(Session { label: "1.1".into(), flags: 0 }));
    let blob = |n: u8| Local::Blob { key: [n; 20], at: 0, len: 10, session: current.clone() };
    let (root, from_files, root_in_files) = ([1u8; 20], [2u8; 20], [3u8; 20]);
    let local = vec![
        blob(1),
        item(10, vec![root, from_files], vec![root], current.clone()),
        item(11, vec![from_files], Vec::new(), current.clone()),
        item(12, vec![root_in_files, from_files], vec![root_in_files], current.clone()),
    ];
    let library = |key: &Key| *key == from_files || *key == root_in_files;
    let stored = |key: &Key| library(key);
    let none = HashSet::new();
    let keys = |file_refs: bool| -> Vec<u8> {
        let chosen = choose_unsent(local.clone(), &none, stored, library, &none, "1.1", file_refs);
        chosen.iter().map(|l| l.key()[0]).collect()
    };
    assert_eq!(keys(false), vec![1], "a server that wants every shader's bytes gets none of these items");
    assert_eq!(keys(true), vec![1, 10, 11], "the shaders by key and the root signature as bytes");
    let bytes: Vec<Key> = choose_unsent(local.clone(), &none, stored, library, &none, "1.1", true)
        .iter()
        .filter(|l| matches!(l, Local::Blob { .. }))
        .map(Local::key)
        .collect();
    assert_eq!(bytes, vec![root], "the game's own files are never sent");
}

fn padded(size: usize) -> Vec<u8> {
    let mut body = b"SHEX".to_vec();
    body.extend((4 + size as u32).to_le_bytes());
    body.extend([0x50, 0, 1, 0]);
    body.extend(vec![0u8; size]);
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    for v in [1u32, 36 + body.len() as u32, 1, 36] {
        out.extend(v.to_le_bytes());
    }
    out.extend(body);
    out
}

#[test]
fn a_blob_that_cant_be_read_back_or_checked_stays_with_every_item_that_names_it() {
    let dir = temp("upload-closure");
    let (a, b, packed) = (container(40), container(41), padded(200_000));
    let (ka, kb, kp) = (key_of(&a), key_of(&b), key_of(&packed));
    let (uses_a, uses_b, uses_packed) = (compute(ka, ka), compute(kb, kb), compute(kp, kp));
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", 0));
    for (key, bytes) in [(ka, &a), (kb, &b), (kp, &packed)] {
        recording.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    for item in [&uses_a, &uses_b, &uses_packed] {
        recording.extend(pack::encode(item));
    }
    let path = dir.join(RECORDING_FILE);
    std::fs::write(&path, &recording).unwrap();
    let list = unsent(&path, &[], "1.0", NOW, &Refused::default(), |_| false, |_| false);
    let keys: Vec<Key> = list.iter().map(Local::key).collect();
    let item_keys = [&uses_a, &uses_b, &uses_packed].map(|item| key_of(&pack::encode(item)));
    assert_eq!(keys, [vec![ka, kb, kp], item_keys.to_vec()].concat());

    let Local::Blob { at, .. } = list[0] else { panic!("blob a comes first") };
    recording[at as usize + 40] ^= 0xff;
    std::fs::write(&path, &recording).unwrap();
    let mut failed = HashSet::new();
    let (body, next) = build_batch(&path, &list[..3], 0, &mut failed);
    assert_eq!((sent(&body), next), (vec![kb], 3), "a changed blob and one packed tighter than the server takes");
    assert_eq!(failed, HashSet::from([ka, kp]));
    let (body, next) = build_batch(&path, &list, 3, &mut failed);
    assert_eq!((sent(&body), next), (vec![item_keys[1]], 6), "a later batch leaves out the items that name them");
    let (body, _) = build_batch(&path, &list, 3, &mut HashSet::new());
    assert_eq!(sent(&body), item_keys.to_vec(), "the items themselves read back fine");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_peebify_net_refused_stays_for_a_week_kept_compactly_with_the_oldest_dropped_past_the_cap() {
    let dir = temp("upload-refused");
    let day = 24 * 60 * 60 * 1000;
    let mut refused = Refused::load(&dir, 0);
    assert!(!refused.changed && refused.keys.is_empty());
    refused.save(&dir).unwrap();
    assert!(!dir.join(REFUSED_FILE).exists(), "nothing changed, nothing written");
    refused.add([[1u8; 20], [2u8; 20]], 10 * day);
    refused.add([[3u8; 20]], 12 * day);
    refused.save(&dir).unwrap();
    assert_eq!(std::fs::metadata(dir.join(REFUSED_FILE)).unwrap().len(), 3 * REFUSED_ENTRY as u64);

    let read = Refused::load(&dir, 16 * day);
    assert!(read.holds(&[1; 20]) && read.holds(&[3; 20]) && !read.changed);
    let read = Refused::load(&dir, 17 * day + 1);
    assert!(!read.holds(&[1; 20]) && !read.holds(&[2; 20]) && read.holds(&[3; 20]), "a week later it may go again");
    assert!(read.changed);
    read.save(&dir).unwrap();
    assert_eq!(std::fs::metadata(dir.join(REFUSED_FILE)).unwrap().len(), REFUSED_ENTRY as u64);
    Refused::load(&dir, 30 * day).save(&dir).unwrap();
    assert!(!dir.join(REFUSED_FILE).exists(), "an empty list leaves no file");

    let mut full = Refused::default();
    full.add((0..MAX_REFUSED as u32).map(|n| {
        let mut key = [0u8; 20];
        key[..4].copy_from_slice(&n.to_le_bytes());
        key
    }), day);
    full.add([[9u8; 20]], 2 * day);
    assert_eq!(full.keys.len(), MAX_REFUSED);
    assert!(full.holds(&[9; 20]) && !full.holds(&[0; 20]), "the oldest goes first");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_entry_is_left_out_and_so_are_the_items_that_need_it() {
    let dir = temp("upload-refused-skip");
    let (a, b) = (container(50), container(51));
    let (ka, kb) = (key_of(&a), key_of(&b));
    let (uses_a, uses_b) = (compute(ka, ka), compute(kb, kb));
    let mut recording = pack::header();
    recording.extend(pack::session_record("1.0", 0));
    for (key, bytes) in [(ka, &a), (kb, &b)] {
        recording.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    recording.extend(pack::encode(&uses_a));
    recording.extend(pack::encode(&uses_b));
    let path = dir.join(RECORDING_FILE);
    std::fs::write(&path, &recording).unwrap();
    let mut refused = Refused::default();
    refused.add([ka, key_of(&pack::encode(&uses_b))], 0);
    let list = unsent(&path, &[], "1.0", NOW, &refused, |_| false, |_| false);
    assert_eq!(list.iter().map(Local::key).collect::<Vec<_>>(), vec![kb]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_upload_answer_is_read_with_and_without_the_keys_it_refused() {
    let plain = reply_of(br#"{"accepted":2,"duplicates":1,"rejected":0,"revision":9}"#).unwrap();
    assert_eq!((plain.accepted, plain.duplicates, plain.rejected, plain.rejected_keys.len()), (2, 1, 0, 0));
    let key = [0xab; 20];
    let text = format!(r#"{{"accepted":0,"rejected":2,"rejectedKeys":["{}","not a key"]}}"#, hex::encode(key));
    let named = reply_of(text.as_bytes()).unwrap();
    assert_eq!((named.rejected, named.rejected_keys), (2, vec![key]));
    assert!(matches!(reply_of(b"not json"), Err(Failure::Error(_))));
}

#[test]
fn sending_stops_once_sharing_is_off_or_a_game_runs() {
    assert!(keep_sending(0, 3, false, true));
    assert!(!keep_sending(0, 3, false, false), "sharing was turned off");
    assert!(!keep_sending(1, 3, true, true), "a game started");
    assert!(!keep_sending(3, 3, false, true), "everything went");
    assert_eq!(Takes::of(0), BEFORE);
    assert_eq!(Takes::of(FLAG_FILE_REFS | FLAG_STATE_OBJECTS | FLAG_LAYOUTS), NOW);
    assert!(!Takes::of(FLAG_FILE_REFS | FLAG_STATE_OBJECTS).layouts, "a server that names no layouts takes none");
    assert_eq!(in_words(Some("full")), " (\"full\")");
}

#[test]
fn an_upload_with_nothing_to_send_says_why_once_until_the_reason_changes() {
    let blob = |b: u8| Local::Blob { key: [b; 20], at: 0, len: 4, session: None };
    assert_eq!(why_unsent(&[], false, |_| false), "recording is off for this game");
    assert_eq!(why_unsent(&[], true, |_| false), "nothing is recorded yet");
    let recorded = [blob(1), blob(2)];
    assert_eq!(why_unsent(&recorded, true, |_| true), "all of it is already on peebify.net");
    assert!(why_unsent(&recorded, true, |key| key[0] == 1).starts_with("none of it qualifies"));
    let mut told = HashMap::new();
    assert_eq!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")), Some("nothing is recorded yet"));
    assert_eq!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")), None, "not on every pass");
    assert_eq!(newly_unsent(&mut told, "zzz", Some("nothing is recorded yet")), Some("nothing is recorded yet"));
    assert_eq!(newly_unsent(&mut told, "bd2", None), None, "something was sent");
    assert!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")).is_some(), "so it is said again");
}
