// ------------ Shared Shader Downloads Tests ------------
// Which entries come down and in what order, the per-game room and the pipelines' quarter of it, input layouts,
// walking shared.pack again only when it changed, and trimming what the index no longer lists.

use peebify_helpers::shaders::d3d12::{ComputePso, InputElement};
use peebify_helpers::shaders::pack::Layout11;
use crate::backend::shaders::cloud::tests::{container, key_of, temp};
use crate::backend::shaders::cloud::{encode_entry, game_json, gzip, wire, Entry, HEAD, MAX_BODY_BYTES};
use crate::backend::shaders::index::tests::{entry_bytes, listed, page_bytes, page_in};
use crate::backend::shaders::index::{parse_page, FLAG_FILE_REFS, FLAG_STATE_OBJECTS, INDEX_ENTRY, PACK_OVERHEAD};
use crate::backend::shaders::upload::{REFUSED_FILE, REFUSED_FOR_MS};
use super::*;
use super::trim::{needs_compaction, rewrite};

fn listed_item(n: u32, key: Key, version: u16, raw: u32) -> Listed {
    Listed { kind: KIND_ITEM, ..listed(n, key, version, 1, n * 100, 10, raw) }
}

pub(crate) fn compute(root: Key, shader: Key) -> Record<'static> {
    Record::Compute12(ComputePso { root_signature: root, shader, node_mask: 0, flags: 0 })
}

pub(crate) fn layout(vs: Key) -> Record<'static> {
    let element = InputElement { name: "POSITION".into(), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 };
    Record::Layout11(Box::new(Layout11 { vs, input: vec![element] }))
}

pub(crate) fn scanned(dir: &Path) -> Sink {
    let mut sink = Sink::new(dir, None);
    sink.scan_packs();
    sink
}

fn shared_pack(dir: &Path, blobs: &[&[u8]], tail: &[u8]) -> Vec<u8> {
    let mut shared = pack::header();
    for bytes in blobs {
        shared.extend(pack::encode(&Record::Blob { key: key_of(bytes), bytes }));
    }
    shared.extend(tail);
    std::fs::write(dir.join(SHARED_FILE), &shared).unwrap();
    shared
}

#[test]
fn missing_entries_are_chosen_own_version_first_then_newest_within_the_room() {
    let index = [
        listed(1, [1; 20], 1, 1, 0, 10, 100),
        listed(2, [2; 20], 2, 1, 10, 10, 100),
        listed(3, [3; 20], 3, 1, 20, 10, 100),
        listed(4, [4; 20], 2, 1, 30, 10, 100),
        listed(5, [5; 20], 0, 1, 40, 10, 100),
        listed_item(6, [6; 20], 2, 10),
    ];
    let known = HashSet::from([[4; 20]]);
    let order = |own, room| choose(&index, KIND_BLOB, |k| known.contains(k), own, room).iter().map(|e| e.n).collect::<Vec<_>>();
    assert_eq!(order(Some(2), u64::MAX), vec![2, 3, 1, 5], "own version, then newer before older");
    assert_eq!(order(None, u64::MAX), vec![3, 2, 1, 5]);
    assert_eq!(order(Some(2), 2 * (100 + PACK_OVERHEAD)), vec![2, 3], "nothing past the room");
    assert!(order(Some(2), 50).is_empty());
    assert_eq!(rounds("dx11"), &[Round::Layouts, Round::Blobs], "a Direct3D 11 game takes shaders by version");
    assert_eq!(rounds("dx12"), &[Round::Items, Round::Refs], "a Direct3D 12 game never takes a shader no pipeline names");
    assert!(rounds("vulkan").is_empty());
}

#[test]
fn a_pipeline_brings_the_shaders_it_names_whatever_version_sent_them() {
    let (own, old, newer, other, lost) = ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [9u8; 20]);
    let (shader_a, shader_b, shader_c) = ([11u8; 20], [12u8; 20], [13u8; 20]);
    let index = [
        listed(1, shader_a, 1, 1, 0, 10, 100),
        listed(2, shader_b, 3, 1, 10, 10, 100),
        listed(3, shader_c, 2, 1, 20, 10, 100),
        listed_item(4, own, 3, 50),
        listed_item(5, old, 1, 50),
    ];
    let one = 100 + PACK_OVERHEAD;
    let by_version = choose(&index, KIND_BLOB, |_| false, Some(3), one);
    assert_eq!(by_version.iter().map(|e| e.n).collect::<Vec<_>>(), vec![2], "by version alone shader a misses the cut");

    let items = [(old, vec![shader_b]), (own, vec![shader_a]), (other, vec![shader_c]), (newer, vec![shader_a, lost])];
    let pairs = || items.iter().map(|(key, refs)| (key, refs.as_slice()));
    let fetched = |have: &dyn Fn(&Key) -> bool, room| {
        closure(&index, pairs(), have, Some(3), room).iter().map(|e| e.n).collect::<Vec<_>>()
    };
    assert_eq!(fetched(&|_| false, one), vec![1], "the own version's pipeline comes first, its old shader with it");
    assert_eq!(fetched(&|_| false, u64::MAX), vec![1, 2, 3], "then older pipelines, then ones the index lost");
    assert_eq!(fetched(&|key| *key == shader_a, one), vec![2], "nothing this PC already has");
}

#[test]
fn pipelines_take_at_most_a_quarter_of_the_games_share() {
    let dir = temp("item-share");
    let sink = scanned(&dir);
    let size = (SHARED_BUDGET / 10) as u32;
    let mut index: Vec<Listed> = (1..=5).map(|n| listed_item(n, [n as u8; 20], 1, size)).collect();
    index.push(listed(6, [6; 20], 1, 1, 600, 10, 10));
    let chosen = sink.round(Round::Items, &index, None);
    assert_eq!(chosen.iter().map(|e| e.n).collect::<Vec<_>>(), vec![1, 2]);
    assert!(chosen.iter().map(Listed::cost).sum::<u64>() <= SHARED_BUDGET / ITEM_SHARE);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pipeline_counts_as_arrived_only_once_every_shader_it_names_is_here() {
    let dir = temp("arrival");
    let (a, b) = (container(30), container(31));
    let item = compute(key_of(&a), key_of(&b));
    let raw = pack::encode(&item);
    let index = [listed(1, key_of(&a), 1, 1, 0, 1, 1), listed(2, key_of(&b), 1, 1, 1, 1, 1)];
    let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw)]);

    let mut sink = scanned(&dir);
    sink.take(&wanted, &[encode_entry(KIND_BLOB, &a, &[]), encode_entry(KIND_ITEM, &raw, &item.keys())].concat()).unwrap();
    assert_eq!(sink.arrival(), Arrived { entries: 2, blobs: 1, items: 0, layouts: 0 }, "the pipeline still lacks a shader");
    let lacking = sink.round(Round::Refs, &index, None);
    assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![key_of(&b)]);
    drop(sink);

    let mut sink = scanned(&dir);
    let lacking = sink.round(Round::Refs, &index, None);
    assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![key_of(&b)], "a later pass still finds it");
    sink.take(&wanted, &encode_entry(KIND_ITEM, &raw, &item.keys())).unwrap();
    sink.take(&wanted, &encode_entry(KIND_BLOB, &b, &[])).unwrap();
    assert_eq!(
        sink.arrival(),
        Arrived { entries: 1, blobs: 1, items: 1, layouts: 0 },
        "a pipeline from an earlier pass counts once its last shader comes"
    );
    assert!(sink.round(Round::Refs, &index, None).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_a_card_that_compiles_a_vertex_shader_per_layout_takes_shared_layouts() {
    use crate::backend::shaders::gpu::{caps, Vendor};
    assert!(takes_layouts(Some(caps(Vendor::Amd))));
    assert!(!takes_layouts(Some(caps(Vendor::Nvidia))));
    assert!(!takes_layouts(Some(caps(Vendor::Intel))), "Intel takes shared pipelines and shaders as NVIDIA does");
    assert!(!takes_layouts(Some(caps(Vendor::Other))), "a card that compiles nothing");
    assert!(!takes_layouts(None));
}

#[test]
fn input_layouts_are_fetched_kept_and_counted_only_where_they_are_taken() {
    let dir = temp("layouts");
    let vs = container(40);
    let laid = pack::encode(&layout(key_of(&vs)));
    let index = [
        listed(1, key_of(&vs), 1, 1, 0, 10, vs.len() as u32),
        Listed { kind: KIND_LAYOUT, ..listed(2, key_of(&laid), 1, 1, 10, 10, laid.len() as u32) },
    ];
    let mut nvidia = scanned(&dir);
    nvidia.flags = FLAG_LAYOUTS;
    assert!(nvidia.round(Round::Layouts, &index, None).is_empty(), "NVIDIA never takes a layout");
    assert_eq!(nvidia.round(Round::Blobs, &index, None).len(), 1, "only the shader");
    nvidia.settle(&index, 1, true, None);
    assert_eq!((nvidia.saved.entries, nvidia.saved.have), (1, 0), "nor counts one, so its numbers stay as they were");
    drop(nvidia);

    let mut amd = scanned(&dir);
    amd.layouts = true;
    assert!(amd.round(Round::Layouts, &index, None).is_empty(), "not before the server says it takes layouts");
    amd.flags = FLAG_LAYOUTS;
    let chosen = amd.round(Round::Layouts, &index, None);
    assert_eq!(chosen.iter().map(|e| e.n).collect::<Vec<_>>(), vec![2]);
    assert_eq!(chosen[0].cost(), laid.len() as u64, "a layout costs its record, like a pipeline");
    let wanted = HashSet::from([key_of(&vs), key_of(&laid)]);
    let sent = [encode_entry(KIND_BLOB, &vs, &[]), encode_entry(KIND_LAYOUT, &laid, &[key_of(&vs)])].concat();
    amd.take(&wanted, &sent).unwrap();
    let arrived = amd.arrival();
    assert_eq!(arrived, Arrived { entries: 2, blobs: 1, items: 0, layouts: 1 });
    assert_eq!((arrived.fresh("dx11"), arrived.fresh("dx12")), (2, 0), "new Direct3D 11 work");
    amd.settle(&index, 1, true, None);
    assert_eq!((amd.saved.entries, amd.saved.have), (2, 2));
    drop(amd);

    let mut again = scanned(&dir);
    (again.layouts, again.flags, again.restarted) = (true, FLAG_LAYOUTS, true);
    assert!(again.round(Round::Layouts, &index, None).is_empty(), "shared.pack holds it now");
    again.compact(&index, None, &["dx11"]).unwrap().unwrap();
    assert!(again.held.contains_key(&key_of(&laid)) && again.held.contains_key(&key_of(&vs)), "a trim keeps both");
    assert_eq!(read_held(&dir.join(SHARED_FILE)).0.len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unchanged_shared_pack_is_walked_once_and_a_changed_one_again() {
    let dir = temp("held-cache");
    let (a, b) = (container(40), container(41));
    shared_pack(&dir, &[&a], &[]);
    let path = dir.join(SHARED_FILE);
    let first = read_held(&path);
    assert!(Arc::ptr_eq(&first, &read_held(&path)), "an unchanged file is not walked again");
    shared_pack(&dir, &[&a, &b], &[]);
    let changed = read_held(&path);
    assert!(!Arc::ptr_eq(&first, &changed), "a write changes the stamp");
    assert_eq!((first.0.len(), changed.0.len()), (1, 2));
    assert!(Arc::ptr_eq(&changed, &read_held(&path)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_shared_pack_that_is_gone_is_dropped_from_the_cache() {
    let dir = temp("held-gone");
    shared_pack(&dir, &[&container(42)], &[]);
    let path = dir.join(SHARED_FILE);
    assert_eq!(read_held(&path).0.len(), 1);
    assert!(HELD.lock().contains_key(&path));
    std::fs::remove_file(&path).unwrap();
    assert!(read_held(&path).0.is_empty());
    assert!(!HELD.lock().contains_key(&path), "a missing file keeps nothing for the rest of the run");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pipeline_that_crashes_the_graphics_driver_never_counts_as_arrived() {
    let dir = temp("arrival-crashed");
    let (a, b) = (container(32), container(33));
    let item = compute(key_of(&a), key_of(&b));
    let raw = pack::encode(&item);
    let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw)]);
    let entries = [encode_entry(KIND_BLOB, &a, &[]), encode_entry(KIND_BLOB, &b, &[])].concat();
    let crashed = HashSet::from([key_of(&raw)]);
    crate::backend::shaders::status::save_keys(&dir.join(CRASHED_FILE), "d|Game.exe|dx12", &crashed).unwrap();
    let mut sink = scanned(&dir);
    sink.take(&wanted, &[entries, encode_entry(KIND_ITEM, &raw, &item.keys())].concat()).unwrap();
    assert_eq!(sink.arrival(), Arrived { entries: 3, blobs: 2, items: 0, layouts: 0 });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn entries_the_index_stopped_listing_and_damaged_ones_are_trimmed_away() {
    let dir = temp("trim-unlisted");
    let (a, b, c) = (container(40), container(41), container(42));
    let shared = shared_pack(&dir, &[&a, &b], &pack::encode(&Record::Blob { key: [7; 20], bytes: &c }));
    let index = [listed(1, key_of(&a), 1, 1, 0, 1, a.len() as u32), listed(2, [7; 20], 1, 1, 1, 1, c.len() as u32)];

    let mut sink = scanned(&dir);
    let trimmed = sink.compact(&index, None, &["dx11"]).unwrap().expect("an entry the index no longer lists");
    assert_eq!((trimmed.unlisted, trimmed.older, trimmed.damaged), (1, 0, 1));
    let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
    assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&a), bytes: &a }]);
    assert_eq!((trimmed.before, trimmed.after, sink.good), (shared.len() as u64, after.len() as u64, after.len() as u64));
    assert!(sink.known.contains(&key_of(&a)) && !sink.known.contains(&[7; 20]), "a damaged entry is fetched again");
    assert!(sink.compact(&index, None, &["dx11"]).unwrap().is_none(), "nothing left to trim");
    sink.restarted = true;
    assert!(sink.compact(&index, None, &["dx11"]).unwrap().is_some(), "an index that started over checks everything");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_direct3d_12_game_keeps_only_pipelines_with_their_shaders_and_not_within_the_slack() {
    let dir = temp("trim-orphans");
    let (a, orphan) = (container(43), container(44));
    let item = compute(key_of(&a), key_of(&a));
    let raw = pack::encode(&item);
    let shared = shared_pack(&dir, &[&a, &orphan], &raw);
    let index = [
        listed(1, key_of(&a), 1, 1, 0, 1, a.len() as u32),
        listed(2, key_of(&orphan), 1, 1, 1, 1, orphan.len() as u32),
        listed_item(3, key_of(&raw), 1, raw.len() as u32),
    ];

    let mut sink = scanned(&dir);
    assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_none(), "a small orphan is within the slack");
    assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap(), shared);
    sink.restarted = true;
    let trimmed = sink.compact(&index, None, &["dx12"]).unwrap().unwrap();
    assert_eq!((trimmed.unlisted, trimmed.older, trimmed.damaged), (0, 1, 0));
    let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
    assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&a), bytes: &a }, item]);
    assert!(!needs_compaction(false, 0, COMPACT_SLACK - 1));
    assert!(needs_compaction(false, 0, COMPACT_SLACK) && needs_compaction(false, 1, 0) && needs_compaction(true, 0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn over_budget_the_own_versions_pipelines_and_their_shaders_beat_older_ones() {
    let dir = temp("trim-rank");
    let mut sink = scanned(&dir);
    let half = (SHARED_BUDGET / 2) as u32;
    let (own, old, shader_a, shader_b, orphan, recorded) = ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [5u8; 20], [6u8; 20]);
    let index = [
        listed_item(1, old, 1, 1000),
        listed(2, shader_a, 1, 1, 200, 1, half),
        listed_item(3, own, 2, 1000),
        listed(4, shader_b, 1, 1, 400, 1, half),
        listed(5, orphan, 2, 1, 500, 1, 10),
    ];
    let held = |item, cost, refs: Vec<Key>| Held { item, cost, refs };
    sink.held = HashMap::from([
        (old, held(true, 1000, vec![shader_a, recorded])),
        (own, held(true, 1000, vec![shader_b, recorded])),
        (shader_a, held(false, half as u64 + PACK_OVERHEAD, Vec::new())),
        (shader_b, held(false, half as u64 + PACK_OVERHEAD, Vec::new())),
        (orphan, held(false, 10 + PACK_OVERHEAD, Vec::new())),
    ]);
    sink.recorded.insert(recorded);

    let dx12 = sink.ideal(&index, Some(2), &["dx12"]);
    assert_eq!(dx12, HashSet::from([own, shader_b, old]), "the own version's pipeline with the older shader it names");
    assert!(!dx12.contains(&shader_a), "the older pipeline keeps its place in the share, but its shader doesn't fit");
    let dx11 = sink.ideal(&index, Some(2), &["dx11"]);
    assert_eq!(dx11, HashSet::from([orphan, shader_a]), "shaders alone, own version first, then by age and order");
    assert!(sink.ideal(&index, Some(2), &["vulkan"]).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn hold(sink: &mut Sink, index: &[Listed], keys: &[Key], refs: &HashMap<Key, Vec<Key>>) {
    for e in index.iter().filter(|e| keys.contains(&e.key)) {
        let item = e.kind == KIND_ITEM;
        sink.held.insert(e.key, Held { item, cost: e.cost(), refs: refs.get(&e.key).cloned().unwrap_or_default() });
    }
    sink.good = pack::HEADER_LEN as u64 + sink.held.values().map(|h| h.cost).sum::<u64>();
    sink.known = known_of(&sink.held, &sink.recorded, &sink.library);
}

fn fetch(sink: &mut Sink, round: Round, index: &[Listed], refs: &HashMap<Key, Vec<Key>>) -> Vec<Key> {
    let keys: Vec<Key> = sink.round(round, index, None).iter().map(|e| e.key).collect();
    hold(sink, index, &keys, refs);
    keys
}

#[test]
fn a_trim_keeps_what_the_download_brought_so_nothing_is_fetched_twice() {
    let dir = temp("trim-agree-dx11");
    let mut sink = scanned(&dir);
    let unit = SHARED_BUDGET / 8;
    let index: Vec<Listed> =
        (1..=10).map(|n| listed(n, [n as u8; 20], 1, 1, n * 10, 1, (unit - PACK_OVERHEAD) as u32)).collect();
    sink.recorded.extend([[1u8; 20], [2u8; 20]]);
    let none = HashMap::new();
    hold(&mut sink, &index, &[], &none);
    let first = fetch(&mut sink, Round::Blobs, &index, &none);
    assert_eq!(first, (3..=9).map(|n| [n as u8; 20]).collect::<Vec<_>>(), "what this PC recorded costs no room");
    let ideal = sink.ideal(&index, None, &["dx11"]);
    assert!(sink.held.keys().all(|key| ideal.contains(key)), "the trim keeps everything the download brought");
    assert!(sink.compact(&index, None, &["dx11"]).unwrap().is_none());
    assert!(sink.round(Round::Blobs, &index, None).is_empty(), "and the next download brings nothing back");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_trim_gives_a_direct3d_12_game_the_same_room_its_download_has() {
    let dir = temp("trim-agree-dx12");
    let mut sink = scanned(&dir);
    let unit = SHARED_BUDGET / 8;
    let (mine, first, second) = ([1u8; 20], [2u8; 20], [3u8; 20]);
    let shaders: Vec<Key> = (11..=15).map(|n| [n as u8; 20]).collect();
    let items_raw = 60_000u64 + 1000 + 1000;
    let last = SHARED_BUDGET - pack::HEADER_LEN as u64 - (items_raw - 60_000) - 3 * unit;
    let mut index = vec![listed_item(1, mine, 1, 60_000), listed_item(2, first, 1, 1000), listed_item(3, second, 1, 1000)];
    for (n, key) in shaders.iter().enumerate().take(3) {
        index.push(listed(11 + n as u32, *key, 1, 1, 1000 + n as u32 * 10, 1, (unit - PACK_OVERHEAD) as u32));
    }
    index.push(listed(14, shaders[3], 1, 1, 2000, 1, (last - PACK_OVERHEAD) as u32));
    index.push(listed(15, shaders[4], 1, 1, 2010, 1, 10));
    sink.recorded.extend([mine, shaders[4]]);
    let refs = HashMap::from([(first, shaders[..3].to_vec()), (second, vec![shaders[3]]), (mine, vec![shaders[4]])]);
    hold(&mut sink, &index, &[], &refs);

    assert_eq!(fetch(&mut sink, Round::Items, &index, &refs), vec![first, second]);
    assert_eq!(fetch(&mut sink, Round::Refs, &index, &refs), shaders[..4].to_vec(), "the last shader fits exactly");
    let ideal = sink.ideal(&index, None, &["dx12"]);
    assert!(sink.held.keys().all(|key| ideal.contains(key)), "a recorded pipeline takes no room from the trim either");
    assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_none());
    assert!(sink.round(Round::Items, &index, None).is_empty() && sink.round(Round::Refs, &index, None).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_game_that_can_switch_api_keeps_the_other_apis_entries_while_they_fit() {
    let dir = temp("trim-apis");
    let mut sink = scanned(&dir);
    let unit = SHARED_BUDGET / 8;
    let (item, shader) = ([1u8; 20], [2u8; 20]);
    let mut index = vec![listed_item(1, item, 2, 1000), listed(2, shader, 2, 1, 100, 1, 500)];
    index.extend((3..=7).map(|n| listed(n, [n as u8; 20], 1, 1, n * 100, 1, (unit - PACK_OVERHEAD) as u32)));
    let blobs: Vec<Key> = (3..=7).map(|n| [n as u8; 20]).collect();
    let held: Vec<Key> = [item, shader].into_iter().chain(blobs.iter().copied()).collect();
    hold(&mut sink, &index, &held, &HashMap::from([(item, vec![shader])]));
    let everything: HashSet<Key> = held.iter().copied().collect();

    assert_eq!(sink.ideal(&index, Some(2), &["dx12", "dx11"]), everything, "Direct3D 11 shaders stay beside");
    assert_eq!(sink.ideal(&index, Some(2), &["dx11", "dx12"]), everything, "and the pipeline stays in Direct3D 11");
    let modded: HashSet<Key> = blobs.iter().copied().chain([shader]).collect();
    assert_eq!(sink.ideal(&index, Some(2), &["vulkan", "dx11"]), modded, "a Vulkan game keeps its Direct3D 11 side");
    sink.restarted = true;
    assert!(sink.compact(&index, Some("2"), &["vulkan"]).unwrap().is_none(), "a game with no DirectX side is left alone");

    let named: Vec<Listed> =
        (8..=11).map(|n| listed(n, [n as u8; 20], 2, 1, n * 100, 1, (unit - PACK_OVERHEAD) as u32)).collect();
    let more = [index.clone(), named].concat();
    let wide = [8u8, 9, 10, 11].map(|n| [n; 20]);
    hold(&mut sink, &more, &wide, &HashMap::new());
    sink.held.get_mut(&item).unwrap().refs.extend(wide);
    let kept = sink.ideal(&more, Some(2), &["dx12", "dx11"]);
    assert!(wide.iter().all(|key| kept.contains(key)), "the current side comes first");
    assert!(blobs[..3].iter().all(|key| kept.contains(key)), "the other side keeps what still fits");
    assert!(!kept.contains(&blobs[3]) && !kept.contains(&blobs[4]), "and gives way once the room runs out");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_index_that_cannot_be_read_or_came_back_short_trims_nothing() {
    let dir = temp("trim-short");
    assert!(load_index(&dir).unwrap().unwrap().is_empty(), "no copy yet");
    std::fs::create_dir(dir.join(INDEX_FILE)).unwrap();
    assert!(load_index(&dir).is_err(), "a copy that can't be read isn't an empty index");
    std::fs::remove_dir(dir.join(INDEX_FILE)).unwrap();

    let a = container(46);
    shared_pack(&dir, &[&a], &[]);
    let mut sink = scanned(&dir);
    sink.saved.entries = 5;
    assert!(sink.compact(&[], None, &["dx11"]).unwrap().is_none(), "fewer entries than last time, with no restart");
    sink.restarted = true;
    assert!(sink.compact(&[], None, &["dx11"]).unwrap().is_some(), "a server that started over may list fewer");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rewrite_that_cannot_take_the_old_files_place_leaves_no_temp_behind() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = temp("trim-locked");
    let a = container(45);
    let shared = shared_pack(&dir, &[&a], &[]);
    let held_open = OpenOptions::new().read(true).share_mode(1).open(dir.join(SHARED_FILE)).unwrap();
    assert!(rewrite(&dir.join(SHARED_FILE), &HashSet::from([key_of(&a)])).is_err());
    drop(held_open);
    let names: Vec<String> =
        std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names, vec![SHARED_FILE.to_string()]);
    assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap(), shared);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn downloading_stops_once_sharing_or_the_game_is_turned_off() {
    assert!(keep_fetching(true, true) && !keep_fetching(false, true) && !keep_fetching(true, false));
}

#[test]
fn neighbouring_entries_are_read_in_one_request() {
    let chosen = vec![
        listed(3, [3; 20], 0, 1, 1000, 100, 0),
        listed(1, [1; 20], 0, 1, 0, 100, 0),
        listed(2, [2; 20], 0, 1, 1100 + MERGE_GAP as u32, 100, 0),
        listed(4, [4; 20], 0, 2, 0, 100, 0),
        listed(5, [5; 20], 0, 1, 7_000_000, 100, 0),
    ];
    let found = runs(chosen);
    let spans: Vec<(u32, u64, u64, usize)> = found.iter().map(|r| (r.segment, r.from, r.to, r.keys.len())).collect();
    assert_eq!(
        spans,
        vec![(1, 0, 1200 + MERGE_GAP, 3), (1, 7_000_000, 7_000_100, 1), (2, 0, 100, 1)],
        "gaps up to the limit merge; far records and other segments don't"
    );
    assert_eq!(range_header(&found[2]), "bytes=0-99");
    let huge = vec![listed(1, [1; 20], 0, 1, 0, MAX_RUN as u32, 0), listed(2, [2; 20], 0, 1, MAX_RUN as u32, 10, 0)];
    assert_eq!(runs(huge).len(), 2, "a read never grows past the run limit");
}

#[test]
fn a_ranged_answer_says_where_its_body_starts() {
    assert_eq!(body_starts_at(206, Some("bytes 30-79/80")), Some(30));
    assert_eq!(body_starts_at(200, None), Some(0));
    assert_eq!(body_starts_at(206, None), None);
    assert_eq!(body_starts_at(416, Some("bytes */80")), None);
}

#[test]
fn the_index_copy_grows_with_each_page_and_starts_over_when_the_server_did() {
    let dir = temp("index");
    let mut sink = scanned(&dir);
    let first = [listed(1, [1; 20], 1, 1, 0, 40, 5), listed(2, [2; 20], 1, 1, 40, 40, 5)];
    let page = parse_page(&page_bytes(2, &[(1, "1.0")], &first)).unwrap();
    assert_eq!(sink.take_page(&page).unwrap(), Paged::More(2));
    assert_eq!((sink.saved.cursor, sink.saved.revision), (2, 2));
    let more = [listed(3, [3; 20], 1, 1, 80, 40, 5)];
    assert_eq!(sink.take_page(&parse_page(&page_bytes(3, &[(1, "1.0")], &more)).unwrap()).unwrap(), Paged::More(3));
    assert_eq!(load_index(&dir).unwrap().unwrap().iter().map(|e| e.n).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(sink.saved.version_of(Some("1.0")), Some(1));
    assert_eq!(sink.saved.version_of(Some("2.0")), None);
    sink.save();
    drop(sink);
    assert_eq!(scanned(&dir).saved.cursor, 3, "the cursor follows the copy on disk");

    let mut sink = scanned(&dir);
    let fewer = parse_page(&page_bytes(1, &[], &[])).unwrap();
    assert_eq!(sink.take_page(&fewer).unwrap(), Paged::Restarted, "the server has fewer entries now");
    assert_eq!(sink.saved.cursor, 0);
    assert!(load_index(&dir).unwrap().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_read_keeps_only_the_chosen_entries_this_pc_lacks() {
    let dir = temp("take");
    let (a, b, c, d) = (container(4), container(5), container(6), container(7));
    let mut library = pack::header();
    library.extend(pack::encode(&Record::Blob { key: key_of(&d), bytes: &d }));
    std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
    let item = Record::Compute12(ComputePso { root_signature: key_of(&a), shader: key_of(&b), node_mask: 0, flags: 0 });
    let raw = pack::encode(&item);
    let bytes = [
        encode_entry(KIND_BLOB, &a, &[]),
        encode_entry(KIND_BLOB, &c, &[]),
        encode_entry(KIND_BLOB, &b, &[]),
        encode_entry(KIND_ITEM, &raw, &item.keys()),
        encode_entry(KIND_BLOB, &d, &[]),
    ]
    .concat();
    let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw), key_of(&d)]);

    let mut sink = scanned(&dir);
    sink.take(&wanted, &bytes).unwrap();
    assert_eq!(sink.arrival(), Arrived { entries: 3, blobs: 2, items: 1, layouts: 0 }, "not the unchosen blob, nor what the files hold");
    let shared = std::fs::read(dir.join(SHARED_FILE)).unwrap();
    assert_eq!(
        pack::parse(&shared).unwrap(),
        vec![Record::Blob { key: key_of(&a), bytes: &a }, Record::Blob { key: key_of(&b), bytes: &b }, item]
    );
    sink.take(&wanted, &bytes).unwrap();
    assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap().len(), shared.len(), "nothing is added twice");

    let bad = wire(KIND_BLOB, &[8; 20], c.len(), &[], &gzip(&c));
    sink.take(&HashSet::from([[8; 20]]), &bad).unwrap();
    assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap().len(), shared.len(), "a record that doesn't match its key");

    let index = [listed(1, key_of(&a), 0, 1, 0, 1, 1), listed(2, key_of(&c), 0, 1, 1, 1, 1), listed(3, key_of(&d), 0, 1, 2, 1, 1)];
    sink.settle(&index, 9, true, None);
    assert_eq!((sink.saved.entries, sink.saved.have, sink.saved.mine, sink.saved.synced_at_ms), (3, 2, 0, Some(9)));
    sink.recorded.insert(key_of(&c));
    sink.settle(&index, 10, true, None);
    assert_eq!(sink.saved.mine, 1, "entries this PC recorded count as its own");
    sink.settle(&index, 11, false, None);
    assert_eq!((sink.saved.checked_at_ms, sink.saved.synced_at_ms), (Some(11), Some(10)), "a stopped pass isn't synced");
    let stamp = sink.stamp((true, true), Some("1.0".into()), "dx12".into());
    sink.settle(&index, 12, false, Some(stamp.clone()));
    assert!(sink.saved.idle.is_none(), "a pass that didn't succeed leaves no stamp to skip by");
    sink.settle(&index, 13, true, Some(stamp.clone()));
    assert_eq!(load_saved(&dir).idle, Some(stamp), "a quiet pass that succeeded is remembered");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_arrives_is_added_where_a_zero_filled_tail_starts() {
    let dir = temp("zeros");
    let (a, b) = (container(13), container(14));
    let mut shared = pack::header();
    shared.extend(pack::encode(&Record::Blob { key: key_of(&a), bytes: &a }));
    let whole = shared.len();
    shared.extend([0u8; 512]);
    std::fs::write(dir.join(SHARED_FILE), &shared).unwrap();

    let mut sink = scanned(&dir);
    assert_eq!(sink.good as usize, whole);
    sink.take(&HashSet::from([key_of(&b)]), &encode_entry(KIND_BLOB, &b, &[])).unwrap();
    let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
    assert_eq!(
        pack::parse(&after).unwrap(),
        vec![Record::Blob { key: key_of(&a), bytes: &a }, Record::Blob { key: key_of(&b), bytes: &b }],
        "the zeros are cut off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn old_partial_segment_copies_are_cleared_and_an_old_shared_json_still_reads() {
    let dir = temp("parts");
    std::fs::write(dir.join("shared-000001.part"), b"old").unwrap();
    std::fs::write(dir.join(OLD_SENT_FILE), [1u8; 20]).unwrap();
    std::fs::write(dir.join(SAVED_FILE), br#"{"etag":"W/\"r9\"","revision":9,"received":{"1":3},"entries":9,"have":9}"#).unwrap();
    let sink = scanned(&dir);
    assert!(dir.join("shared-000001.part").exists(), "a sharing pass doesn't look for old files; startup does, once");
    assert_eq!((sink.saved.revision, sink.saved.cursor, sink.saved.entries), (9, 0, 9));
    clear_old_parts(&dir);
    assert!(!dir.join("shared-000001.part").exists());
    assert!(!dir.join(OLD_SENT_FILE).exists(), "the server's index decides what is sent, not a local list");
    assert!(dir.join(SAVED_FILE).exists());
    assert_eq!(load_saved(&dir).revision, 9);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_index_copy_is_dropped_and_read_again_from_the_start() {
    let dir = temp("index-checks");
    let good = |n| listed(n, [n as u8; 20], 1, 1, n * 100, 100, 50);
    let write = |entries: &[Listed]| std::fs::write(dir.join(INDEX_FILE), entries.iter().flat_map(entry_bytes).collect::<Vec<_>>()).unwrap();
    write(&[good(1), good(2), good(5)]);
    assert_eq!(load_index(&dir).unwrap().unwrap().len(), 3);

    let damaged = [
        vec![good(1), good(3), good(2)],
        vec![good(1), good(1)],
        vec![good(1), Listed { kind: b'X', ..good(2) }],
        vec![Listed { bytes: HEAD as u32 - 1, ..good(1) }],
        vec![Listed { bytes: MAX_BODY_BYTES as u32 + 1, ..good(1) }],
        vec![Listed { raw: 0, ..good(1) }],
        vec![Listed { kind: KIND_ITEM, raw: MAX_ITEM_BYTES as u32 + 1, ..good(1) }],
        vec![Listed { segment: 0, ..good(1) }],
    ];
    for entries in damaged {
        write(&entries);
        assert!(load_index(&dir).unwrap().is_none(), "{entries:?}");
        let mut sink = scanned(&dir);
        assert_eq!(sink.saved.cursor, entries.last().unwrap().n);
        assert!(sink.read_index().unwrap().is_none());
        assert_eq!(sink.saved.cursor, 0, "the next page starts from the beginning");
        assert!(!dir.join(INDEX_FILE).exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pages_are_taken_while_they_move_past_the_copy_however_small_they_are() {
    let page = |entries: &[Listed]| parse_page(&page_bytes(9, &[], entries)).unwrap();
    let one = |n| listed(n, [n as u8; 20], 1, 1, 0, 40, 5);
    assert_eq!(paging(&page(&[]), 4), Paged::Done);
    assert_eq!(paging(&page(&[one(5)]), 4), Paged::More(5), "a page far smaller than the server's usual size");
    assert_eq!(paging(&page(&[one(5), one(9)]), 4), Paged::More(9));
    assert_eq!(paging(&page(&[one(4)]), 4), Paged::Stuck, "a page that doesn't move past the cursor");
    assert_eq!(paging(&page(&[one(5), one(5)]), 4), Paged::Stuck);
    assert_eq!(paging(&page(&[one(7), one(6)]), 4), Paged::Stuck);

    let dir = temp("index-stuck");
    let mut sink = scanned(&dir);
    assert_eq!(sink.take_page(&page(&[one(1), one(2)])).unwrap(), Paged::More(2));
    assert_eq!(sink.take_page(&page(&[one(2)])).unwrap(), Paged::Stuck);
    assert_eq!(load_index(&dir).unwrap().unwrap().len(), 2, "a page that doesn't move adds nothing");
    assert_eq!(sink.saved.cursor, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_segment_read_keeps_its_whole_records_and_tells_a_cut_stream_from_a_broken_one() {
    let (a, b) = (encode_entry(KIND_BLOB, &container(50), &[]), encode_entry(KIND_BLOB, &container(51), &[]));
    let span = [a.clone(), b.clone()].concat();
    let mut whole = Framer::new(3, span.len() as u64);
    for chunk in [b"xyz".as_slice(), &span[..10], &span[10..], b"after the span"] {
        whole.add(chunk);
    }
    assert!(whole.full());
    assert_eq!(whole.take(), span);
    assert_eq!(whole.finish(), Framed::Whole);

    let mut cut = Framer::new(0, span.len() as u64);
    cut.add(&span[..a.len() + 5]);
    assert!(!cut.full());
    assert_eq!(cut.take(), a);
    assert_eq!(cut.finish(), Framed::Cut(a.len() + 5), "a stream that ended early is the connection, not the data");

    let mut claims_more = b.clone();
    claims_more[25..29].copy_from_slice(&(b.len() as u32 * 4).to_le_bytes());
    let bad = [a.clone(), claims_more].concat();
    let mut broken = Framer::new(0, bad.len() as u64);
    broken.add(&bad);
    assert!(broken.full());
    assert_eq!(broken.take(), a, "the whole records before it are kept");
    assert_eq!(broken.finish(), Framed::Broken);
}

#[test]
fn a_failed_read_lets_the_next_one_go_and_a_lost_connection_ends_the_download() {
    let mut first = None;
    assert_eq!(carry_on("bd2", Err(Failure::Error("broken".into())), &mut first), Ok(()));
    assert_eq!(carry_on("bd2", Ok(()), &mut first), Ok(()));
    assert_eq!(carry_on("bd2", Err(Failure::Error("later".into())), &mut first), Ok(()));
    assert_eq!(first, Some(Failure::Error("broken".into())), "the first error is the one reported");
    assert!(carry_on("bd2", Err(Failure::Offline("cut".into())), &mut first).is_err());
    assert!(carry_on("bd2", Err(Failure::Throttled(std::time::Duration::from_secs(9))), &mut first).is_err());

    let run = Run { segment: 4, from: 10, to: 90, keys: HashSet::new() };
    assert!(!broken("broken-test", &run));
    BROKEN.lock().insert(("broken-test".to_string(), 4, 10, 90));
    assert!(broken("broken-test", &run) && !broken("other-game", &run));
    BROKEN.lock().retain(|place| place.0 != "broken-test");
}

#[test]
fn entries_count_as_here_only_once_their_bytes_are_saved() {
    let dir = temp("take-fails");
    let a = container(52);
    std::fs::create_dir(dir.join(SHARED_FILE)).unwrap();
    let mut sink = scanned(&dir);
    assert!(sink.take(&HashSet::from([key_of(&a)]), &encode_entry(KIND_BLOB, &a, &[])).is_err());
    assert!(!sink.known.contains(&key_of(&a)), "it is fetched again next time");
    assert!(!sink.held.contains_key(&key_of(&a)));
    assert_eq!(sink.arrival(), Arrived::default(), "nothing starts a compile");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rebuilt_index_starts_the_copy_over_and_a_plain_new_page_does_not() {
    let dir = temp("index-epoch");
    let page = |revision, epoch, entries: &[Listed]| parse_page(&page_in(2, revision, epoch, &[], entries)).unwrap();
    let one = |n: u32| listed(n, [n as u8; 20], 1, 1, n * 40, 40, 5);
    let mut sink = scanned(&dir);
    assert_eq!(sink.take_page(&page(2, 0, &[one(1), one(2)])).unwrap(), Paged::More(2));
    assert_eq!(sink.flags, FLAG_FILE_REFS | FLAG_STATE_OBJECTS, "the server's abilities are kept for the pass");
    assert_eq!(sink.take_page(&page(3, 0, &[one(3)])).unwrap(), Paged::More(3), "the same epoch, a new page");
    assert!(!sink.restarted);
    assert_eq!(sink.take_page(&page(9, 41, &[one(4)])).unwrap(), Paged::Restarted, "the server rebuilt the game");
    assert_eq!((sink.saved.cursor, sink.saved.epoch, sink.restarted), (0, 41, true));
    assert!(!dir.join(INDEX_FILE).exists(), "even with more entries than the copy had");
    assert_eq!(sink.take_page(&page(9, 41, &[one(1)])).unwrap(), Paged::More(1), "read again from the start");
    sink.save();
    drop(sink);
    assert_eq!(load_saved(&dir).epoch, 41);

    let mut sink = scanned(&dir);
    let older = parse_page(&page_bytes(9, &[], &[])).unwrap();
    assert_eq!(sink.take_page(&older).unwrap(), Paged::Restarted, "a format 1 page is the first epoch");
    assert_eq!(sink.flags, 0, "and says the server takes nothing new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pipeline_for_another_version_brings_nothing_never_arrives_and_is_counted_apart_until_the_files_change() {
    let dir = temp("foreign");
    let (root, own) = (container(60), container(61));
    let (kr, ko) = (key_of(&root), key_of(&own));
    let (mine, theirs) = (compute(kr, ko), compute(kr, [77; 20]));
    let (raw_mine, raw_theirs) = (pack::encode(&mine), pack::encode(&theirs));
    let index = [
        listed(1, kr, 1, 1, 0, HEAD as u32, root.len() as u32),
        listed_item(2, key_of(&raw_mine), 1, raw_mine.len() as u32),
        listed_item(3, key_of(&raw_theirs), 1, raw_theirs.len() as u32),
    ];
    let wanted: HashSet<Key> = index.iter().map(|e| e.key).collect();
    let items = [encode_entry(KIND_ITEM, &raw_mine, &mine.keys()), encode_entry(KIND_ITEM, &raw_theirs, &theirs.keys())];
    let mut sink = scanned(&dir);
    sink.take(&wanted, &items.concat()).unwrap();
    assert!(sink.round(Round::Refs, &index, None).is_empty(), "not even the root signature both of them list");
    assert_eq!(sink.arrival().items, 0);
    sink.settle(&index, 1, true, None);
    assert_eq!(game_json(&dir)["foreign"], 2);

    let mut library = pack::header();
    library.extend(pack::encode(&Record::Blob { key: ko, bytes: &own }));
    std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
    let mut sink = scanned(&dir);
    let lacking = sink.round(Round::Refs, &index, None);
    assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![kr], "its shader is in this PC's files now");
    sink.take(&wanted, &encode_entry(KIND_BLOB, &root, &[])).unwrap();
    assert_eq!(sink.arrival().items, 1, "and it arrives once its root signature is here");
    sink.settle(&index, 2, true, None);
    assert_eq!(game_json(&dir)["foreign"], 1, "the other version's pipeline is still counted apart");
    assert!(sink.round(Round::Items, &index, None).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cut_or_changed_record_is_never_taken_and_never_panics() {
    let dir = temp("take-sweep");
    let shader = container(70);
    let item = compute(key_of(&shader), key_of(&shader));
    let raw = pack::encode(&item);
    let records = [encode_entry(KIND_BLOB, &shader, &[]), encode_entry(KIND_ITEM, &raw, &item.keys())];
    let originals: Vec<Entry> = records.iter().map(|r| decode_entry(r).unwrap()).collect();
    let wanted = HashSet::from([key_of(&shader), key_of(&raw)]);
    let mut sink = scanned(&dir);
    for (record, original) in records.iter().zip(&originals) {
        for cut in 0..record.len() {
            assert!(decode_entry(&record[..cut]).is_err(), "cut at {cut}");
            sink.take(&wanted, &record[..cut]).unwrap();
        }
        for at in 0..record.len() {
            for flip in [0x01u8, 0x80] {
                let mut changed = record.clone();
                changed[at] ^= flip;
                if let Ok(entry) = decode_entry(&changed) {
                    assert_eq!(&entry, original, "a byte at {at} that leaves the entry as it was");
                }
                sink.take(&wanted, &changed).unwrap();
            }
        }
    }
    let shared = std::fs::read(dir.join(SHARED_FILE)).unwrap_or_else(|_| pack::header());
    let originals = [Record::Blob { key: key_of(&shader), bytes: &shader }, item];
    assert!(pack::parse(&shared).unwrap().iter().all(|kept| originals.contains(kept)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_trim_keeps_a_ray_tracing_state_object_like_any_pipeline() {
    use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
    let dir = temp("trim-state");
    let library = container(80);
    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::Library { dxil: key_of(&library), exports: Vec::new() }],
    }));
    let raw = pack::encode(&object);
    shared_pack(&dir, &[&library], &raw);
    let keep = HashSet::from([key_of(&library), key_of(&raw)]);
    let (held, _) = rewrite(&dir.join(SHARED_FILE), &keep).unwrap();
    assert_eq!(held.get(&key_of(&raw)).map(|h| h.refs.clone()), Some(vec![key_of(&library)]));
    let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
    assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&library), bytes: &library }, object]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_pipeline_for_another_version_stays_while_there_is_room_and_once_trimmed_isnt_fetched_again() {
    let dir = temp("foreign-trim");
    let theirs = compute([60; 20], [77; 20]);
    let raw = pack::encode(&theirs);
    let (mine, big, foreign) = ([1u8; 20], [2u8; 20], key_of(&raw));
    let left = SHARED_BUDGET - pack::HEADER_LEN as u64;
    let index = [
        listed_item(1, mine, 1, 1000),
        listed(2, big, 1, 1, 0, 1, (left - 1000 - PACK_OVERHEAD) as u32),
        listed_item(3, foreign, 1, raw.len() as u32),
    ];
    let mut sink = scanned(&dir);
    sink.take(&HashSet::from([foreign]), &encode_entry(KIND_ITEM, &raw, &theirs.keys())).unwrap();
    sink.restarted = true;
    assert!(sink.compact(&index[2..], None, &["dx12"]).unwrap().is_some());
    assert!(sink.held.contains_key(&foreign), "it stays while there is room");
    assert!(sink.round(Round::Items, &index, None).iter().all(|e| e.key != foreign));

    sink.held.insert(mine, Held { item: true, cost: 1000, refs: vec![big] });
    sink.restarted = true;
    assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_some());
    assert!(!sink.held.contains_key(&foreign), "it goes first once the room is needed");
    assert!(sink.round(Round::Items, &index, None).iter().all(|e| e.key != foreign), "and isn't fetched again");
    assert!(scanned(&dir).round(Round::Items, &index, None).iter().all(|e| e.key != foreign), "nor by the next pass");

    let mut library = pack::header();
    library.extend(pack::encode(&Record::Blob { key: [77; 20], bytes: &container(62) }));
    std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
    let picked = scanned(&dir).round(Round::Items, &index, None);
    assert!(picked.iter().any(|e| e.key == foreign), "until the game's files change");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_full_database_holds_uploads_for_a_day() {
    let mut saved = Saved::default();
    assert!(!saved.uploads_held(0));
    saved.hold_uploads(1_000);
    assert!(saved.uploads_held(1_000 + FULL_HOLD_MS - 1));
    assert!(!saved.uploads_held(1_000 + FULL_HOLD_MS));
}

#[test]
fn a_game_is_skipped_only_when_nothing_is_new_and_everything_is_as_the_last_quiet_pass_left_it() {
    let dir = temp("idle");
    let at = |flags, takes, version: &str, api: &str, now| {
        IdleStamp::of(&dir, flags, takes, Some(version.into()), api.into(), now)
    };
    let stamp = |flags, version: &str, api: &str| at(flags, 0, version, api, 0);
    let last = stamp((true, true), "1.0", "dx12");
    assert!(idle(false, &stamp((true, true), "1.0", "dx12"), Some(&last)));
    assert!(!idle(true, &last, Some(&last)), "a page with new entries");
    assert!(!idle(false, &last, None), "the last pass failed, stopped or had work");
    assert!(!idle(false, &stamp((true, true), "1.1", "dx12"), Some(&last)), "the game updated");
    assert!(!idle(false, &stamp((true, true), "1.0", "dx11"), Some(&last)), "the game runs on another API now");
    assert!(!idle(false, &stamp((false, true), "1.0", "dx12"), Some(&last)), "a sharing switch changed");
    let takes = FLAG_FILE_REFS | FLAG_STATE_OBJECTS;
    assert!(!idle(false, &at((true, true), takes, "1.0", "dx12", 0), Some(&last)), "peebify.net takes more now");
    let refused = [[5u8; 20].as_slice(), &1_000i64.to_le_bytes()].concat();
    std::fs::write(dir.join(REFUSED_FILE), refused).unwrap();
    let held_back = at((true, true), 0, "1.0", "dx12", 2_000);
    assert!(!idle(false, &held_back, Some(&last)), "something was refused since");
    assert!(idle(false, &at((true, true), 0, "1.0", "dx12", 1_000 + REFUSED_FOR_MS - 1), Some(&held_back)));
    let expired = at((true, true), 0, "1.0", "dx12", 1_000 + REFUSED_FOR_MS);
    assert!(!idle(false, &expired, Some(&held_back)), "a refusal ran out, so what it held back may go again");
    std::fs::remove_file(dir.join(REFUSED_FILE)).unwrap();
    std::fs::write(dir.join(RECORDING_FILE), pack::header()).unwrap();
    assert!(!idle(false, &stamp((true, true), "1.0", "dx12"), Some(&last)), "a recording grew");
    let recorded = stamp((true, true), "1.0", "dx12");
    std::fs::write(dir.join(INDEX_FILE), [0u8; INDEX_ENTRY]).unwrap();
    assert!(!idle(false, &stamp((true, true), "1.0", "dx12"), Some(&recorded)), "the index copy changed");
    let _ = std::fs::remove_dir_all(&dir);
}
