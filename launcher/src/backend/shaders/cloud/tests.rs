// ------------ Shared Shaders Tests ------------
// Wire records and their framing and checks, upload refusals, server answers and errors, the sharing switches and
// pauses, and when the watcher wakes and a compile fetches.

use std::path::PathBuf;
use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso};
use super::*;
use super::watcher::{announce, game_turn, should_wake, sync_plan, upload_after, upload_ends_pass};
use super::super::download::Fetched;

pub(crate) fn container(extra: u8) -> Vec<u8> {
    let mut body = b"SHEX".to_vec();
    body.extend(4u32.to_le_bytes());
    body.extend([0x50, 0, 1, extra]);
    let base = 36u32;
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    for v in [1u32, base + body.len() as u32, 1, base] {
        out.extend(v.to_le_bytes());
    }
    out.extend(body);
    out
}

fn graphics(root: Key, vs: Key, ps: Key) -> GraphicsPso {
    GraphicsPso {
        root_signature: root,
        shaders: [vs, ps, d3d12::NONE, d3d12::NONE, d3d12::NONE],
        blend: d3d12::default_blend(),
        sample_mask: u32::MAX,
        rasterizer: d3d12::default_rasterizer(),
        depth_stencil: d3d12::default_depth_stencil(),
        input: Vec::new(),
        ib_strip_cut: 0,
        topology: 3,
        num_render_targets: 1,
        rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
        dsv_format: 0,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    }
}

pub(crate) fn key_of(raw: &[u8]) -> Key {
    pack::sha1_of(raw)
}

pub(crate) fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-cloud-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn decode(record: &[u8]) -> Result<Entry, Reject> {
    assert_eq!(record_len(record), Ok(record.len()));
    decode_entry(record)
}

#[test]
fn records_round_trip_for_blobs_and_items() {
    let blob = container(1);
    let entry = decode(&encode_entry(KIND_BLOB, &blob, &[])).unwrap();
    assert_eq!(entry, Entry { kind: KIND_BLOB, key: key_of(&blob), refs: Vec::new(), raw: blob.clone() });
    assert_eq!(entry.pack_bytes(), pack::encode(&Record::Blob { key: key_of(&blob), bytes: &blob }));

    let record = Record::Graphics12(Box::new(graphics([1; 20], [2; 20], [3; 20])));
    let raw = pack::encode(&record);
    let entry = decode(&encode_entry(KIND_ITEM, &raw, &record.keys())).unwrap();
    assert_eq!((entry.kind, entry.key), (KIND_ITEM, key_of(&raw)));
    assert_eq!(entry.refs, record.keys());
    assert_eq!(entry.pack_bytes(), raw, "an item is kept as the exact pack record");
}

#[test]
fn an_item_names_exactly_the_keys_it_uses_and_a_state_object_is_one_too() {
    use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
    let compute = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [4; 20], node_mask: 0, flags: 0 });
    let item = pack::encode(&compute);
    assert!(decode(&encode_entry(KIND_ITEM, &item, &[[4; 20], [1; 20]])).is_ok(), "in any order");
    assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[[1; 20]])), Err(Reject::Refs), "a subset");
    assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[[1; 20], [4; 20], [6; 20]])), Err(Reject::Refs), "a superset");
    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::GlobalRoot([1; 20]), Subobject::Library { dxil: [2; 20], exports: Vec::new() }],
    }));
    let raw = pack::encode(&object);
    let entry = decode(&encode_entry(KIND_ITEM, &raw, &object.keys())).unwrap();
    assert_eq!((entry.refs.clone(), entry.pack_bytes()), (vec![[1; 20], [2; 20]], raw));
}

#[test]
fn a_root_signature_blob_is_taken_only_within_bounds() {
    let signature = |version: u32| {
        let part: Vec<u8> = [version, 0, 24, 0, 24, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        for v in [1u32, 44 + part.len() as u32, 1, 36] {
            out.extend(v.to_le_bytes());
        }
        out.extend(b"RTS0");
        out.extend((part.len() as u32).to_le_bytes());
        out.extend(part);
        out
    };
    assert!(whole_container(&signature(2)));
    assert!(decode(&encode_entry(KIND_BLOB, &signature(1), &[])).is_ok());
    assert_eq!(decode(&encode_entry(KIND_BLOB, &signature(9), &[])), Err(Reject::Container), "an unknown version");
    assert!(whole_container(&container(1)), "a shader is no root signature and isn't held to its rules");
}

#[test]
fn an_upload_refusal_is_read_by_kind_in_the_servers_own_words() {
    let full = said(br#"{"error":"The shared shader database for this game is full.","code":"forbidden","reason":"full"}"#);
    let held = refusal(403, full).unwrap();
    assert!(held.full && !held.refused);
    assert_eq!(held.said.as_deref(), Some("The shared shader database for this game is full."));
    assert_eq!(refusal(403, said(br#"{"error":"Shader sharing is switched off.","reason":"off"}"#)), Err(Failure::Off));
    let unsaid = refusal(403, said(br#"{"error":"The shared shader database for this game is full.","code":"forbidden"}"#));
    assert!(unsaid.unwrap().full, "an older server's full answer has no reason, and its index read went through");
    assert!(refusal(403, said(b"")).unwrap().full, "a 403 without a body");
    for code in [400, 413] {
        let turned = refusal(code, said(br#"{"error":"That upload is not in the right shape."}"#)).unwrap();
        assert!(turned.refused && !turned.full, "{code}");
    }

    let linked = said(br#"{"error":"Read https://peebify.net/help?token=1 before trying again."}"#);
    assert_eq!(linked.error.as_deref(), Some("Read before trying again."), "web addresses are left out");
    assert_eq!(said(&[b'a'; 10]).error, None);
    let failed = with_said(Failure::Error("the server answered 500".into()), Some("Internal server error.".into()));
    assert_eq!(failed, Failure::Error("the server answered 500: Internal server error.".into()));
    assert_eq!(with_said(Failure::Off, Some("Shader sharing is switched off.".into())), Failure::Off);
}

#[test]
fn an_input_layout_names_exactly_its_vertex_shader_and_reads_back_as_the_pack_reads_it() {
    use crate::backend::shaders::download::tests::layout;
    let vs = [7u8; 20];
    let raw = pack::encode(&layout(vs));
    let entry = decode(&encode_entry(KIND_LAYOUT, &raw, &[vs])).unwrap();
    assert_eq!((entry.kind, entry.refs.clone(), entry.pack_bytes()), (KIND_LAYOUT, vec![vs], raw.clone()));
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &raw, &[])), Err(Reject::Refs), "no ref");
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &raw, &[vs, vs])), Err(Reject::Refs), "two refs, even the same one");
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &raw, &[[8; 20]])), Err(Reject::Refs), "another shader");
    let mut long = raw.clone();
    long.resize(pack::MAX_LAYOUT_BYTES + 1, b'A');
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &long, &[vs])), Err(Reject::Size), "larger than any layout");
    let mut spaced = raw.clone();
    spaced[33] = b' ';
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &spaced, &[vs])), Err(Reject::Item), "a semantic name with a space");
    assert_eq!(decode(&encode_entry(KIND_ITEM, &raw, &[vs])), Err(Reject::Item), "a layout isn't a pipeline");
    let compute = pack::encode(&Record::Compute12(ComputePso { root_signature: [1; 20], shader: vs, node_mask: 0, flags: 0 }));
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &compute, &[vs])), Err(Reject::Item), "nor a pipeline a layout");
    assert_eq!(decode(&encode_entry(KIND_LAYOUT, &compute, &[[1; 20], vs])), Err(Reject::Refs));
    let one = &pack::encode(&layout([9; 20]))[..];
    assert!(raw_sizes(KIND_LAYOUT).unwrap().contains(&one.len()));
}

#[test]
fn a_record_is_framed_only_once_all_of_it_is_there() {
    let a = encode_entry(KIND_BLOB, &container(2), &[]);
    assert_eq!(record_len(&a[..10]), Err(HEAD));
    assert_eq!(record_len(&a[..HEAD + 1]), Err(a.len()));
    let mut two = a.clone();
    two.extend(&a);
    assert_eq!(record_len(&two), Ok(a.len()));
}

#[test]
fn every_rule_turns_a_bad_record_away() {
    let blob = container(3);
    let key = key_of(&blob);
    let gz = gzip(&blob);
    assert_eq!(decode(&wire(b'X', &key, blob.len(), &[], &gz)), Err(Reject::Kind));
    assert_eq!(decode(&wire(KIND_BLOB, &key_of(&[]), 0, &[], &gzip(&[]))), Err(Reject::Size));
    assert_eq!(decode(&wire(KIND_BLOB, &key, MAX_BLOB_BYTES + 1, &[], &gz)), Err(Reject::Size));
    assert_eq!(decode(&encode_entry(KIND_BLOB, &vec![0u8; 200_000], &[])), Err(Reject::Ratio));
    assert_eq!(decode(&wire(KIND_BLOB, &key, blob.len(), &[[1; 20]], &gz)), Err(Reject::Refs));
    assert_eq!(decode(&wire(KIND_BLOB, &key, blob.len() + 1, &[], &gz)), Err(Reject::Gzip));
    assert_eq!(decode(&wire(KIND_BLOB, &[7; 20], blob.len(), &[], &gz)), Err(Reject::Key));
    assert_eq!(decode(&encode_entry(KIND_BLOB, b"plain bytes, not a shader at all", &[])), Err(Reject::Container));

    let compute = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [4; 20], node_mask: 0, flags: 0 });
    let item = pack::encode(&compute);
    assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[])), Err(Reject::Refs));
    assert_eq!(decode(&encode_entry(KIND_ITEM, &item, &[[1; 20], [6; 20]])), Err(Reject::Refs), "a ref not in the item");
    let mut tag = item.clone();
    tag[0] = b'x';
    assert_eq!(decode(&encode_entry(KIND_ITEM, &tag, &[[1; 20]])), Err(Reject::Item));
}

#[test]
fn answers_and_errors_become_the_right_state() {
    assert_eq!(status_failure(403, true, None), Failure::Off);
    assert_eq!(status_failure(404, true, None), Failure::Unavailable);
    assert!(matches!(status_failure(404, false, None), Failure::Error(_)));
    for code in [502, 503, 504, 520, 525, 530] {
        assert_eq!(status_failure(code, false, None).state(), State::Offline, "{code}");
    }
    for code in [400, 500, 501, 505, 519, 531] {
        assert_eq!(status_failure(code, true, None).state(), State::Error, "{code}");
    }
    let wait = Duration::from_secs(90);
    assert_eq!(status_failure(429, true, Some(wait)), Failure::Throttled(wait));
    assert_eq!(status_failure(429, true, Some(Duration::ZERO)), Failure::Throttled(SHORTEST_WAIT), "Retry-After: 0");
    assert_eq!(status_failure(503, false, Some(Duration::ZERO)), Failure::Throttled(SHORTEST_WAIT));
    assert_eq!(status_failure(429, false, None), Failure::Throttled(UNSAID_WAIT), "a 429 that doesn't say waits an hour");
    assert_eq!(status_failure(503, false, Some(wait)), Failure::Throttled(wait), "a 503 that says how long");
    assert_eq!(status_failure(429, true, None).state(), State::Waiting);
    assert_eq!(net_failure(true, false, false, "refused".into()), Failure::Offline("refused".into()));
    assert_eq!(net_failure(false, false, false, "bad".into()), Failure::Error("bad".into()));
}

#[test]
fn sharing_the_player_switched_off_is_off_and_sharing_peebify_net_switched_off_is_paused() {
    assert_eq!(switched_off((false, false)), State::Off);
    assert_eq!(switched_off((true, false)), State::Paused);
    assert_eq!(switched_off((false, true)), State::Paused);
    assert_eq!(status_failure(403, true, None).state(), State::Paused, "an index read refused");
    assert_eq!(State::Paused.as_str(), "paused");
    assert_eq!(wait_after(State::Paused, false, 2), (SYNC_EVERY_MS, 2));
}

#[test]
fn a_pause_by_peebify_net_is_logged_once_with_its_reason_until_it_changes() {
    let policy = paused_line(None, PausedBy::Policy).unwrap();
    assert!(policy.contains("policy") && policy.contains("switched off"), "{policy}");
    assert_eq!(paused_line(Some(PausedBy::Policy), PausedBy::Policy), None, "not again on every pass");
    let answered = paused_line(Some(PausedBy::Policy), PausedBy::Server).unwrap();
    assert!(answered.contains("answered"), "{answered}");
    assert_eq!(paused_line(Some(PausedBy::Server), PausedBy::Server), None);
}

#[test]
fn the_watcher_wakes_for_a_policy_change_or_when_the_pc_comes_back_online_after_an_offline_pass() {
    let on = Some((true, true));
    assert!(should_wake(on, (false, false), false, true, true), "peebify.net turned sharing off");
    assert!(should_wake(Some((false, false)), (true, true), false, true, true), "and on again");
    assert!(should_wake(on, (true, true), true, false, true), "back online after an offline pass");
    assert!(!should_wake(on, (true, true), true, true, true), "the server was offline, not the PC");
    assert!(!should_wake(on, (true, true), true, false, false), "still offline");
    assert!(!should_wake(on, (true, true), false, false, true), "online again, but the pass wasn't offline");
    assert!(!should_wake(None, (true, true), false, true, true), "before the first pass");
}

#[test]
fn a_compile_fetches_only_when_asked_for_online_not_held_off_and_not_checked_lately() {
    let now = 1_000_000_000;
    let old = Some(now - 11 * MINUTE_MS);
    assert_eq!(fetch_plan(true, true, false, now, old, true), Some(COMPILE_FETCH));
    assert_eq!(fetch_plan(true, true, false, now, None, true), Some(COMPILE_FETCH), "never checked");
    assert_eq!(fetch_plan(false, true, false, now, old, true), None, "downloading is off");
    assert_eq!(fetch_plan(true, false, false, now, old, true), None, "offline");
    assert_eq!(fetch_plan(true, true, true, now, old, true), None, "peebify.net holds Peebify off");
    assert_eq!(fetch_plan(true, true, false, now, old, false), None, "in the background or before a launch");
    assert_eq!(fetch_plan(true, true, false, now, Some(now - 9 * MINUTE_MS), true), None, "checked lately");

    let at = Instant::now();
    let later = at + Duration::from_secs(30 * 60);
    assert!(!holding_off(State::Synced, later, None, at), "the next pass after a sync is no hold");
    assert!(!holding_off(State::Checking, later, None, at));
    assert!(holding_off(State::Offline, later, None, at));
    assert!(holding_off(State::Error, later, None, at));
    assert!(holding_off(State::Paused, later, None, at));
    assert!(!holding_off(State::Offline, at, None, at + Duration::from_secs(1)), "its retry came");
    assert!(holding_off(State::Synced, later, Some(later), at), "a wait peebify.net asked for");
}

#[test]
fn a_compile_keeps_what_arrived_and_only_the_watcher_announces_it() {
    let arrived = Arrived { entries: 3, blobs: 1, items: 2, layouts: 0 };
    let kept = announce(Caller::Compile, "bd2", arrived, |_| panic!("a compile's fetch announces nothing"));
    assert_eq!(kept, arrived);
    let mut heard = None;
    announce(Caller::Watcher, "bd2", arrived, |a| heard = Some(a));
    assert_eq!(heard, Some(arrived));
    announce(Caller::Watcher, "bd2", Arrived::default(), |_| panic!("nothing arrived"));
}

#[tokio::test]
async fn a_compile_gives_up_on_a_game_whose_turn_is_taken_and_goes_on() {
    let turn = || async { game_turn("cloud-test-turn").lock_owned().await };
    let held = turn().await;
    let go = AtomicBool::new(false);
    let started = Instant::now();
    assert!(capped(Duration::from_millis(100), &go, turn()).await.is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
    let stop = AtomicBool::new(true);
    assert_eq!(capped(Duration::from_secs(60), &stop, std::future::pending::<u8>()).await, None, "Stop ends it");
    drop(held);
    assert!(capped(Duration::from_secs(5), &go, turn()).await.is_some());
}

#[test]
fn a_game_uploads_after_its_download_unless_the_server_could_not_be_read() {
    assert!(upload_after(&Ok(Fetched { finished: true, chosen: 0 })));
    assert!(upload_after(&Ok(Fetched { finished: false, chosen: 3 })), "a download that was stopped");
    assert!(upload_after(&Err(Failure::Error("a segment".into()))));
    assert!(!upload_after(&Err(Failure::Offline("cut".into()))));
    assert!(!upload_after(&Err(Failure::Throttled(Duration::from_secs(60)))));
    assert!(!upload_after(&Err(Failure::Off)));
}

#[test]
fn a_retry_after_is_read_as_seconds_or_a_date_and_kept_within_a_day() {
    let now = chrono::DateTime::parse_from_rfc2822("Wed, 21 Oct 2026 07:28:00 GMT").unwrap().timestamp_millis();
    let with = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, value.parse().unwrap());
        retry_wait(&headers, now)
    };
    assert_eq!(with("120"), Some(Duration::from_secs(120)));
    assert_eq!(with(" 7 "), Some(Duration::from_secs(7)));
    assert_eq!(with("Wed, 21 Oct 2026 07:30:30 GMT"), Some(Duration::from_secs(150)), "an HTTP date");
    assert_eq!(with("Wed, 21 Oct 2026 07:00:00 GMT"), Some(Duration::ZERO), "a date already past");
    assert_eq!(with("999999"), Some(LONGEST_WAIT));
    assert_eq!(with("Fri, 30 Oct 2026 07:28:00 GMT"), Some(LONGEST_WAIT));
    assert_eq!(with("soon"), None);
    assert_eq!(with("-5"), Some(Duration::ZERO), "a negative wait counts as none");
    assert_eq!(retry_wait(&HeaderMap::new(), now), None);
}

#[test]
fn a_pass_where_nothing_synced_waits_longer_each_time_and_any_full_sync_starts_over() {
    let mut failures = 0;
    let mut waits = Vec::new();
    for _ in 0..5 {
        let (ms, next) = wait_after(State::Error, false, failures);
        waits.push(ms / MINUTE_MS);
        failures = next;
    }
    assert_eq!(waits, vec![10, 60, 240, 720, 720]);
    assert_eq!(wait_after(State::Error, true, failures), (SYNC_EVERY_MS, failures), "some games synced: no step");
    assert_eq!(wait_after(State::Offline, false, failures), (OFFLINE_RETRY_MS, failures));
    assert_eq!(wait_after(State::Unavailable, false, failures), (60 * MINUTE_MS, failures));
    assert_eq!(wait_after(State::Synced, false, failures), (SYNC_EVERY_MS, 0));
    assert_eq!(wait_after(State::Error, false, 0).0, 10 * MINUTE_MS);
}

#[test]
fn a_server_wait_holds_every_pass_however_it_was_started_and_an_upload_wait_leaves_downloads_going() {
    let now = Instant::now();
    assert!(should_request(now, None));
    assert!(!should_request(now, Some(now + Duration::from_secs(60))), "a setting changed during the wait");
    assert!(should_request(now + Duration::from_secs(60), Some(now + Duration::from_secs(60))));
    assert!(!upload_ends_pass(&status_failure(429, false, None)), "downloads still run");
    assert!(!upload_ends_pass(&Failure::Error("bad".into())));
    assert!(upload_ends_pass(&Failure::Offline("cut".into())));
    assert!(upload_ends_pass(&Failure::Off));
    assert!(within(INDEX_LIMIT, INDEX_LIMIT - 10, 10));
    assert!(!within(INDEX_LIMIT, INDEX_LIMIT - 10, 11), "an index page longer than the cap is refused");
    assert!(!within(INDEX_LIMIT, 0, u64::MAX));
}

#[test]
fn a_game_turned_off_on_its_own_downloads_nothing_and_is_left_out_when_nothing_else_goes() {
    let installed = ["bd2", "re1999", "arknights"];
    let on = |id: &str| id != "re1999";
    assert_eq!(
        sync_plan(&installed, (true, true), on),
        vec![("bd2", true, true), ("re1999", true, false), ("arknights", true, true)]
    );
    assert_eq!(sync_plan(&installed, (false, true), on), vec![("bd2", false, true), ("arknights", false, true)]);
    assert!(sync_plan(&installed, (false, false), on).is_empty());
}

#[test]
fn the_upload_names_its_game_version_only_when_the_server_would_take_it() {
    assert_eq!(upload_tail(Some("5.1.0")), "upload?version=5.1.0");
    assert_eq!(upload_tail(Some(" 1.2+hotfix ")), "upload?version=1.2%2Bhotfix");
    assert_eq!(upload_tail(Some("1.0 beta")), "upload");
    assert_eq!(upload_tail(Some("")), "upload");
    assert_eq!(upload_tail(Some(&"9".repeat(33))), "upload");
    assert_eq!(upload_tail(None), "upload");
}
