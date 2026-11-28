// ------------ Warm Helper Rules Tests ------------
// The states file and item states, replay outcomes, D3D11 items refused before any device call, the zero pixel
// shader, suspects run alone, the order of a run started again, and hangs.

use super::*;
use crate::shaders::dxbc::tests::{container, element, program, rdef, sig_chunk, wrap};

#[test]
fn the_header_round_trips_and_anything_else_is_turned_down() {
    let mut file = header(42, 3).to_vec();
    file.extend([State::Created as u8, State::Refused as u8, State::Waiting as u8]);
    assert_eq!(states_of(&file, 42, 3), Some(&[2u8, 3, 0][..]));
    assert_eq!(states_of(&file, 43, 3), None, "another process wrote it");
    assert_eq!(states_of(&file, 42, 4), None, "another pack");
    assert_eq!(states_of(&file[..file.len() - 1], 42, 3), None, "truncated");
    assert_eq!(states_of(&file[..10], 42, 3), None, "cut inside the header");
    let mut longer = file.clone();
    longer.push(0);
    assert_eq!(states_of(&longer, 42, 3), None, "the wrong size");
    let mut foreign = file.clone();
    foreign[0] = b'X';
    assert_eq!(states_of(&foreign, 42, 3), None, "another magic");
    let mut newer = file.clone();
    newer[8] = 2;
    assert_eq!(states_of(&newer, 42, 3), None, "another layout");
    assert_eq!(states_of(&header(7, 0), 7, 0), Some(&[][..]), "an empty pack");
    assert_eq!(writer(&file), Some(42));
    assert_eq!(writer(&file[..15]), None, "cut before the process id ends");
}

#[test]
fn an_item_moves_from_waiting_through_running_to_one_final_state() {
    use State::*;
    let byte = |s: State| s as u8;
    assert!(Running.may_follow(byte(Waiting)) && Left.may_follow(byte(Waiting)));
    assert!(!Created.may_follow(byte(Waiting)), "an item is running before it ends");
    for end in [Created, Refused, Unbuildable, Hung, Left, Suspect, Starved, Unsupported] {
        assert!(end.may_follow(byte(Running)), "{end:?}");
        for next in [Waiting, Running, Created, Refused, Unbuildable, Hung, Left, Suspect, Starved, Unsupported] {
            assert!(!next.may_follow(byte(end)), "{end:?} is final, not {next:?}");
        }
    }
    assert!(!Running.may_follow(byte(Running)) && !Waiting.may_follow(byte(Running)));
    assert!(!Running.may_follow(99), "an unknown byte stays as it is");
    for value in 0..State::COUNT as u8 {
        assert_eq!(State::from_byte(value).map(|s| s as u8), Some(value));
    }
    assert_eq!(State::from_byte(State::COUNT as u8), None);
}

#[test]
fn each_replay_outcome_has_its_state_and_reason() {
    assert_eq!(Replay::Created.state(), State::Created);
    assert_eq!(Replay::Created.failure(), None);
    let refused = Replay::Refused(Reason::Pipeline, 0x8007_0057);
    assert_eq!((refused.state(), refused.failure()), (State::Refused, Some((Reason::Pipeline, 0x8007_0057))));
    let unbuilt = Replay::Unbuildable(Reason::Link, 0);
    assert_eq!((unbuilt.state(), unbuilt.failure()), (State::Unbuildable, Some((Reason::Link, 0))));
    let unblendable = Replay::Unbuildable(Reason::Unsupported, 0x8007_0057);
    assert_eq!(unblendable.state(), State::Unsupported, "this GPU can't build it at all");
    assert_eq!(unblendable.failure(), Some((Reason::Unsupported, 0x8007_0057)));
    assert_eq!(Replay::turned_down(Reason::Pipeline, 0x8007_0057), refused);
    let starved = Replay::turned_down(Reason::Pipeline, 0x8007_000e);
    assert_eq!(starved, Replay::Starved(Reason::Pipeline, 0x8007_000e), "out of memory is not a refusal");
    assert_eq!((starved.state(), starved.failure()), (State::Starved, Some((Reason::Pipeline, 0x8007_000e))));
    for reason in Reason::ALL {
        assert_eq!(Reason::from_code(reason.code()), Some(reason));
    }
    assert_eq!(Reason::from_code("nothing"), None);
}

#[test]
fn a_d3d11_item_peebify_cannot_build_is_named_before_any_device_call() {
    let vs = container(1, &[element("POSITION", 0, 0, 0, 0x7)], &[element("SV_Position", 0, 1, 0, 0xf)]);
    let ps = container(0, &[element("SV_Position", 0, 1, 0, 0xf)], &[element("SV_Target", 0, 64, 0, 0xf)]);
    let needs_uv = container(
        0,
        &[element("SV_Position", 0, 1, 0, 0xf), element("TEXCOORD", 0, 0, 1, 0x3)],
        &[element("SV_Target", 0, 64, 0, 0xf)],
    );
    let cs = container(5, &[], &[]);
    let junk = vec![7u8; 40];
    let pack: Vec<(Key, Vec<u8>)> =
        [vs, ps, needs_uv, cs, junk].into_iter().zip(1u8..).map(|(bytes, k)| ([k; 20], bytes)).collect();
    let blob = |key: &Key| pack.iter().find(|(k, _)| k == key).map(|(_, bytes)| bytes.as_slice());
    let check = |item: Record| d3d11_item(&item, blob).err();
    let (vs, ps, uv, cs, junk, gone) = ([1; 20], [2; 20], [3; 20], [4; 20], [5; 20], [9; 20]);

    assert!(matches!(d3d11_item(&Record::Pixel { vs, ps }, blob), Ok(D3d11::Draw(_, Some(_)))));
    assert!(matches!(d3d11_item(&Record::Vertex { vs }, blob), Ok(D3d11::Draw(_, None))));
    assert!(matches!(d3d11_item(&Record::Compute { cs }, blob), Ok(D3d11::Dispatch(_))));
    assert_eq!(check(Record::Vertex { vs: gone }), Some(Reason::Blob), "missing blob");
    assert_eq!(check(Record::Pixel { vs, ps: gone }), Some(Reason::Blob));
    assert_eq!(check(Record::Vertex { vs: ps }), Some(Reason::Stage), "stage mismatch");
    assert_eq!(check(Record::Pixel { vs, ps: vs }), Some(Reason::Stage));
    assert_eq!(check(Record::Compute { cs: vs }), Some(Reason::Stage));
    assert_eq!(check(Record::Pixel { vs, ps: uv }), Some(Reason::Link), "link mismatch");
    assert_eq!(check(Record::Vertex { vs: junk }), Some(Reason::Format));
    assert_eq!(check(Record::Other { tag: b'z', payload: &[] }), Some(Reason::Record));
    assert!(matches!(d3d11_item(&Record::Pixel { vs: NONE, ps: uv }, blob), Ok(D3d11::Fed(_))));
    assert_eq!(check(Record::Pixel { vs: NONE, ps: vs }), Some(Reason::Stage));

    let input = vec![InputElement { name: "POSITION".into(), semantic_index: 0, format: 6, slot: 2, offset: 0, class: 0, step: 0 }];
    let laid = |vs: Key| Record::Layout11(Box::new(crate::shaders::pack::Layout11 { vs, input: input.clone() }));
    assert!(matches!(d3d11_item(&laid(vs), blob), Ok(D3d11::Laid(_, ref read)) if *read == input));
    assert_eq!(check(laid(ps)), Some(Reason::Stage), "a layout names a vertex shader");
    assert_eq!(check(laid(gone)), Some(Reason::Blob));
}

#[test]
fn geometry_tessellation_and_class_linkage_are_checked_before_any_device_call() {
    let point = [element("SV_Position", 0, 1, 0, 0xf), element("TEXCOORD", 0, 0, 1, 0x3)];
    let shader = |kind: u32, tokens: &[u32], uav: bool| {
        let mut chunks = vec![
            (b"ISGN", sig_chunk(&point, false)),
            (b"OSGN", sig_chunk(&point, false)),
            (b"SHEX", program(kind, 0x50, tokens)),
        ];
        if uav {
            chunks.push((b"RDEF", rdef(&[(dxbc::bind::UAV_TYPED, 4, 0, 0)])));
        }
        wrap(&chunks)
    };
    let hull = [0x0100_0093 | (3 << 11), 0x0100_0094 | (3 << 11), 0x0100_0095 | (2 << 11)];
    let domain = |points: u32, domain: u32| [0x0100_0093 | (points << 11), 0x0100_0095 | (domain << 11)];
    let pack: Vec<(Key, Vec<u8>)> = [
        shader(2, &[0x0100_005d | (primitive::TRIANGLE << 11)], false),
        shader(2, &[0x0100_005d | (10 << 11)], false),
        shader(3, &hull, false),
        shader(4, &domain(3, 2), false),
        shader(4, &domain(4, 2), false),
        shader(4, &domain(3, 3), false),
        shader(4, &domain(3, 2), true),
        shader(0, &[0x0300_0092, 0, 0], false),
    ]
    .into_iter()
    .zip(1u8..)
    .map(|(bytes, k)| ([k; 20], bytes))
    .collect();
    let blob = |key: &Key| pack.iter().find(|(k, _)| k == key).map(|(_, bytes)| bytes.as_slice());
    let check = |item: Record| d3d11_item(&item, blob).err();
    let (gs, patch_gs, hs, ds, ds_four, ds_quad, ds_uav, linked) =
        ([1; 20], [2; 20], [3; 20], [4; 20], [5; 20], [6; 20], [7; 20], [8; 20]);

    assert!(matches!(d3d11_item(&Record::Geometry { gs }, blob), Ok(D3d11::Geometry(_, primitive::TRIANGLE))));
    assert_eq!(check(Record::Geometry { gs: patch_gs }), Some(Reason::Stage), "a patch input can't be drawn");
    assert!(matches!(d3d11_item(&Record::Tessellation { hs, ds }, blob), Ok(D3d11::Tessellation(_, _, 3))));
    assert_eq!(check(Record::Tessellation { hs, ds: ds_four }), Some(Reason::Link), "control points differ");
    assert_eq!(check(Record::Tessellation { hs, ds: ds_quad }), Some(Reason::Link), "domains differ");
    assert_eq!(check(Record::Tessellation { hs, ds: ds_uav }), Some(Reason::Uav));
    assert_eq!(check(Record::Tessellation { hs: ds, ds: hs }), Some(Reason::Stage));
    assert_eq!(check(Record::Pixel { vs: NONE, ps: linked }), Some(Reason::Linkage));
}

#[test]
fn only_an_amd_card_draws_a_vertex_shader_that_reads_no_vertex_buffer_with_a_zero_pixel_shader() {
    let position = element("SV_Position", 0, 1, 0, 0xf);
    let vertex_id = element("SV_VertexID", 0, 6, 0, 0x1);
    let free = container(1, &[vertex_id.clone()], &[position.clone()]);
    let bare = container(1, &[], &[position.clone()]);
    let buffered = container(1, &[vertex_id.clone(), element("POSITION", 0, 0, 1, 0x7)], &[position]);
    let no_position = container(1, &[vertex_id], &[element("TEXCOORD", 0, 0, 0, 0x3)]);
    let vs = |bytes: &[u8]| zero_pixel_behind(AMD_VENDOR_ID, &Container::parse(bytes).unwrap());
    assert!(vs(&free) && vs(&bare), "system values alone, or no input at all");
    assert!(!vs(&buffered), "a vertex shader that reads a vertex buffer is never drawn on a made-up layout");
    assert!(!vs(&no_position), "nothing to rasterize");
    for nvidia_or_other in [0x10de, 0x8086, 0] {
        assert!(!zero_pixel_behind(nvidia_or_other, &Container::parse(&free).unwrap()), "{nvidia_or_other:#x}");
        assert!(!zero_pixel_behind_layout(nvidia_or_other, &Container::parse(&buffered).unwrap()));
    }
    let laid = |bytes: &[u8]| zero_pixel_behind_layout(AMD_VENDOR_ID, &Container::parse(bytes).unwrap());
    assert!(laid(&buffered) && laid(&free), "a recorded layout feeds the vertex buffer it reads");
    assert!(!laid(&no_position));
}

#[cfg(all(windows, feature = "shader-warm"))]
#[test]
fn the_zero_pixel_shader_compiles_reads_nothing_and_follows_any_vertex_shader_that_writes_a_position() {
    let bytes = dxbc::compile(ZERO_PIXEL_HLSL, c"ps_5_0").unwrap();
    let ps = Container::parse(&bytes).unwrap();
    assert_eq!((ps.stage(), ps.inputs().len(), ps.outputs().len()), (Stage::Pixel, 0, 1));
    let vs = container(1, &[element("SV_VertexID", 0, 6, 0, 0x1)], &[element("SV_Position", 0, 1, 0, 0xf)]);
    assert!(dxbc::links(&Container::parse(&vs).unwrap().outputs(), &ps.inputs(), Stage::Pixel));
}

#[test]
fn suspects_run_one_at_a_time_and_alone_before_the_other_workers_start() {
    assert!(!isolating(0, 0), "nothing to isolate");
    assert!(isolating(0, 2) && isolating(2, 2), "until the first item after them is taken");
    assert!(!isolating(3, 2));
    assert_eq!(batch_len(false, 0, 2), 1, "an isolated D3D11 item is confirmed on its own");
    assert_eq!(batch_len(false, 2, 2), D3D11_BATCH);
    assert_eq!(batch_len(false, 0, 0), D3D11_BATCH);
    assert_eq!(batch_len(true, 9, 0), 1, "a D3D12 create is its own confirmation");
}

#[test]
fn a_run_started_again_takes_the_first_packs_items_in_the_order_it_is_given_each_once() {
    let bytes = encode_order(&[4, 0, 2]);
    assert_eq!(bytes.len(), 8 + 4 + 12);
    assert_eq!(order_of(&bytes, 5), Some(vec![4, 0, 2]));
    assert_eq!(order_of(&bytes, 4), None, "an index past the pack's items");
    assert_eq!(order_of(&encode_order(&[1, 1]), 5), None, "an item named twice");
    assert_eq!(order_of(&bytes[..bytes.len() - 1], 5), None, "truncated");
    let mut longer = bytes.clone();
    longer.extend([0; 4]);
    assert_eq!(order_of(&longer, 5), None, "more indices than it counts");
    assert_eq!(order_of(b"PEEBWARM", 5), None, "another file");
    assert_eq!(order_of(&encode_order(&[]), 0), Some(Vec::new()));
}

#[test]
fn an_item_hangs_after_a_minute_but_is_only_left_once_a_stop_is_under_way() {
    use Verdict::*;
    use Watched::*;
    assert_eq!(verdict(Items, 1_000, 1_000 + HUNG_MS, None, HUNG_MS), Fine);
    assert_eq!(verdict(Items, 1_000, 1_001 + HUNG_MS, None, HUNG_MS), Hung);
    assert_eq!(verdict(Items, 1_000, 3_500, Some(2_000), HUNG_MS), Fine, "2s after the stop");
    assert_eq!(verdict(Items, 1_000, 4_001, Some(2_000), HUNG_MS), Left, "stuck past the stop's grace is left, not hung");
    assert_eq!(verdict(Items, 5_000, 6_500, Some(2_000), HUNG_MS), Fine, "an item begun after the stop gets its own grace");
    assert_eq!(verdict(Items, 0, 10 * HUNG_MS, Some(10 * HUNG_MS - 100), HUNG_MS), Fine);
    assert_eq!(verdict(Device, 0, HUNG_MS * 2, None, HUNG_MS), Fine, "a device may take longer than an item");
    assert_eq!(verdict(Device, 0, DEVICE_MS + 1, None, HUNG_MS), NoDevice);
    assert_eq!(verdict(Device, 0, 9_000, Some(5_000), HUNG_MS), Left);
    assert_eq!(verdict(Closing, 0, DEVICE_MS, None, HUNG_MS), Fine, "a device may take a while to close");
    assert_eq!(verdict(Closing, 0, DEVICE_MS + 1, None, HUNG_MS), Left, "closing never fails the run");
    assert_eq!(verdict(Closing, 0, 9_000, Some(5_000), HUNG_MS), Left);
}

#[test]
fn a_commit_is_marked_every_thousand_items_or_one_in_a_hundred_at_the_first_item_not_yet_final() {
    assert_eq!((mark_every(0), mark_every(100_000), mark_every(250_000)), (1000, 1000, 2500));
    use State::*;
    let byte = |states: &[State]| states.iter().map(|s| *s as u8).collect::<Vec<u8>>();
    assert_eq!(first_unfinished(&byte(&[Created, Refused, Left, Unsupported])), 4, "all final");
    assert_eq!(first_unfinished(&byte(&[Created, Running, Created, Waiting])), 1, "a gap stops it");
    assert_eq!(first_unfinished(&byte(&[Created, Created, Waiting])), 2);
    assert_eq!(first_unfinished(&[2, 99, 2]), 1, "an unknown byte isn't trusted");
    assert_eq!(first_unfinished(&[]), 0);
    assert!(COMMIT_UNSEEN_EXIT != AGILITY_FAILED_EXIT && COMMIT_UNSEEN_EXIT != ADAPTER_MISSING_EXIT);
}

#[test]
fn a_seat_whose_worker_never_got_going_hands_its_turn_to_the_next_one() {
    assert!(admitted(0, 1, &[]) && !admitted(1, 1, &[]));
    assert!(admitted(1, 1, &[0]), "the only allowed worker has no device");
    assert!(!admitted(2, 1, &[0]), "only one seat moves up");
    assert!(admitted(3, 2, &[0, 2]) && !admitted(4, 2, &[0, 2]));
    assert!(!admitted(1, 1, &[3]), "a seat above the turn line changes nothing below it");
}

#[test]
fn the_watchdog_clock_leaves_out_a_suspended_gap() {
    let mut clock = 0;
    let started = clock;
    for _ in 0..50 {
        clock = advance(clock, PASS_MS);
    }
    clock = advance(clock, 10_000);
    assert_eq!(clock, 5_000, "a 10s gap between passes is a pause");
    for _ in 0..500 {
        clock = advance(clock, PASS_MS);
    }
    assert_eq!(verdict(Watched::Items, started, clock, None, HUNG_MS), Verdict::Fine, "55s busy, not 65s");
    assert_eq!(advance(clock, PAUSE_GAP_MS), clock + PAUSE_GAP_MS, "a slow pass still counts");
}

#[test]
fn a_run_replaces_eight_hung_workers_and_ends_as_hung_at_the_ninth() {
    for replaced in 0..MAX_REPLACEMENTS {
        assert_eq!(after_hang(replaced, true), AfterHang::Replace);
    }
    assert_eq!(after_hang(MAX_REPLACEMENTS, true), AfterHang::End);
    assert_eq!(after_hang(0, false), AfterHang::Carry, "nothing left for a new worker");
    assert_eq!(after_hang(MAX_REPLACEMENTS, false), AfterHang::Carry);
}

#[test]
fn a_d3d11_batch_counts_only_once_confirmed_and_a_lost_device_leaves_it_suspect() {
    let mut batch = Batch::default();
    assert_eq!(batch.submit(4, Replay::Created), None);
    let refused = Replay::Refused(Reason::Shader, 0x8007_000e);
    assert_eq!(batch.submit(5, refused), Some((5, refused)), "a refusal is settled at once");
    let unbuilt = Replay::Unbuildable(Reason::Layout, 1);
    assert_eq!(batch.submit(6, unbuilt), Some((6, unbuilt)));
    assert_eq!(batch.submit(9, Replay::Created), None);
    assert_eq!((batch.len(), batch.items()), (2, &[4, 9][..]));
    assert_eq!(batch.confirm(false), (vec![4, 9], State::Created));
    assert!(batch.is_empty());
    batch.submit(10, Replay::Created);
    batch.submit(11, Replay::Created);
    let (lost, to) = batch.confirm(true);
    assert_eq!((lost, to), (vec![10, 11], State::Suspect), "never refused, so never kept out for good");
    assert!(State::Suspect.may_follow(State::Running as u8));
    assert_eq!(batch.confirm(false), (Vec::new(), State::Created));
}

fn parse(args: &[&str], logical: usize) -> Result<Options, String> {
    options(args.iter().map(|a| a.to_string()), logical)
}

#[test]
fn the_warm_reads_its_command_line_with_defaults_for_what_the_launcher_leaves_out() {
    let base = ["--pack", "w.pack", "--states", "s.bin"];
    let plain = parse(&base, 16).unwrap();
    assert_eq!((plain.threads, plain.memory_mb, plain.isolate, plain.sdk_version), (14, 0, 0, 0));
    assert_eq!((plain.priority, plain.adapter, plain.parent), (Priority::BelowNormal, None, None));
    assert_eq!((plain.stop_event, plain.adapter_ids), (None, None));
    let full = [
        &base[..],
        &["--threads", "64", "--memory-mb", "8192", "--isolate", "3", "--priority", "idle", "--adapter", "1a2b"],
        &["--adapter-id", "10de:2b85:1431196e", "--parent", "77", "--sdk-version", "616", "--stop-event", "Local\\stop"],
    ]
    .concat();
    let read = parse(&full, 16).unwrap();
    assert_eq!((read.threads, read.memory_mb, read.isolate), (16, 8192, 3), "threads stay within the processors");
    assert_eq!((read.priority, read.adapter, read.parent), (Priority::Idle, Some(0x1a2b), Some(77)));
    assert_eq!(read.adapter_ids, Some((0x10de, 0x2b85, 0x1431_196e)));
    assert_eq!(parse(&[&base[..], &["--adapter-id", "10de"]].concat(), 8).unwrap_err(), "bad --adapter-id");
    assert_eq!(parse(&[&base[..], &["--adapter-id", "10de:2b85"]].concat(), 8).unwrap_err(), "bad --adapter-id");
    assert_eq!(read.sdk_version, 616);
    assert_eq!(read.stop_event.as_deref(), Some("Local\\stop"));
    assert_eq!(parse(&[&base[..], &["--priority", "normal"]].concat(), 2).unwrap().priority, Priority::Normal);
    assert_eq!(parse(&base, 2).unwrap().threads, 1, "never no thread");
    assert_eq!(parse(&[&base[..], &["--memory-mb", "lots"]].concat(), 8).unwrap_err(), "bad --memory-mb");
    assert_eq!(parse(&[&base[..], &["--memory-mb"]].concat(), 8).unwrap_err(), "--memory-mb needs a value");
    assert_eq!(parse(&["--pack", "w.pack"], 8).unwrap_err(), "--states is required");
    assert_eq!(parse(&[&base[..], &["--fast"]].concat(), 8).unwrap_err(), "unknown argument --fast");
    assert_eq!(plain.hung_ms, HUNG_MS, "a minute unless the launcher raises it");
    assert_eq!(parse(&[&base[..], &["--hung-ms", "240000"]].concat(), 8).unwrap().hung_ms, 240_000);
    assert_eq!(parse(&[&base[..], &["--hung-ms", "5"]].concat(), 8).unwrap().hung_ms, HUNG_MS, "never below it");
    assert_eq!(plain.ags, None, "a plain device unless AGS is asked for");
    assert!(!plain.no_flush, "D3DSCache flushes as usual unless asked");
    assert_eq!(plain.order, None, "the whole pack unless an order is given");
    let ordered = parse(&[&base[..], &["--order", "o.bin", "--eased", "2"]].concat(), 8).unwrap();
    assert_eq!((ordered.order, ordered.eased), (Some(PathBuf::from("o.bin")), 2));
    assert_eq!(plain.eased, 0, "every worker takes items unless the run is eased");
    assert!(parse(&[&base[..], &["--no-flush", "--threads", "4"]].concat(), 8).unwrap().no_flush);
}

#[test]
fn the_ags_dll_and_app_name_go_together_and_the_engine_name_is_optional() {
    let base = ["--pack", "w.pack", "--states", "s.bin"];
    let both = [&base[..], &["--ags-dll", "game/amd_ags_x64.dll", "--ags-app", "Client"]].concat();
    let read = parse(&both, 8).unwrap().ags.unwrap();
    assert_eq!((read.dll, read.app.as_str()), (PathBuf::from("game/amd_ags_x64.dll"), "Client"));
    assert_eq!(read.engine, "", "no engine name unless one is given");
    let engine = [&both[..], &["--ags-engine", "UnrealEngine4.26"]].concat();
    assert_eq!(parse(&engine, 8).unwrap().ags.unwrap().engine, "UnrealEngine4.26");
    let alone = "--ags-dll and --ags-app go together";
    assert_eq!(parse(&[&base[..], &["--ags-dll", "a.dll"]].concat(), 8).unwrap_err(), alone);
    assert_eq!(parse(&[&base[..], &["--ags-app", "Client"]].concat(), 8).unwrap_err(), alone);
    assert_eq!(parse(&[&base[..], &["--ags-dll", "a.dll", "--ags-app", ""]].concat(), 8).unwrap_err(), alone);
    assert_eq!(parse(&[&base[..], &["--ags-engine", "Unity"]].concat(), 8).unwrap().ags, None);
    assert_eq!(parse(&[&base[..], &["--ags-app"]].concat(), 8).unwrap_err(), "--ags-app needs a value");
}

#[test]
fn only_ags_6_up_to_its_known_minor_version_is_used_and_only_a_registered_app_counts() {
    let packed = |major: i32, minor: i32, patch: i32| (major << 22) | (minor << 12) | patch;
    assert_eq!(ags_version(packed(6, 2, 0)), (6, 2));
    assert!(ags_known(packed(6, 0, 1)) && ags_known(packed(6, 2, 0)) && ags_known(packed(6, 3, 0)));
    assert!(!ags_known(packed(6, 4, 0)), "a newer minor version may lay its structures out otherwise");
    assert!(!ags_known(packed(5, 4, 2)) && !ags_known(packed(7, 0, 0)) && !ags_known(0));
    assert!(ags_registered(0b1000) && ags_registered(0xffff_ffff));
    assert!(!ags_registered(0b0111), "intrinsics and markers without app registration");
    assert_eq!(AGS_UNSPECIFIED_VERSION, 0xFFFF_AD00);
}

#[test]
fn only_the_ags_build_peebify_ships_is_trusted() {
    let byte = |at: usize| u8::from_str_radix(&AGS_SHA256[at..at + 2], 16).unwrap();
    let pinned: Vec<u8> = (0..AGS_SHA256.len()).step_by(2).map(byte).collect();
    assert_eq!(pinned.len(), 32);
    assert!(ags_trusted(&pinned));
    let mut changed = pinned.clone();
    changed[31] ^= 1;
    assert!(!ags_trusted(&changed), "one changed byte");
    assert!(!ags_trusted(&pinned[..31]) && !ags_trusted(&[]), "a cut digest");
}

#[cfg(windows)]
#[test]
fn the_file_keeps_each_store_and_reads_back_only_for_its_own_run() {
    let dir = std::env::temp_dir().join(format!("peebify-warm-states-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("states.bin");
    let file = StatesFile::create(&path, 77, 4).unwrap();
    assert!(file.set(0, State::Running) && file.set(0, State::Created));
    assert!(file.set(1, State::Running) && file.set(1, State::Refused));
    assert!(file.set(2, State::Running));
    assert!(!file.set(0, State::Refused), "a final state stays");
    assert!(!file.set(4, State::Running), "past the last item");
    assert_eq!(file.get(2), Some(State::Running as u8));
    let live = read(&path, 77, 4).unwrap();
    assert_eq!(live, vec![2, 3, 1, 0], "readable while the helper runs");
    drop(file);
    assert_eq!(read(&path, 77, 4), Some(vec![2, 3, 1, 0]), "and after it ends");
    assert_eq!(read(&path, 78, 4), None, "another process");
    assert_eq!(read(&path, 77, 5), None, "another item count");
    assert_eq!(read(&dir.join("missing.bin"), 77, 4), None);
    let _ = std::fs::remove_dir_all(&dir);
}
