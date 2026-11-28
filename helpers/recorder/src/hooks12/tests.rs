// ------------ Direct3D 12 Hooks Tests ------------
// What a pipeline, root signature or ray tracing state object saves or skips, fixed state in classic form, keys
// never handed over twice, stalls and the runtime line.

use std::ffi::CString;
use super::*;
use super::tables::runtime_line;

fn element(name: &CString) -> InputElementDesc {
    InputElementDesc { name: name.as_ptr(), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 }
}

fn kind_of<T>(result: Result<T, Skip>) -> Option<usize> {
    result.err().map(|Skip(kind, _)| kind)
}

fn add(stream: &mut Vec<u8>, kind: u32, data: &[u8], align: usize) {
    stream.extend_from_slice(&kind.to_le_bytes());
    stream.resize(stream.len() + align.max(4) - 4, 0);
    stream.extend_from_slice(data);
    stream.resize(stream.len().div_ceil(8) * 8, 0);
}

#[test]
fn a_semantic_name_too_long_to_read_back_skips_the_pipeline_instead_of_storing_it() {
    let long = CString::new("A".repeat(200)).unwrap();
    let fits = CString::new("B".repeat(MAX_NAME)).unwrap();
    let read = unsafe { input_layout([element(&fits)].as_ptr(), 1) };
    assert_eq!(read.ok().map(|input| input[0].name.len()), Some(MAX_NAME));
    assert_eq!(kind_of(unsafe { input_layout([element(&fits), element(&long)].as_ptr(), 2) }), Some(SKIP_UNSUPPORTED));
    assert_eq!(kind_of(unsafe { input_layout([element(&fits)].as_ptr(), MAX_ELEMENTS as u32 + 1) }), Some(SKIP_UNSUPPORTED));
    let mut nameless = element(&fits);
    nameless.name = core::ptr::null();
    assert_eq!(kind_of(unsafe { input_layout([nameless].as_ptr(), 1) }), Some(SKIP_UNREADABLE));
    assert_eq!(kind_of(unsafe { input_layout(core::ptr::null(), 1) }), Some(SKIP_UNREADABLE));
    assert!(unsafe { input_layout(core::ptr::null(), 0) }.is_ok_and(|input| input.is_empty()));
}

#[test]
fn short_fixed_state_is_a_skip_and_a_well_formed_stream_reads_unchanged() {
    assert_eq!(kind_of(exact::<4>(&[1, 2, 3])), Some(SKIP_UNREADABLE));
    assert_eq!(exact::<2>(&[1, 2, 3]).ok(), Some([1, 2]));
    assert_eq!(length_in(&[0; 12]), 0);

    let (blend, rasterizer) = ([7u8; d3d12::BLEND_BYTES], [8u8; d3d12::RASTERIZER_BYTES]);
    let mut depth = vec![9u8; d3d12::DEPTH_STENCIL_BYTES];
    depth.extend(0u32.to_le_bytes());
    let mut stream = Vec::new();
    add(&mut stream, sub::BLEND, &blend, 4);
    add(&mut stream, sub::RASTERIZER, &rasterizer, 4);
    add(&mut stream, sub::DEPTH_STENCIL1, &depth, 4);
    add(&mut stream, sub::TOPOLOGY, &3u32.to_le_bytes(), 4);
    let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
    let Ok(Streamed::Graphics(pso)) = (unsafe { stream_of(&desc) }) else { panic!("a graphics pipeline") };
    assert_eq!((pso.blend, pso.rasterizer, pso.depth_stencil), (blend, rasterizer, [9u8; d3d12::DEPTH_STENCIL_BYTES]));
    assert_eq!((pso.topology, pso.root_signature, pso.shaders), (3, NONE, [NONE; 5]));

    let cut = StreamDesc { size: stream.len() - 4, stream: stream.as_ptr().cast() };
    assert_eq!(kind_of(unsafe { stream_of(&cut) }), Some(SKIP_UNREADABLE));
}

#[test]
fn newer_fixed_state_is_kept_in_its_nearest_classic_form_while_stream_output_is_still_skipped() {
    let mut bounded = vec![9u8; d3d12::DEPTH_STENCIL_BYTES];
    bounded.extend(1u32.to_le_bytes());
    let mut rasterizer = d3d12::default_rasterizer();
    rasterizer[12..16].copy_from_slice(&1.5f32.to_bits().to_le_bytes());
    let mut stream = Vec::new();
    add(&mut stream, sub::DEPTH_STENCIL1, &bounded, 4);
    add(&mut stream, sub::RASTERIZER1, &rasterizer, 4);
    let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
    let Ok(Streamed::Graphics(pso)) = (unsafe { stream_of(&desc) }) else { panic!("recorded, not skipped") };
    assert_eq!(pso.depth_stencil, [9u8; d3d12::DEPTH_STENCIL_BYTES], "the depth bounds test is left off");
    assert_eq!(&pso.rasterizer[12..16], &2i32.to_le_bytes(), "the depth bias is rounded");

    let mut output = Vec::new();
    let mut entries = vec![0u8; 32];
    entries[8] = 1;
    add(&mut output, sub::STREAM_OUTPUT, &entries, 8);
    let desc = StreamDesc { size: output.len(), stream: output.as_ptr().cast() };
    assert_eq!(kind_of(unsafe { stream_of(&desc) }), Some(SKIP_UNSUPPORTED));
    let mut views = Vec::new();
    add(&mut views, sub::VIEW_INSTANCING, &[[2u8, 0, 0, 0], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4]].concat(), 8);
    let desc = StreamDesc { size: views.len(), stream: views.as_ptr().cast() };
    assert_eq!(kind_of(unsafe { stream_of(&desc) }), Some(SKIP_UNSUPPORTED));
}

#[test]
fn a_serialized_root_signature_in_a_stream_is_read_instead_of_ending_the_pipeline() {
    let mut stream = Vec::new();
    add(&mut stream, sub::SERIALIZED_ROOT_SIGNATURE, &[0u8; 16], 8);
    add(&mut stream, sub::TOPOLOGY, &3u32.to_le_bytes(), 4);
    let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
    assert_eq!(kind_of(unsafe { stream_of(&desc) }), Some(SKIP_UNREADABLE), "an empty blob, not an unknown subobject");
}

#[test]
fn a_root_signature_address_used_again_never_hands_over_the_old_key() {
    let (early, reused) = (0x7000_1000usize, 0x7000_2000usize);
    assert_eq!(kind_of(root_key(early as *mut c_void)), Some(SKIP_BEFORE_RECORDER));
    remember_root(reused, Ok([4; 20]));
    assert_eq!(root_key(reused as *mut c_void).ok(), Some([4; 20]));
    remember_root(reused, Err(Refused::Full));
    assert_eq!(kind_of(root_key(reused as *mut c_void)), Some(SKIP_QUEUE_FULL));
    remember_root(reused, Err(Refused::Invalid));
    assert_eq!(kind_of(root_key(reused as *mut c_void)), Some(SKIP_UNREADABLE));
    assert_eq!(root_key(core::ptr::null_mut()).ok(), Some(NONE));
}

#[test]
fn a_ray_tracing_state_object_is_read_subobject_by_subobject() {
    let (config, shader_config, depth) = (4u32, [32u32, 8], 2u32);
    let (group, hit, raygen) = (wide("HitGroup"), wide("Hit"), wide("RayGen"));
    let names = [group.as_ptr(), raygen.as_ptr()];
    let hit_group = HitGroupDesc {
        kind: 0,
        export: group.as_ptr(),
        any_hit: core::ptr::null(),
        closest_hit: hit.as_ptr(),
        intersection: core::ptr::null(),
    };
    let mut parts = vec![
        StateSubobject { kind: state::CONFIG, desc: (&config as *const u32).cast() },
        StateSubobject { kind: state::SHADER_CONFIG, desc: shader_config.as_ptr().cast() },
        StateSubobject { kind: state::HIT_GROUP, desc: (&hit_group as *const HitGroupDesc).cast() },
        StateSubobject { kind: state::PIPELINE_CONFIG, desc: (&depth as *const u32).cast() },
        StateSubobject { kind: state::ASSOCIATION, desc: core::ptr::null() },
    ];
    let association = AssociationDesc { subobject: unsafe { parts.as_ptr().add(1) }, count: 2, exports: names.as_ptr() };
    parts[4].desc = (&association as *const AssociationDesc).cast();
    let desc = StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: parts.len() as u32, subobjects: parts.as_ptr() };
    let object = unsafe { state_of(&desc, None) }.ok().expect("a state object");
    assert_eq!(object.subobjects[0], Subobject::Config(4));
    assert_eq!(object.subobjects[1], Subobject::ShaderConfig { payload: 32, attributes: 8 });
    assert_eq!(
        object.subobjects[2],
        Subobject::HitGroup(HitGroup {
            kind: 0,
            export: "HitGroup".into(),
            any_hit: None,
            closest_hit: Some("Hit".into()),
            intersection: None,
        })
    );
    assert_eq!(object.subobjects[4], Subobject::Association { subobject: 1, exports: vec!["HitGroup".into(), "RayGen".into()] });
    assert_eq!(StateObject::decode(&object.encode()), Some(object.clone()), "what is read is a record that reads back");

    let outside = AssociationDesc { subobject: (&parts[0] as *const StateSubobject).wrapping_add(9), count: 0, exports: core::ptr::null() };
    parts[4].desc = (&outside as *const AssociationDesc).cast();
    let desc = StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: parts.len() as u32, subobjects: parts.as_ptr() };
    assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
    let graph = StateObjectDesc { kind: 4, count: 0, subobjects: core::ptr::null() };
    assert_eq!(kind_of(unsafe { state_of(&graph, None) }), Some(SKIP_UNSUPPORTED), "a work graph");
    let unknown = [StateSubobject { kind: 13, desc: (&config as *const u32).cast() }];
    let desc = StateObjectDesc { kind: state::COLLECTION, count: 1, subobjects: unknown.as_ptr() };
    assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
    let long = wide(&"x".repeat(MAX_EXPORT_NAME + 1));
    let named = DxilAssociationDesc { subobject: long.as_ptr(), count: 0, exports: core::ptr::null() };
    let parts = [StateSubobject { kind: state::DXIL_ASSOCIATION, desc: (&named as *const DxilAssociationDesc).cast() }];
    let desc = StateObjectDesc { kind: state::COLLECTION, count: 1, subobjects: parts.as_ptr() };
    assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
}

#[test]
fn a_collection_or_grown_object_is_kept_whole_only_when_it_was_saved_while_recording() {
    let (saved, failed, early) = (0x6000_1000usize, 0x6000_2000usize, 0x6000_3000usize);
    let collection = StateObject { kind: state::COLLECTION, grows: None, subobjects: vec![Subobject::NodeMask(1)] };
    remember_state(saved, Some(Arc::new(collection.clone())));
    remember_state(failed, None);
    assert_eq!(built_on(saved as *mut c_void, "a collection").ok().map(|object| *object), Some(collection.clone()));
    assert_eq!(kind_of(built_on(failed as *mut c_void, "a collection")), Some(SKIP_UNREADABLE));
    assert_eq!(kind_of(built_on(early as *mut c_void, "a collection")), Some(SKIP_BEFORE_RECORDER));

    let taken = CollectionDesc { collection: saved as *mut c_void, count: 0, exports: core::ptr::null() };
    let parts = [StateSubobject { kind: state::EXISTING_COLLECTION, desc: (&taken as *const CollectionDesc).cast() }];
    let desc = StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: 1, subobjects: parts.as_ptr() };
    let grown = unsafe { state_of(&desc, Some(Box::new(collection.clone()))) }.ok().expect("a pipeline");
    assert_eq!(grown.subobjects, vec![Subobject::Collection { collection: Box::new(collection.clone()), exports: Vec::new() }]);
    assert_eq!(grown.grows.as_deref(), Some(&collection));
}

#[test]
fn an_object_already_as_deep_as_a_record_can_hold_is_not_copied_to_grow_it() {
    let (shallow, deep) = (0x6000_4000usize, 0x6000_5000usize);
    let mut object = StateObject { kind: state::RAYTRACING_PIPELINE, grows: None, subobjects: vec![Subobject::NodeMask(1)] };
    while object.nesting() < MAX_NESTING - 1 {
        object = StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
    }
    remember_state(shallow, Some(Arc::new(object.clone())));
    assert!(built_on(shallow as *mut c_void, "the state object it grows").is_ok(), "one more level still reads back");
    let deeper = StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
    remember_state(deep, Some(Arc::new(deeper)));
    assert_eq!(kind_of(built_on(deep as *mut c_void, "the state object it grows")), Some(SKIP_UNSUPPORTED));
}

#[test]
fn hooked_with_root_signatures_but_no_pipeline_for_two_minutes_is_a_stall() {
    assert!(stalled(STALL_AFTER, 3, 0));
    assert!(!stalled(STALL_AFTER - Duration::from_secs(1), 3, 0), "too soon");
    assert!(!stalled(STALL_AFTER, 0, 0), "nothing at all came in yet");
    assert!(!stalled(STALL_AFTER * 4, 3, 1), "a pipeline came");
}

#[test]
fn the_runtime_line_names_the_sdk_and_keeps_the_user_folder_out() {
    let path = r"C:\Users\Zoë Q\Games\Wuthering Waves\Client\Binaries\Win64\D3D12\D3D12Core.dll";
    let masked = peebify_helpers::shaders::helper_log::mask_with(&runtime_line(path, Some(614)), &[r"C:\Users\Zoë Q".into()]);
    assert!(!masked.contains("Zoë"), "{masked}");
    assert!(masked.contains(r"%USERPROFILE%\Games") && masked.ends_with("SDK version 614"), "{masked}");
    assert!(runtime_line(r"C:\Windows\System32\D3D12Core.dll", None).ends_with("without an SDK version"));
}
