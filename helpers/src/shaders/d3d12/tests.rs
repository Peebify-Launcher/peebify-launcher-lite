// ------------ Direct3D 12 Pipelines Tests ------------
// Graphics and compute pipelines and ray tracing state objects read back as written, stream sizes and splitting,
// unknown or cut subobjects, newer blocks in classic form and omitted state.

use super::*;

#[test]
fn a_graphics_pipeline_reads_back_as_it_was_written() {
    let pso = sample_graphics();
    let bytes = pso.encode();
    assert_eq!(GraphicsPso::decode(&bytes), Some(pso.clone()));
    assert_eq!(pso.keys(), vec![[1; 20], [2; 20], [3; 20]]);
    assert!(GraphicsPso::decode(&bytes[..bytes.len() - 1]).is_none());
    let mut longer = bytes;
    longer.push(0);
    assert!(GraphicsPso::decode(&longer).is_none());
}

#[test]
fn the_stream_sizes_match_the_fixed_state_the_hooks_copy() {
    let size = |kind| subobject_layout(kind).map(|(size, _)| size);
    assert_eq!(size(sub::BLEND), Some(BLEND_BYTES));
    assert_eq!(size(sub::RASTERIZER), Some(RASTERIZER_BYTES));
    assert_eq!(size(sub::DEPTH_STENCIL), Some(DEPTH_STENCIL_BYTES));
    assert_eq!(size(sub::DEPTH_STENCIL1), Some(DEPTH_STENCIL_BYTES + 4));
    for kind in sub::VS..=sub::CS {
        assert_eq!(size(kind), Some(16), "a shader's pointer and length");
    }
    assert_eq!(subobject_layout(sub::SERIALIZED_ROOT_SIGNATURE), Some((16, 8)), "a blob's pointer and length");
}

#[test]
fn a_compute_pipeline_reads_back_as_it_was_written() {
    let pso = ComputePso { root_signature: NONE, shader: [5; 20], node_mask: 1, flags: 2 };
    assert_eq!(ComputePso::decode(&pso.encode()), Some(pso.clone()));
    assert_eq!(pso.keys(), vec![[5; 20]]);
    assert!(ComputePso::decode(&[0; 10]).is_none());
}

#[test]
fn a_units_key_turns_on_the_stage_the_shader_and_the_root_signature() {
    let (root, other_root, vs, ps) = ([1u8; 20], [9u8; 20], [2u8; 20], [3u8; 20]);
    assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::PS as u8, &vs, &root), "stage");
    assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::VS as u8, &ps, &root), "shader");
    assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::VS as u8, &vs, &other_root), "root");

    let mut pso = sample_graphics();
    pso.root_signature = root;
    pso.shaders = [vs, ps, NONE, NONE, NONE];
    assert_eq!(
        pso.stage_units(),
        vec![stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::PS as u8, &ps, &root)],
        "one unit per non-empty stage"
    );
    let mut state_only = pso.clone();
    state_only.topology = 1;
    state_only.dsv_format = 45;
    state_only.sample_mask = 7;
    assert_eq!(state_only.stage_units(), pso.stage_units(), "fixed-function state is free of the unit");

    let compute = ComputePso { root_signature: root, shader: vs, node_mask: 0, flags: 0 };
    assert_eq!(compute.stage_units(), vec![stage_unit(sub::CS as u8, &vs, &root)]);
    assert!(ComputePso { root_signature: root, shader: NONE, node_mask: 0, flags: 0 }.stage_units().is_empty());
}

fn subobject(kind: u32, data: &[u8], align: usize) -> Vec<u8> {
    let mut out = kind.to_le_bytes().to_vec();
    out.resize(align.max(4), 0);
    out.extend_from_slice(data);
    out.resize(out.len().div_ceil(8) * 8, 0);
    out
}

#[test]
fn a_stream_is_split_at_eight_byte_boundaries() {
    let mut stream = subobject(sub::ROOT_SIGNATURE, &[1; 8], 8);
    stream.extend(subobject(sub::SAMPLE_MASK, &[2; 4], 4));
    stream.extend(subobject(sub::VS, &[3; 16], 8));
    stream.extend(subobject(sub::RT_FORMATS, &[4; 36], 4));
    stream.extend(subobject(sub::TOPOLOGY, &[5; 4], 4));
    let parts = parse_stream(&stream).unwrap();
    let kinds: Vec<u32> = parts.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, vec![sub::ROOT_SIGNATURE, sub::SAMPLE_MASK, sub::VS, sub::RT_FORMATS, sub::TOPOLOGY]);
    assert_eq!(parts[0].1, &[1; 8]);
    assert_eq!(parts[1].1, &[2; 4]);
    assert_eq!(parts[2].1, &[3; 16]);
    assert_eq!(parts[3].1.len(), 36);
    assert_eq!(parts[4].1, &[5; 4]);
}

#[test]
fn a_stream_with_an_unknown_or_cut_subobject_is_refused() {
    assert_eq!(parse_stream(&subobject(99, &[0; 4], 4)), Err(StreamError::Unknown(99)));
    let stream = subobject(sub::VS, &[3; 16], 8);
    assert_eq!(parse_stream(&stream[..stream.len() - 1]), Err(StreamError::Cut));
    assert_eq!(parse_stream(&[]), Ok(Vec::new()));
}

#[test]
fn an_unreal_style_stream_with_its_empty_extra_subobjects_reads() {
    let mut stream = subobject(sub::FLAGS, &[0; 4], 4);
    stream.extend(subobject(sub::ROOT_SIGNATURE, &[1; 8], 8));
    stream.extend(subobject(sub::VS, &[3; 16], 8));
    stream.extend(subobject(sub::STREAM_OUTPUT, &[0; STREAM_OUTPUT_BYTES], 8));
    stream.extend(subobject(sub::AS, &[0; 16], 8));
    stream.extend(subobject(sub::MS, &[0; 16], 8));
    stream.extend(subobject(sub::DEPTH_STENCIL1, &[0; DEPTH_STENCIL_BYTES + 4], 4));
    stream.extend(subobject(sub::VIEW_INSTANCING, &[0; VIEW_INSTANCING_BYTES], 8));
    stream.extend(subobject(sub::DEPTH_STENCIL2, &[0; DEPTH_STENCIL2_BYTES], 4));
    stream.extend(subobject(sub::RASTERIZER1, &[0; RASTERIZER1_BYTES], 4));
    stream.extend(subobject(sub::RASTERIZER2, &[0; RASTERIZER2_BYTES], 4));
    let kinds: Vec<u32> = parse_stream(&stream).unwrap().iter().map(|(k, _)| *k).collect();
    assert_eq!(
        kinds,
        vec![
            sub::FLAGS,
            sub::ROOT_SIGNATURE,
            sub::VS,
            sub::STREAM_OUTPUT,
            sub::AS,
            sub::MS,
            sub::DEPTH_STENCIL1,
            sub::VIEW_INSTANCING,
            sub::DEPTH_STENCIL2,
            sub::RASTERIZER1,
            sub::RASTERIZER2
        ]
    );
}

#[test]
fn newer_rasterizer_and_depth_blocks_become_the_nearest_classic_ones() {
    let mut one = default_rasterizer();
    one[12..16].copy_from_slice(&(-4.0f32).to_bits().to_le_bytes());
    let classic = rasterizer_from1(&one).unwrap();
    assert_eq!(&classic[12..16], &(-4i32).to_le_bytes());
    assert_eq!(&classic[..12], &one[..12]);
    for (bias, whole) in [(0.5f32, 1i32), (-2.4, -2), (f32::NAN, 0), (f32::INFINITY, i32::MAX), (-1e12, i32::MIN)] {
        one[12..16].copy_from_slice(&bias.to_bits().to_le_bytes());
        assert_eq!(&rasterizer_from1(&one).unwrap()[12..16], &whole.to_le_bytes(), "a depth bias of {bias} is rounded");
    }
    assert!(rasterizer_from1(&one[..RASTERIZER1_BYTES - 1]).is_none());

    let two = words(&[3, 3, 0, 2.0f32.to_bits(), 0, 0, 1, 1, 0, 0]);
    let classic = rasterizer_from2(&two).unwrap();
    assert_eq!(classic, words(&[3, 3, 0, 2, 0, 0, 1, 0, 1, 0, 0])[..], "alpha-antialiased lines");
    assert_eq!(&rasterizer_from2(&words(&[3, 3, 0, 0, 0, 0, 1, 2, 0, 0])).unwrap()[28..36], &words(&[1, 0])[..]);
    let narrow = rasterizer_from2(&words(&[3, 3, 0, 0.25f32.to_bits(), 0, 0, 1, 3, 0, 0])).unwrap();
    assert_eq!(&narrow[12..16], &0u32.to_le_bytes());
    assert_eq!(&narrow[28..36], &words(&[1, 0])[..], "narrow quad lines are kept as wide ones");
    assert!(rasterizer_from2(&two[..RASTERIZER2_BYTES - 4]).is_none());

    let classic = default_depth_stencil();
    let mut two = vec![0u8; DEPTH_STENCIL2_BYTES];
    two[..16].copy_from_slice(&classic[..16]);
    for at in [16, 36] {
        two[at..at + 16].copy_from_slice(&classic[20..36]);
        two[at + 16] = 0xff;
        two[at + 17] = 0xff;
    }
    assert_eq!(depth_stencil_from2(&two), Some(classic));
    two[36 + 17] = 0x0f;
    two[56] = 1;
    assert_eq!(depth_stencil_from2(&two), Some(classic), "the front face's masks and no depth bounds test");
    assert!(depth_stencil_from2(&two[..DEPTH_STENCIL2_BYTES - 1]).is_none());
}

fn sample_state() -> StateObject {
    let export = |name: &str| Export { name: name.into(), rename: None, flags: 0 };
    let collection = StateObject {
        kind: state::COLLECTION,
        grows: None,
        subobjects: vec![
            Subobject::Library { dxil: [4; 20], exports: vec![export("Miss")] },
            Subobject::ShaderConfig { payload: 16, attributes: 8 },
        ],
    };
    StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![
            Subobject::Config(4),
            Subobject::GlobalRoot([1; 20]),
            Subobject::LocalRoot([2; 20]),
            Subobject::NodeMask(1),
            Subobject::Library {
                dxil: [3; 20],
                exports: vec![export("RayGen"), Export { name: "Hit".into(), rename: Some("ClosestHit".into()), flags: 0 }],
            },
            Subobject::Collection { collection: Box::new(collection), exports: Vec::new() },
            Subobject::Association { subobject: 2, exports: vec!["HitGroup".into()] },
            Subobject::DxilAssociation { subobject: "Config".into(), exports: vec!["RayGen".into(), "Miss".into()] },
            Subobject::ShaderConfig { payload: 32, attributes: 8 },
            Subobject::PipelineConfig(1),
            Subobject::HitGroup(HitGroup {
                kind: 0,
                export: "HitGroup".into(),
                any_hit: None,
                closest_hit: Some("Hit".into()),
                intersection: None,
            }),
            Subobject::PipelineConfig1 { depth: 2, flags: 0x100 },
        ],
    }
}

#[test]
fn a_state_object_with_its_collection_and_the_object_it_grew_from_reads_back_as_it_was_written() {
    let object = sample_state();
    let bytes = object.encode();
    assert_eq!(StateObject::decode(&bytes), Some(object.clone()));
    assert_eq!(object.keys(), vec![[1; 20], [2; 20], [3; 20], [4; 20]], "roots, libraries and the collection's");
    assert!(StateObject::decode(&bytes[..bytes.len() - 1]).is_none());
    let mut longer = bytes;
    longer.push(0);
    assert!(StateObject::decode(&longer).is_none());

    let grown = StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: Some(Box::new(object.clone())),
        subobjects: vec![Subobject::Library { dxil: [9; 20], exports: Vec::new() }],
    };
    assert_eq!(StateObject::decode(&grown.encode()), Some(grown.clone()));
    assert_eq!(grown.keys().last(), Some(&[9; 20]), "what it grew from comes first");
}

#[test]
fn a_state_object_that_could_not_be_rebuilt_is_refused() {
    let mut work_graph = sample_state();
    work_graph.kind = 4;
    assert!(StateObject::decode(&work_graph.encode()).is_none(), "only collections and ray tracing pipelines");
    let mut outside = sample_state();
    outside.subobjects.push(Subobject::Association { subobject: 99, exports: Vec::new() });
    assert!(StateObject::decode(&outside.encode()).is_none(), "an association names a subobject in its own list");
    let mut long = sample_state();
    long.subobjects.push(Subobject::DxilAssociation { subobject: "x".repeat(MAX_EXPORT_NAME + 1), exports: Vec::new() });
    assert!(StateObject::decode(&long.encode()).is_none());
    let mut deep = sample_state();
    for _ in 0..=MAX_NESTING {
        deep = StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(deep)), subobjects: Vec::new() };
    }
    assert!(StateObject::decode(&deep.encode()).is_none(), "growing is followed only so far");
}

#[test]
fn a_state_object_reads_back_up_to_the_nesting_its_record_can_hold() {
    let mut object = sample_state();
    assert_eq!(object.nesting(), 1, "the collection it takes in");
    while object.nesting() < MAX_NESTING {
        object = StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
    }
    assert_eq!(StateObject::decode(&object.encode()).map(|read| read.nesting()), Some(MAX_NESTING));
    let deeper = StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
    assert_eq!(deeper.nesting(), MAX_NESTING + 1);
    assert!(StateObject::decode(&deeper.encode()).is_none());
}

#[test]
fn omitted_state_is_what_windows_fills_in_not_zeros() {
    let rasterizer = default_rasterizer();
    assert_eq!(&rasterizer[..4], &3u32.to_le_bytes(), "solid fill");
    assert_eq!(&rasterizer[24..28], &1u32.to_le_bytes(), "depth clip on");
    let depth = default_depth_stencil();
    assert_eq!(&depth[..4], &1u32.to_le_bytes(), "depth test on");
    assert_eq!(depth[16], 0xff);
    let blend = default_blend();
    assert_eq!(blend[8 + 40 * 7 + 36], 0x0f, "every target writes all channels");
    assert_eq!(&blend[8 + 32..8 + 36], &4u32.to_le_bytes(), "no logic op");
}

#[test]
fn absurd_input_layouts_are_refused() {
    let mut pso = sample_graphics();
    pso.input = vec![pso.input[0].clone(); MAX_ELEMENTS + 1];
    assert!(GraphicsPso::decode(&pso.encode()).is_none());
    let mut pso = sample_graphics();
    pso.input[0].name = "x".repeat(MAX_NAME + 1);
    assert!(GraphicsPso::decode(&pso.encode()).is_none());
}

#[test]
fn the_largest_layout_the_recorder_keeps_still_reads() {
    let mut pso = sample_graphics();
    let mut element = pso.input[0].clone();
    element.name = "x".repeat(MAX_NAME);
    pso.input = vec![element; MAX_ELEMENTS];
    assert_eq!(GraphicsPso::decode(&pso.encode()), Some(pso));
}
