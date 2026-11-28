// ------------ Shader Plan Tests ------------
// Which shaders and pipelines a plan takes and leaves out, how vertex and pixel shaders pair, layouts, the caps by
// time, memory and cache size, recordings and learned pipelines, and the pack and plan.bin it writes.

use peebify_helpers::shaders::d3d12::{InputElement, NONE};
use peebify_helpers::shaders::dxbc::primitive;
use crate::backend::shaders::library::{item_key, RECORDING_FILE};
use super::*;
use super::layouts::{fits, number_kind, OWN_LAYOUTS};

fn unlimited(cancel: &AtomicBool) -> PlanBudget<'_> {
    PlanBudget::new(cancel)
}

fn signature(elements: &[(&str, u32, u32, u32)]) -> Vec<u8> {
    let mut out = (elements.len() as u32).to_le_bytes().to_vec();
    out.extend(8u32.to_le_bytes());
    let names_at = 8 + elements.len() * 24;
    let mut names = Vec::new();
    for (name, sv, register, mask) in elements {
        for v in [(names_at + names.len()) as u32, 0, *sv, 3, *register, *mask] {
            out.extend(v.to_le_bytes());
        }
        names.extend(name.as_bytes());
        names.push(0);
    }
    out.extend(names);
    out
}

fn program(kind: u32, version: u32, tokens: &[u32]) -> Vec<u8> {
    let words = [(kind << 16) | version, 2 + tokens.len() as u32];
    words.iter().chain(tokens).flat_map(|word| word.to_le_bytes()).collect()
}

fn container(kind: u32, inputs: &[(&str, u32, u32, u32)], outputs: &[(&str, u32, u32, u32)]) -> Vec<u8> {
    built(&[(b"ISGN", signature(inputs)), (b"OSGN", signature(outputs)), (b"SHEX", program(kind, 0x50, &[]))])
}

fn built(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let base = 32 + 4 * chunks.len();
    let (mut body, mut offsets) = (Vec::new(), Vec::new());
    for (fourcc, data) in chunks {
        offsets.push((base + body.len()) as u32);
        body.extend(fourcc.iter());
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(data);
    }
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    for v in [1, (base + body.len()) as u32, chunks.len() as u32] {
        out.extend(v.to_le_bytes());
    }
    for o in offsets {
        out.extend(o.to_le_bytes());
    }
    out.extend(body);
    out
}

#[test]
fn every_shader_is_planned_once_with_a_vertex_shader_that_feeds_it() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let vs_a = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
    let ps_a = container(0, &[pos, ("TEXCOORD", 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
    let ps_b = container(0, &[pos, ("COLOR", 0, 2, 0xf)], &[("SV_Target", 0, 0, 0xf)]);
    let ps_lost = container(0, &[pos, ("NORMAL", 0, 3, 0x7)], &[("SV_Target", 0, 0, 0xf)]);
    let cs = container(5, &[], &[]);
    let vs_b = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("COLOR", 0, 2, 0xf)]);
    let vs_alone = container(1, &[("POSITION", 0, 0, 0x7)], &[pos]);

    let mut blobs = HashMap::new();
    let mut key = |bytes: &Vec<u8>| {
        let k = key_of(bytes);
        blobs.insert(k, bytes.clone());
        k
    };
    let (va, pa, pb, pl, c, vb, vl) =
        (key(&vs_a), key(&ps_a), key(&ps_b), key(&ps_lost), key(&cs), key(&vs_b), key(&vs_alone));
    let groups = vec![vec![va, pa, pb, pl, c], vec![vb, pl], vec![vl]];

    let go = AtomicBool::new(false);
    let plan = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), None, &mut unlimited(&go)).unwrap();
    assert_eq!(
        plan.items,
        vec![
            Record::Pixel { vs: va, ps: pa },
            Record::Pixel { vs: vb, ps: pb },
            Record::Pixel { vs: NONE, ps: pl },
            Record::Compute { cs: c },
            Record::Vertex { vs: vl },
        ],
        "a pixel shader no vertex shader feeds is planned once, for a pass-through vertex shader"
    );
    assert_eq!(plan.left_out, LeftOut::default());
    assert_eq!(plan.left_out.describe(), "none left out");
}

#[test]
fn a_vertex_shader_feeds_a_pixel_shader_only_with_the_same_types_and_what_it_reads_written() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let vs = container(1, &[], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
    let mut wants = signature(&[pos, ("TEXCOORD", 0, 1, 0x3)]);
    wants[8 + 24 + 12] = 1;
    let ps = built(&[(b"ISGN", wants), (b"OSGN", signature(&[])), (b"SHEX", program(0, 0x50, &[]))]);
    let (vk, pk) = (key_of(&vs), key_of(&ps));
    let blobs: HashMap<Key, Vec<u8>> = [(vk, vs), (pk, ps)].into_iter().collect();
    let go = AtomicBool::new(false);
    let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
    let plan = plan_d3d11(&[vec![vk, pk]], blob, None, &mut unlimited(&go)).unwrap();
    assert_eq!(plan.items, vec![Record::Pixel { vs: NONE, ps: pk }, Record::Vertex { vs: vk }], "uint against float");
}

#[test]
fn geometry_and_tessellation_stages_are_planned_and_the_rest_left_out_once_by_reason() {
    let point = [("SV_Position", 1, 0, 0xf), ("TEXCOORD", 0, 1, 0x3)];
    let patch = signature(&[("SV_TessFactor", 13, 0, 0x1), ("KEEP", 0, 1, 0x1)]);
    let gs = |input: u32, tag: u32| {
        let tokens = [0x0100_006a | (tag << 11), 0x0100_005d | (input << 11)];
        built(&[(b"ISGN", signature(&point)), (b"OSGN", signature(&point)), (b"SHEX", program(2, 0x50, &tokens))])
    };
    let tess = |kind: u32, domain: u32, tag: u32| {
        let points = if kind == 3 { 0x0100_0094 } else { 0x0100_0093 };
        let inputs = 0x0100_0093 | (3 << 11);
        let tokens = [0x0100_006a | (tag << 11), points | (3 << 11), inputs, 0x0100_0095 | (domain << 11)];
        built(&[
            (b"ISGN", signature(&point)),
            (b"OSGN", signature(&point)),
            (b"PCSG", patch.clone()),
            (b"SHEX", program(kind, 0x50, &tokens)),
        ])
    };
    let dxil = built(&[(b"DXIL", program(0, 0x60, &[]))]);
    let sm51 = built(&[(b"ISGN", signature(&point)), (b"SHEX", program(0, 0x51, &[]))]);

    let mut blobs = HashMap::new();
    let mut key = |bytes: Vec<u8>| {
        let k = key_of(&bytes);
        blobs.insert(k, bytes);
        k
    };
    let (g, g_patch) = (key(gs(primitive::TRIANGLE, 1)), key(gs(11, 2)));
    let (h1, h2, h3) = (key(tess(3, 2, 1)), key(tess(3, 2, 2)), key(tess(3, 2, 3)));
    let (d1, d2, d3, d_quad) = (key(tess(4, 2, 1)), key(tess(4, 2, 2)), key(tess(4, 2, 3)), key(tess(4, 3, 4)));
    let (x, s, junk, gone) = (key(dxil), key(sm51), key(b"DXBC but not really".to_vec()), [9u8; 20]);
    let groups =
        vec![vec![g, h1, h2, d1, d2, d_quad, x, s], vec![g, g_patch, h3, x], vec![d3, junk], vec![d3, gone, s]];

    let go = AtomicBool::new(false);
    let plan = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), None, &mut unlimited(&go)).unwrap();
    assert_eq!(
        plan.items,
        vec![
            Record::Geometry { gs: g },
            Record::Tessellation { hs: h1, ds: d1 },
            Record::Tessellation { hs: h2, ds: d2 },
        ],
        "each geometry shader once, and the fewest pairs that cover every hull and domain shader"
    );
    let want = LeftOut { dxil: 1, sm51: 1, not_dxbc: 2, gs_patch: 1, tess_unpaired: 3, ..LeftOut::default() };
    assert_eq!(plan.left_out, want, "pairs come from one group; a domain mismatch never pairs");
    assert_eq!(
        plan.left_out.describe(),
        "left out: 1 DXIL, 1 shader model 5.1, 2 not DXBC, 1 geometry with patch input, 3 unpaired hull/domain"
    );
    let amd = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), Some(&[]), &mut unlimited(&go)).unwrap();
    assert!(amd.items.is_empty(), "geometry, hull and domain shaders compile with the vertex shader before them");
    let want = LeftOut { dxil: 1, sm51: 1, not_dxbc: 2, needs_layouts: 9, ..LeftOut::default() };
    assert_eq!(amd.left_out, want, "each one once, under one reason");
}

#[test]
fn where_a_vertex_shader_needs_the_games_layouts_only_stages_that_compile_alike_in_any_state_are_planned() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let point = [pos, ("TEXCOORD", 0, 1, 0x3)];
    let vs_fed = container(1, &[("POSITION", 0, 0, 0x7)], &point);
    let vs_free = container(1, &[("SV_VertexID", 6, 0, 0x1)], &point);
    let ps = container(0, &point, &[("SV_Target", 0, 0, 0xf)]);
    let cs = container(5, &[], &[]);
    let triangles = [0x0100_005d | (primitive::TRIANGLE << 11)];
    let gs = built(&[(b"ISGN", signature(&point)), (b"OSGN", signature(&point)), (b"SHEX", program(2, 0x50, &triangles))]);
    let tess = |kind: u32| {
        let points = if kind == 3 { 0x0100_0094 } else { 0x0100_0093 };
        let tokens = [points | (3 << 11), 0x0100_0093 | (3 << 11), 0x0100_0095 | (2 << 11)];
        built(&[
            (b"ISGN", signature(&point)),
            (b"OSGN", signature(&point)),
            (b"PCSG", signature(&[("SV_TessFactor", 13, 0, 0x1)])),
            (b"SHEX", program(kind, 0x50, &tokens)),
        ])
    };
    let mut blobs = HashMap::new();
    let mut key = |bytes: Vec<u8>| {
        let k = key_of(&bytes);
        blobs.insert(k, bytes);
        k
    };
    let (vf, vl, p, c, g, h, d) = (key(vs_fed), key(vs_free), key(ps), key(cs), key(gs), key(tess(3)), key(tess(4)));
    let groups = vec![vec![vf, p, c, g, h, d], vec![vl]];
    let go = AtomicBool::new(false);
    let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);

    let amd = plan_d3d11(&groups, blob, Some(&[]), &mut unlimited(&go)).unwrap();
    assert_eq!(
        amd.items,
        vec![Record::Pixel { vs: NONE, ps: p }, Record::Compute { cs: c }, Record::Vertex { vs: vl }],
        "a pixel shader goes behind the pass-through vertex shader, never a game's, and a vertex shader that reads \
             only system values is planned on its own"
    );
    let want = LeftOut { needs_layouts: 4, ..LeftOut::default() };
    assert_eq!(amd.left_out, want, "the vertex shader that reads POSITION, the geometry, hull and domain shaders");
    assert_eq!(amd.left_out.describe(), "left out: 4 needing the game's vertex layouts");

    let nvidia = plan_d3d11(&groups, blob, None, &mut unlimited(&go)).unwrap();
    assert_eq!(
        nvidia.items,
        vec![
            Record::Pixel { vs: vf, ps: p },
            Record::Compute { cs: c },
            Record::Geometry { gs: g },
            Record::Tessellation { hs: h, ds: d },
            Record::Vertex { vs: vl },
        ],
        "NVIDIA's plan is the one it always was"
    );
    assert_eq!(nvidia.left_out, LeftOut::default());
}

fn element(name: &str, semantic_index: u32, format: u32) -> InputElement {
    InputElement { name: name.into(), semantic_index, format, slot: 0, offset: u32::MAX, class: 0, step: 0 }
}

#[test]
fn where_a_vertex_shader_needs_the_games_layouts_it_is_drawn_with_the_recorded_ones_or_up_to_four_that_fit() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let fed = |inputs: &[(&str, u32, u32, u32)]| container(1, inputs, &[pos]);
    let vs_own = fed(&[("POSITION", 0, 0, 0x707)]);
    let vs_lit = fed(&[("POSITION", 0, 0, 0x707), ("normal", 0, 1, 0x707)]);
    let vs_odd = fed(&[("BLENDINDICES", 0, 0, 0xf0f)]);
    let vs_free = fed(&[("SV_VertexID", 6, 0, 0x1)]);
    let mut blobs = HashMap::new();
    let mut key = |bytes: Vec<u8>| {
        let k = key_of(&bytes);
        blobs.insert(k, bytes);
        k
    };
    let (own, lit, odd, free) = (key(vs_own), key(vs_lit), key(vs_odd), key(vs_free));
    let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
    let groups = vec![vec![own, lit, odd, free]];
    let position = vec![element("POSITION", 0, 6)];
    let lit_full = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 16)];
    let lit_packed = vec![element("POSITION", 0, 6), element("NORMAL", 0, 28)];
    let lit_uint = vec![element("POSITION", 0, 6), element("NORMAL", 0, 30)];
    let blend_uint = vec![element("BLENDINDICES", 0, 30)];
    let other = |n: u8| Layout11 { vs: [n; 20], input: lit_full.clone() };
    let recorded = vec![
        Layout11 { vs: own, input: position.clone() },
        Layout11 { vs: own, input: position.clone() },
        Layout11 { vs: [50; 20], input: lit_packed.clone() },
        other(51),
        other(52),
        Layout11 { vs: [53; 20], input: lit_uint.clone() },
        Layout11 { vs: [54; 20], input: blend_uint.clone() },
    ];
    let go = AtomicBool::new(false);
    let amd = plan_d3d11(&groups, blob, Some(&recorded), &mut unlimited(&go)).unwrap();
    let laid = |vs: Key, input: &Vec<InputElement>| Record::Layout11(Box::new(Layout11 { vs, input: input.clone() }));
    assert_eq!(
        amd.items,
        vec![laid(own, &position), laid(lit, &lit_full), laid(lit, &lit_packed), Record::Vertex { vs: free }],
        "its own layout once; layouts made for the most vertex shaders first, a normal read as floats never fed \
             integers, and a uint layout never fits a float input"
    );
    assert_eq!(amd.left_out, LeftOut { needs_layouts: 1, ..LeftOut::default() }, "the one nothing fits");

    let formats = [2, 6, 10, 16, 24, 28];
    let many: Vec<Layout11> = (0..6u8)
        .map(|n| {
            let input = vec![element("POSITION", 0, formats[usize::from(n)]), element("COLOR", n.into(), 28)];
            Layout11 { vs: [60 + n; 20], input }
        })
        .collect();
    let capped = plan_d3d11(&[vec![own]], blob, Some(&many), &mut unlimited(&go)).unwrap();
    assert_eq!(capped.items.len(), 4, "at most four made-up pairings for a shader the recorder never saw laid out");
    let none = plan_d3d11(&groups, blob, Some(&[]), &mut unlimited(&go)).unwrap();
    assert_eq!(none.items, vec![Record::Vertex { vs: free }]);
    assert_eq!(none.left_out.needs_layouts, 3);
    let nvidia = plan_d3d11(&groups, blob, None, &mut unlimited(&go)).unwrap();
    assert_eq!(nvidia.items.len(), 4, "NVIDIA plans every vertex shader alone, as it always did");
    assert!(nvidia.items.iter().all(|item| matches!(item, Record::Vertex { .. })));
    assert!(fits(&lit_full, &Container::parse(blob(&lit).unwrap()).unwrap().inputs()));
    assert_eq!((number_kind(30), number_kind(32), number_kind(28), number_kind(41)), (1, 2, 3, 3));
}

#[test]
fn layouts_that_build_the_same_amd_vertex_shader_are_drawn_once_and_sixteen_at_most_each() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let vs = container(1, &[("POSITION", 0, 0, 0x707), ("TEXCOORD", 0, 1, 0x3), ("NORMAL", 0, 2, 0x707)], &[pos]);
    let key = key_of(&vs);
    let blob = |k: &Key| (*k == key).then_some(vs.as_slice());
    let go = AtomicBool::new(false);
    let plan = |recorded: Vec<Layout11>| {
        plan_d3d11(&[vec![key]], blob, Some(&recorded), &mut unlimited(&go)).unwrap()
    };
    let own = |layouts: &[&Vec<InputElement>]| {
        plan(layouts.iter().map(|input| Layout11 { vs: key, input: input.to_vec() }).collect()).items
    };
    let at = |name: &str, format: u32, offset: u32| InputElement { offset, ..element(name, 0, format) };
    let base = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 16)];
    let half = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 34)];
    let laid = |input: &Vec<InputElement>| Record::Layout11(Box::new(Layout11 { vs: key, input: input.clone() }));
    assert_eq!(own(&[&base, &half]), vec![laid(&base)], "only an input the shader never reads differs");
    let placed = vec![at("POSITION", 6, 0), at("NORMAL", 6, 12), at("TEXCOORD", 16, 24)];
    let reordered = vec![at("TEXCOORD", 16, 24), at("NORMAL", 6, 12), at("POSITION", 6, 0)];
    assert_eq!(own(&[&placed, &reordered]).len(), 1, "the same places in another order");
    let shifted = vec![element("TEXCOORD", 0, 16), element("POSITION", 0, 6), element("NORMAL", 0, 6)];
    assert_eq!(own(&[&base, &shifted]).len(), 2, "an unread element before them moves the ones that follow it");
    let anchored = vec![element("TEXCOORD", 0, 16), at("POSITION", 6, 0), element("NORMAL", 0, 6)];
    assert_eq!(own(&[&base, &anchored]).len(), 1, "unless the next one has an offset of its own");
    let slotted = vec![element("POSITION", 0, 6), InputElement { slot: 1, ..element("NORMAL", 0, 6) }];
    assert_eq!(own(&[&base, &slotted]).len(), 2, "another slot");
    let stepped = vec![element("POSITION", 0, 6), InputElement { class: 1, step: 1, ..element("NORMAL", 0, 6) }];
    assert_eq!(own(&[&base, &stepped]).len(), 2, "per-instance data");
    let lacking = vec![element("POSITION", 0, 6), element("TEXCOORD", 0, 16)];
    let lacking_half = vec![element("POSITION", 0, 6), element("TEXCOORD", 0, 34)];
    assert_eq!(own(&[&lacking, &lacking_half]).len(), 2, "one missing a read input is never taken for another");

    let many: Vec<Vec<InputElement>> =
        (0..20).map(|n| vec![at("POSITION", 6, 0), at("NORMAL", 6, 12 + 4 * n), at("TEXCOORD", 16, 200)]).collect();
    let kept = own(&many.iter().collect::<Vec<_>>());
    assert_eq!(kept, many[..OWN_LAYOUTS].iter().map(laid).collect::<Vec<_>>(), "the first 16 the game made");

    let other = |n: u8, input: &Vec<InputElement>| Layout11 { vs: [70 + n; 20], input: input.clone() };
    let projected = plan(vec![other(0, &base), other(1, &half), other(2, &shifted)]).items;
    assert_eq!(projected.len(), 2, "made-up pairings are drawn once per vertex shader the driver would build");
    assert!(projected.iter().all(|item| matches!(item, Record::Layout11(layout) if layout.vs == key)));
}

#[test]
fn a_capped_plan_charges_a_ray_tracing_state_object_as_six_pipelines_and_counts_in_the_games_own_item_size() {
    use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
    let dir = std::env::temp_dir().join(format!("peebify-shader-plan-weight-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (root, dxil) = ([9u8; 20], [5u8; 20]);
    let pso = |cs: u8| Record::Compute12(ComputePso { root_signature: root, shader: [cs; 20], node_mask: 0, flags: 0 });
    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil, exports: Vec::new() }],
    }));
    let blob = |key: Key, bytes: &[u8]| pack::encode(&Record::Blob { key, bytes });
    let blobs = [blob(root, b"root"), blob([1; 20], b"one"), blob([2; 20], b"two"), blob(dxil, b"lib")];
    let items = [pack::encode(&pso(1)), pack::encode(&object), pack::encode(&pso(2))];
    std::fs::write(dir.join(RECORDING_FILE), [vec![pack::header()], blobs.to_vec(), items.to_vec()].concat().concat())
        .unwrap();

    let library = Library::load_for_plan(&dir, false, true);
    let go = AtomicBool::new(false);
    let planned = |cap: usize| library.plan_d3d12(Some(cap), true, &mut unlimited(&go)).unwrap();
    assert_eq!(planned(8).items.len(), 3, "one, six and one fit in eight");
    let tight = planned(7);
    assert_eq!((tight.items, tight.left_out.over_cache), (vec![pso(1), object.clone()], 1), "no room for the last");
    let small = planned(6);
    assert_eq!(small.items, vec![pso(1), pso(2)], "the state object alone would fill it, the pipelines still fit");
    assert_eq!(small.left_out.over_cache, 1);
    assert_eq!(charge(&object), STATE_OBJECT_ITEMS);
    assert_eq!(charge(&pso(1)), 1);

    let amd = gpu::caps(Vendor::Amd);
    assert_eq!(sized_caps(&dir, amd), amd, "an unknown game without a measure counts the vendor's bytes an item");
    update_state(&dir, |state| state.bytes_per_item = Some(50_000)).unwrap();
    assert_eq!(sized_caps(&dir, amd).cache_bytes_per_item, 50_000, "what this game's compiles measured");
    assert_eq!(sized_caps(&dir, amd).plan_cap(), Some(343_597), "so fewer items fit AMD's 16 GiB");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_capped_direct3d_12_plan_keeps_the_recorded_pipelines_first_and_counts_the_rest_over_the_cache() {
    use peebify_helpers::shaders::d3d12::ComputePso;
    let dir = std::env::temp_dir().join(format!("peebify-shader-plan-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pso = |cs: u8| Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 });
    let blob = |key: u8, bytes: &[u8]| pack::encode(&Record::Blob { key: [key; 20], bytes });
    let (one, two) = (pack::encode(&pso(1)), pack::encode(&pso(2)));
    let own = [pack::header(), blob(9, b"root"), blob(1, b"one"), blob(2, b"two"), one, two];
    std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
    let shared = [pack::header(), blob(9, b"root"), blob(3, b"three"), pack::encode(&pso(3))];
    std::fs::write(dir.join(SHARED_FILE), shared.concat()).unwrap();

    let library = Library::load_for_plan(&dir, false, true);
    let go = AtomicBool::new(false);
    let capped = library.plan_d3d12(Some(2), true, &mut unlimited(&go)).unwrap();
    assert_eq!(capped.items, vec![pso(1), pso(2)], "the recording's pipelines come first");
    assert_eq!((capped.left_out, capped.left_out.total()), (LeftOut { over_cache: 1, ..LeftOut::default() }, 1));
    let whole = library.plan_d3d12(None, true, &mut unlimited(&go)).unwrap();
    assert_eq!(whole.items, vec![pso(1), pso(2), pso(3)], "no cap keeps every pipeline");
    let (amd, _) = library.plan("dx12", gpu::caps(Vendor::Amd), true, &mut unlimited(&go)).unwrap();
    assert_eq!((amd.items.len(), amd.left_out.over_cache), (3, 0), "far below what AMD's cache holds");
    let intel = gpu::caps(Vendor::Intel);
    let (per_game, _) = library.plan("dx12", intel, true, &mut unlimited(&go)).unwrap();
    assert_eq!(per_game.items, vec![pso(1), pso(2), pso(3)], "far below what Intel keeps for one game");
    let small = Caps { cache_bytes_per_item: 256 << 20, ..intel };
    let (capped, _) = library.plan("dx12", small, true, &mut unlimited(&go)).unwrap();
    assert_eq!((capped.items, capped.left_out.over_cache), (vec![pso(1), pso(2)], 1), "its 512 MiB is the budget");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ray_tracing_state_objects_and_the_libraries_only_they_use_are_left_out_while_compiling_them_is_off() {
    use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
    let dir = std::env::temp_dir().join(format!("peebify-shader-plan-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (root, cs, dxil) = ([9u8; 20], [1u8; 20], [5u8; 20]);
    let compute = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
    let object = Record::State12(Box::new(StateObject {
        kind: state::RAYTRACING_PIPELINE,
        grows: None,
        subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil, exports: Vec::new() }],
    }));
    let blob = |key: Key, bytes: &[u8]| pack::encode(&Record::Blob { key, bytes });
    let own = [pack::header(), blob(root, b"root"), blob(cs, b"compute"), blob(dxil, b"lib"), pack::encode(&compute)];
    std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
    std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&object)].concat()).unwrap();

    let library = Library::load_for_plan(&dir, false, true);
    let (go, nvidia) = (AtomicBool::new(false), gpu::caps(Vendor::Nvidia));
    let (on, _) = library.plan("dx12", nvidia, true, &mut unlimited(&go)).unwrap();
    assert_eq!(on.items, vec![compute.clone(), object]);
    let (off, _) = library.plan("dx12", nvidia, false, &mut unlimited(&go)).unwrap();
    assert_eq!(off.items, vec![compute.clone()], "no ray tracing item");
    assert_eq!(off.left_out.total(), 0, "and none counted as missing");
    let out = dir.join("warm.pack");
    write_pack(&out, &off.items, &library).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    let blobs: Vec<Key> = pack::parse(&bytes)
        .unwrap()
        .iter()
        .filter_map(|record| if let Record::Blob { key, .. } = record { Some(*key) } else { None })
        .collect();
    assert_eq!(blobs, vec![root, cs], "the library only the state object uses stays out of the warm pack");
    let with_rt = stamp_now(&dir, "dx12", Vendor::Nvidia, true);
    assert_ne!(with_rt, stamp_now(&dir, "dx12", Vendor::Nvidia, false), "turning it off or on makes the plan again");
    let dx11 = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
    assert_eq!(dx11, stamp_now(&dir, "dx11", Vendor::Nvidia, false), "DirectX 11 has nothing to leave out");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recording_adds_its_shaders_to_the_plan_and_survives_a_cut_tail() {
    let pos = ("SV_Position", 1, 0, 0xf);
    let vs = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
    let ps = container(0, &[pos, ("TEXCOORD", 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
    let (vk, pk) = (key_of(&vs), key_of(&ps));

    let dir = std::env::temp_dir().join(format!("peebify-shader-recording-{}", std::process::id()));
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    assert!(!Library::has_recorded_shaders(&dir, true));

    let mut file = pack::header();
    file.extend(pack::encode(&Record::Blob { key: vk, bytes: &vs }));
    file.extend(pack::encode(&Record::Blob { key: pk, bytes: &ps }));
    file.extend(pack::encode(&Record::Blob { key: [9; 20], bytes: &ps }));
    file.truncate(file.len() - 10);
    std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();
    assert!(Library::has_recorded_shaders(&dir, true));
    assert_eq!(Library::pack_shaders(&dir, RECORDING_FILE), 2);

    let mut library = Library::load(&dir, true);
    let report = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    assert_eq!((report.files, report.containers, report.blobs_changed, report.index_changed), (0, 0, false, false));
    let plan = library.plan_d3d11(None, &mut unlimited(&AtomicBool::new(false))).unwrap();
    assert_eq!(plan.items, vec![Record::Pixel { vs: vk, ps: pk }]);
    assert_eq!(library.blob(&vk), Some(&vs[..]));

    let fed = Record::Pixel { vs: NONE, ps: pk };
    let written = write_pack(&dir.join("warm.pack"), &[fed.clone()], &library).unwrap();
    assert_eq!(written, vec![item_key(&fed)], "a pixel shader the warm feeds itself needs no vertex shader blob");
    let records = pack::parse(&std::fs::read(dir.join("warm.pack")).unwrap()).unwrap().len();
    assert_eq!(records, 2, "the pixel shader and the item");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn directx_12_pipelines_are_planned_only_when_everything_they_name_was_recorded() {
    use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso};

    let (root, vs, ps, cs, lost) = ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [9u8; 20]);
    let pso = |ps_key: Key| GraphicsPso {
        root_signature: root,
        shaders: [vs, ps_key, d3d12::NONE, d3d12::NONE, d3d12::NONE],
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
    };
    let complete = Record::Graphics12(Box::new(pso(ps)));
    let missing_shader = Record::Graphics12(Box::new(pso(lost)));
    let compute = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });

    let dir = std::env::temp_dir().join(format!("peebify-shader-dx12-{}", std::process::id()));
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut file = pack::header();
    for (key, bytes) in [(root, &b"root-signature"[..]), (vs, b"vertex"), (ps, b"pixel"), (cs, b"compute")] {
        file.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    for item in [&complete, &complete, &missing_shader, &compute] {
        file.extend(pack::encode(item));
    }
    std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();

    let mut library = Library::load(&dir, true);
    library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    let go = AtomicBool::new(false);
    let mut budget = unlimited(&go);
    let plan = library.plan_d3d12(None, true, &mut budget).unwrap();
    assert_eq!((budget.ticks, library.pipelines().len()), (3, 3), "a step for every recorded pipeline");
    let stop = AtomicBool::new(true);
    assert_eq!(library.plan_d3d12(None, true, &mut unlimited(&stop)).err(), Some(PlanStop::Cancelled));
    assert_eq!(plan.items, vec![complete.clone(), compute.clone()], "repeats and incomplete pipelines are left out");
    assert_eq!(plan.left_out, LeftOut { incomplete: 1, ..LeftOut::default() });

    let out = dir.join("warm.pack");
    let written = write_pack(&out, &plan.items, &library).unwrap();
    assert_eq!(written, vec![item_key(&complete), item_key(&compute)]);
    let bytes = std::fs::read(&out).unwrap();
    let (mut whole, mut seen) = (pack::header(), HashSet::new());
    for item in &plan.items {
        for key in item.keys().into_iter().filter(|key| seen.insert(*key)) {
            whole.extend(pack::encode(&Record::Blob { key, bytes: library.blob(&key).unwrap() }));
        }
        whole.extend(pack::encode(item));
    }
    assert_eq!(bytes, whole, "streamed, the pack is byte for byte the one built in memory");
    let records = pack::parse(&bytes).unwrap();
    assert_eq!(records.iter().filter(|r| matches!(r, Record::Blob { .. })).count(), 4);
    assert_eq!(records.iter().filter(|r| r.is_item()).count(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

fn dxil_binding(space: u32) -> Vec<u8> {
    let words = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let psv = words(&[8, 0, 0, 1, 16, 4, space, 0, 0]);
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    out.extend(words(&[1, (32 + 4 + 8 + psv.len()) as u32, 1, 36]));
    out.extend(b"PSV0");
    out.extend(words(&[psv.len() as u32]));
    out.extend(psv);
    out
}

#[test]
fn a_directx_12_pipeline_whose_shader_binds_amds_intrinsics_space_is_left_out() {
    use peebify_helpers::shaders::d3d12::ComputePso;

    let (root, plain, fsr) = ([1u8; 20], [2u8; 20], [3u8; 20]);
    let compute = |cs: Key| Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
    let dir = std::env::temp_dir().join(format!("peebify-shader-intrinsics-{}", std::process::id()));
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mut file = pack::header();
    let (other, intrinsics) = (dxil_binding(1), dxil_binding(dxbc::AMD_INTRINSICS_SPACE));
    for (key, bytes) in [(root, &b"root-signature"[..]), (plain, &other[..]), (fsr, &intrinsics[..])] {
        file.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    for item in [&compute(plain), &compute(fsr)] {
        file.extend(pack::encode(item));
    }
    std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();

    let mut library = Library::load(&dir, true);
    library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
    let go = AtomicBool::new(false);
    let plan = library.plan_d3d12(None, true, &mut unlimited(&go)).unwrap();
    assert_eq!(plan.items, vec![compute(plain)], "on every card, as it is only refused off AMD");
    assert_eq!((plan.left_out, plan.left_out.total()), (LeftOut { intrinsics: 1, ..LeftOut::default() }, 1));
    assert!(plan.left_out.describe().contains("1 using AMD shader intrinsics"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plans_stamp_names_the_planner_api_vendor_and_every_file_it_was_made_from() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-stamp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let first = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
    assert_eq!(first, format!("{PLANNER_VERSION}|dx11|nvidia||||"), "a new planner makes every plan stale");
    assert_ne!(first, stamp_now(&dir, "dx12", Vendor::Nvidia, true));
    assert_ne!(first, stamp_now(&dir, "dx11", Vendor::Amd, true));
    let mut seen = vec![first];
    for name in [LIBRARY_FILE, INDEX_FILE, RECORDING_FILE, SHARED_FILE] {
        std::fs::write(dir.join(name), b"one").unwrap();
        let stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert!(!seen.contains(&stamp), "{name}");
        seen.push(stamp);
    }
    std::fs::write(dir.join(SHARED_FILE), b"longer").unwrap();
    assert!(!seen.contains(&stamp_now(&dir, "dx11", Vendor::Nvidia, true)), "a pack's size");
    let packs = pack_stamps(&dir);
    std::fs::write(dir.join(RECORDING_FILE), b"grew while it was read").unwrap();
    let kept = plan_stamp(&dir, "dx11", Vendor::Nvidia, true, &packs);
    assert_ne!(kept, stamp_now(&dir, "dx11", Vendor::Nvidia, true), "a pack that grew while read leaves it behind");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recorded_game_is_planned_again_from_its_packs_without_a_shared_pipeline_that_lacks_a_shader() {
    use peebify_helpers::shaders::d3d12::ComputePso;
    use crate::backend::shaders::status::target_identity;
    use crate::backend::shaders::verdict::key_counts;

    let dir = std::env::temp_dir().join(format!("peebify-shader-replan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (root, cs, lost) = ([1u8; 20], [2u8; 20], [9u8; 20]);
    let compute = |shader| Record::Compute12(ComputePso { root_signature: root, shader, node_mask: 0, flags: 0 });
    let mut recording = pack::header();
    recording.extend(pack::encode(&Record::Blob { key: root, bytes: b"root-signature" }));
    recording.extend(pack::encode(&Record::Blob { key: cs, bytes: b"compute" }));
    recording.extend(pack::encode(&compute(cs)));
    std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
    std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&compute(lost))].concat()).unwrap();

    let identity = target_identity("d", "Game.exe", "dx12");
    let to = PlanTarget { dir: &dir, api: "dx12", identity: &identity, vendor: Vendor::Nvidia, ray_tracing: true };
    assert_eq!(replan(&to, false, true, &|| false), Ok(Replan::Later), "it gives up when a launch waits");
    let calls = std::cell::Cell::new(0);
    let until_planned = || {
        calls.set(calls.get() + 1);
        calls.get() <= 2
    };
    assert_eq!(replan(&to, false, true, &until_planned), Ok(Replan::Later), "and when one starts while it plans");
    assert!(!dir.join(PLAN_FILE).exists());
    assert_eq!(replan(&to, true, true, &|| true), Ok(Replan::Unread), "a game read from its files waits for its notes");
    let reader = crate::backend::shaders::unity::READER_VERSION + 1;
    let other_reader = format!(r#"{{"version":1,"reader":{reader},"files":{{}}}}"#);
    std::fs::write(dir.join(INDEX_FILE), other_reader).unwrap();
    assert_eq!(replan(&to, true, true, &|| true), Ok(Replan::Unread), "notes another reader wrote");
    std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
    assert!(!dir.join(PLAN_FILE).exists() && load_state(&dir).plan_stamp.is_empty(), "nothing was written");
    let made = replan(&to, false, true, &|| true);
    assert_eq!(made, Ok(Replan::Made(1, LeftOut { incomplete: 1, ..LeftOut::default() })));
    let state = load_state(&dir);
    assert_eq!((state.plan_stamp.clone(), state.left_out), (stamp_now(&dir, "dx12", Vendor::Nvidia, true), 1));
    let counts = key_counts(&dir, &state, &identity, gpu::caps(Vendor::Nvidia), false);
    assert_eq!((counts.items, counts.pending), (1, 1), "the incomplete shared one is neither planned nor pending");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_newer_peebify_adds_to_a_compiled_games_plan_is_noted_until_other_growth_or_nothing_is_left() {
    use peebify_helpers::shaders::d3d12::ComputePso;
    use crate::backend::shaders::status::{save_state, target_identity, ScanRecord};

    let dir = std::env::temp_dir().join(format!("peebify-shader-more-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = [1u8; 20];
    let pso = |n: u8| ComputePso { root_signature: root, shader: [n; 20], node_mask: 0, flags: 0 };
    let compute = |n: u8| Record::Compute12(pso(n));
    let record = |shaders: &[u8]| {
        let mut recording = pack::header();
        recording.extend(pack::encode(&Record::Blob { key: root, bytes: b"root-signature" }));
        for n in shaders {
            recording.extend(pack::encode(&Record::Blob { key: [*n; 20], bytes: &[*n; 8] }));
            recording.extend(pack::encode(&compute(*n)));
        }
        std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();
    };
    let identity = target_identity("d", "Game.exe", "dx12");
    let to = PlanTarget { dir: &dir, api: "dx12", identity: &identity, vendor: Vendor::Nvidia, ray_tracing: true };
    let made = |state: &GameState| {
        save_state(&dir, state).unwrap();
        assert!(matches!(replan(&to, false, true, &|| true), Ok(Replan::Made(..))));
        load_state(&dir)
    };
    let compiled = |shaders: &[u8]| {
        let items: HashSet<Key> = shaders.iter().map(|n| item_key(&compute(*n))).collect();
        save_warmed(&dir.join(WARMED_FILE), &identity, &items, &HashSet::new(), &HashSet::new()).unwrap();
    };
    let older = |state: &GameState| {
        format!("{}|{}", PLANNER_VERSION + 1, state.plan_stamp.split_once('|').unwrap().1)
    };

    record(&[2]);
    let first = made(&GameState::default());
    compiled(&[2]);
    let done = GameState { complete_ms: Some(5), ..first.clone() };
    record(&[2, 3]);
    let never = made(&GameState { complete_ms: None, plan_stamp: older(&first), ..first.clone() });
    assert!(!never.planned_more, "only a compiled game");
    record(&[2]);
    made(&done);
    record(&[2, 3]);
    let grown = made(&GameState { plan_stamp: older(&done), ..done.clone() });
    assert!(grown.planned_more, "an older planner's plan grew");
    assert!(made(&grown).planned_more, "made again with nothing new, it stays");
    record(&[2, 3, 4]);
    assert!(!made(&grown).planned_more, "growth from a new recording");
    let noted = GameState { planned_more: true, ..load_state(&dir) };
    compiled(&[2, 3, 4]);
    assert!(!made(&noted).planned_more, "nothing left to compile");

    compiled(&[2]);
    let print = |reader: u32, version: &str| format!("r{reader}|{version}|3:1|globalgamemanagers=9:1|ab");
    let reader = crate::backend::shaders::unity::READER_VERSION;
    let scanned = |was: String, now: String| {
        let read = |fingerprint: String| Some(ScanRecord { fingerprint, ..ScanRecord::default() });
        record(&[2]);
        made(&GameState { scan: read(was), ..done.clone() });
        record(&[2, 3]);
        let library = Library::load_for_plan(&dir, false, true);
        let never = AtomicBool::new(false);
        let finish = |state: &mut GameState| state.scan = read(now);
        save_plan(&library, &to, &pack_stamps(&dir), PlanBudget::new(&never), finish).unwrap().unwrap();
        load_state(&dir).planned_more
    };
    assert!(scanned(print(reader + 1, "2.6"), print(reader, "2.6")), "the same build read by an older reader");
    assert!(!scanned(print(reader + 1, "2.6"), print(reader, "2.7")), "a game update");
    assert!(!scanned(print(reader, "2.6"), print(reader, "2.6")), "the same reader");
    let _ = std::fs::remove_dir_all(&dir);
}

fn linked_pair(name: &str) -> (Vec<u8>, Vec<u8>) {
    let pos = ("SV_Position", 1, 0, 0xf);
    let vs = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, (name, 0, 1, 0x3)]);
    let ps = container(0, &[pos, (name, 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
    (vs, ps)
}

#[test]
fn a_plan_stops_at_stop_on_its_clock_or_past_its_memory_and_a_stop_maps_to_its_outcome() {
    let (go, stop) = (AtomicBool::new(false), AtomicBool::new(true));
    assert_eq!(PlanBudget::with(&stop, PLAN_TIME, u64::MAX).tick(), Err(PlanStop::Cancelled));
    let mut timed = PlanBudget::with(&go, Duration::ZERO, u64::MAX);
    for _ in 1..CLOCK_EVERY {
        assert_eq!(timed.tick(), Ok(()));
    }
    assert_eq!(timed.tick(), Err(PlanStop::Time), "the clock is read every 256th step");
    let launching = || false;
    let mut yielding = PlanBudget::with(&go, PLAN_TIME, u64::MAX).yielding(&launching);
    for _ in 1..CLOCK_EVERY {
        assert_eq!(yielding.tick(), Ok(()));
    }
    assert_eq!(yielding.tick(), Err(PlanStop::Cancelled), "a waiting launch is looked for with the clock");
    assert_eq!(PlanBudget::with(&go, PLAN_TIME, 1).charge(2), Err(PlanStop::Memory));
    assert!((MIN_PLAN_BYTES..=MAX_PLAN_BYTES).contains(&PlanBudget::new(&go).bytes));

    let (vs, ps) = linked_pair("TEXCOORD");
    let blobs: HashMap<Key, Vec<u8>> = [(key_of(&vs), vs), (key_of(&ps), ps)].into_iter().collect();
    let groups = vec![blobs.keys().copied().collect::<Vec<Key>>()];
    let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
    let small = plan_d3d11(&groups, blob, None, &mut PlanBudget::with(&go, PLAN_TIME, 1));
    assert_eq!(small.err(), Some(PlanStop::Memory));
    let stopped_first = plan_d3d11(&groups, blob, None, &mut PlanBudget::with(&stop, PLAN_TIME, u64::MAX));
    assert_eq!(stopped_first.err(), Some(PlanStop::Cancelled), "before any item");

    assert!(matches!(stopped(PlanStop::Cancelled), Outcome::Stopped));
    assert!(matches!(stopped(PlanStop::Time), Outcome::Failed(f) if f.code.as_str() == "planTime"));
    assert!(matches!(stopped(PlanStop::Memory), Outcome::Failed(f) if f.code.as_str() == "planMemory"));
}

#[test]
fn an_intel_direct3d_11_plan_stays_within_the_games_cache_share_and_counts_the_rest_over_the_cache() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-plan-dx11-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (vs, ps) = linked_pair("TEXCOORD");
    let cs = container(5, &[], &[]);
    let (vk, pk, ck) = (key_of(&vs), key_of(&ps), key_of(&cs));
    let mut recording = pack::header();
    for (key, bytes) in [(vk, &vs), (pk, &ps), (ck, &cs)] {
        recording.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();

    let go = AtomicBool::new(false);
    let library = Library::load_for_plan(&dir, true, true);
    let intel = gpu::caps(Vendor::Intel);
    let (whole, _) = library.plan("dx11", intel, true, &mut unlimited(&go)).unwrap();
    assert_eq!((whole.items.len(), whole.left_out.over_cache), (2, 0), "far below what Intel keeps for one game");
    let small = Caps { cache_bytes_per_item: 256 << 20, ..intel };
    let (capped, _) = library.plan("dx11", small, true, &mut unlimited(&go)).unwrap();
    assert_eq!((capped.items, capped.left_out.over_cache), (whole.items.clone(), 0), "exactly at the cap");
    let tiny = Caps { cache_bytes_per_item: 512 << 20, ..intel };
    let (capped, _) = library.plan("dx11", tiny, true, &mut unlimited(&go)).unwrap();
    assert_eq!((capped.items, capped.left_out.over_cache), (whole.items[..1].to_vec(), 1), "its 512 MiB is the budget");
    let amd = Caps { cache_bytes_per_item: 512 << 20, ..gpu::caps(Vendor::Amd) };
    let (uncapped, _) = library.plan("dx11", amd, true, &mut unlimited(&go)).unwrap();
    assert_eq!(uncapped.left_out.over_cache, 0, "AMD's Direct3D 11 folder has no cap");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plan_past_its_memory_falls_back_to_the_recorded_shaders_and_without_any_keeps_its_stop() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-plan-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ((vf, pf), (vr, pr)) = (linked_pair("TEXCOORD"), linked_pair("COLOR"));
    let cs = container(5, &[], &[]);
    let (vfk, pfk, csk, vrk, prk) = (key_of(&vf), key_of(&pf), key_of(&cs), key_of(&vr), key_of(&pr));
    let mut stored = pack::header();
    for (key, bytes) in [(vfk, &vf), (pfk, &pf), (csk, &cs)] {
        stored.extend(pack::encode(&Record::Blob { key, bytes }));
    }
    std::fs::write(dir.join(LIBRARY_FILE), stored).unwrap();
    let (vfh, pfh, csh) = (hex::encode(vfk), hex::encode(pfk), hex::encode(csk));
    let index = format!(
        r#"{{"version":1,"reader":{},"files":{{"level0":{{"size":1,"mtime":1,"state":"shaders","groups":[["{vfh}","{pfh}","{csh}"]]}}}}}}"#,
        crate::backend::shaders::unity::READER_VERSION
    );
    std::fs::write(dir.join(INDEX_FILE), index).unwrap();
    let mut recording = pack::header();
    recording.extend(pack::encode(&Record::Blob { key: vrk, bytes: &vr }));
    recording.extend(pack::encode(&Record::Blob { key: prk, bytes: &pr }));
    std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();

    let go = AtomicBool::new(false);
    let library = Library::load_for_plan(&dir, true, true);
    let mut whole = unlimited(&go);
    let (plan, recorded_only) = library.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut whole).unwrap();
    assert_eq!((plan.items.len(), recorded_only), (3, false), "nothing changes within the limit");
    let mut alone = unlimited(&go);
    plan_d3d11(&library.recorded_groups(), |k| library.blob(k), None, &mut alone).unwrap();
    assert!(alone.used < whole.used);

    let mut tight = PlanBudget::with(&go, PLAN_TIME, alone.used);
    let (plan, recorded_only) = library.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut tight).unwrap();
    assert_eq!(plan.items, vec![Record::Pixel { vs: vrk, ps: prk }]);
    assert!(recorded_only);

    std::fs::remove_file(dir.join(RECORDING_FILE)).unwrap();
    let unrecorded = Library::load_for_plan(&dir, true, true);
    let mut tight = PlanBudget::with(&go, PLAN_TIME, alone.used);
    assert_eq!(unrecorded.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut tight).err(), Some(PlanStop::Memory));
    let _ = std::fs::remove_dir_all(&dir);
}

fn graphics(vs: Key, topology: u32) -> Record<'static> {
    use peebify_helpers::shaders::d3d12 as d12;
    Record::Graphics12(Box::new(d12::GraphicsPso {
        root_signature: [1; 20],
        shaders: [vs, [2; 20], d12::NONE, d12::NONE, d12::NONE],
        blend: d12::default_blend(),
        sample_mask: u32::MAX,
        rasterizer: d12::default_rasterizer(),
        depth_stencil: d12::default_depth_stencil(),
        input: Vec::new(),
        ib_strip_cut: 0,
        topology,
        num_render_targets: 1,
        rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
        dsv_format: 0,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    }))
}

fn unit_map(items: &[Record<'static>], keys: &[Key], vendor: Vendor) -> HashMap<Key, Vec<Key>> {
    items.iter().zip(keys).filter_map(|(it, k)| item_units(it, gpu::caps(vendor)).map(|u| (*k, u))).collect()
}

#[test]
fn a_scanned_pair_whose_shaders_are_both_compiled_is_not_pending_on_nvidia_or_intel() {
    use crate::backend::shaders::status::target_identity;
    use crate::backend::shaders::verdict::key_counts;
    let dir = std::env::temp_dir().join(format!("peebify-scan-cover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let items = vec![Record::Pixel { vs: [7; 20], ps: [8; 20] }, Record::Pixel { vs: [7; 20], ps: [9; 20] }];
    let (identity, state) = (target_identity("d", "Game.exe", "dx11"), GameState::default());
    let warmed_path = dir.join(WARMED_FILE);
    let units: HashSet<Key> = [[7; 20], [8; 20]].into_iter().collect();
    for (vendor, pending) in [(Vendor::Nvidia, 1), (Vendor::Amd, 2), (Vendor::Intel, 1)] {
        save_warmed(&warmed_path, &identity, &HashSet::new(), &units, &HashSet::new()).unwrap();
        let (keys, map) = planned_units(&items, gpu::caps(vendor));
        save_keys(&dir.join(PLAN_FILE), &identity, &keys.iter().copied().collect()).unwrap();
        cover_planned(&warmed_path, &identity, &state, &map, gpu::caps(vendor)).unwrap();
        assert_eq!(key_counts(&dir, &state, &identity, gpu::caps(vendor), false).pending, pending, "{vendor:?}");
    }
    save_warmed(&warmed_path, "other|Game.exe|dx11", &HashSet::new(), &units, &HashSet::new()).unwrap();
    let nvidia = gpu::caps(Vendor::Nvidia);
    cover_planned(&warmed_path, &identity, &state, &planned_units(&items, nvidia).1, nvidia).unwrap();
    assert!(load_warmed(&warmed_path, &state).unwrap().items.is_empty(), "units of another driver cover nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_compile_keeps_only_the_compiled_items_its_plan_still_has() {
    let mut warmed: HashSet<Key> = [[1; 20], [2; 20], [3; 20]].into_iter().collect();
    assert_eq!(trim_to_plan(&mut warmed, &[[2; 20], [3; 20], [4; 20]]), 1);
    assert_eq!(warmed, [[2; 20], [3; 20]].into_iter().collect());
    assert_eq!(trim_to_plan(&mut warmed, &[[3; 20], [2; 20]]), 0, "nothing more to drop");
    assert_eq!(trim_to_plan(&mut warmed, &[]), 2);
    assert!(warmed.is_empty());
}

#[test]
fn a_covered_or_duplicate_item_leaves_the_pack_and_the_first_contributor_stays() {
    let a = graphics([10; 20], 3);
    let variant = graphics([10; 20], 1);
    let b = graphics([11; 20], 3);
    let items = vec![a.clone(), variant.clone(), b.clone()];
    let item_keys: Vec<Key> = items.iter().map(item_key).collect();
    let map = unit_map(&items, &item_keys, Vendor::Nvidia);

    let mut warmed = HashSet::new();
    let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &HashSet::new(), &map);
    assert_eq!((out.pending.len(), out.covered, out.deduped), (2, 0, 1), "the state-only variant is a duplicate");

    let warmed_units: HashSet<Key> = item_units(&a, gpu::caps(Vendor::Nvidia)).unwrap().into_iter().collect();
    let mut warmed = HashSet::new();
    let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &warmed_units, &map);
    assert_eq!((out.pending.len(), out.covered), (1, 2), "a and its state-only variant are already compiled");
    assert!(warmed.contains(&item_key(&a)) && warmed.contains(&item_key(&variant)));

    let amd = unit_map(&items, &item_keys, Vendor::Amd);
    let mut warmed = HashSet::new();
    let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &HashSet::new(), &amd);
    assert_eq!(out.pending.len(), 3, "AMD keeps whole-record identity, so every variant compiles");
}

#[test]
fn a_d3d11_pair_whose_shaders_are_both_warmed_is_covered() {
    let pair = Record::Pixel { vs: [5; 20], ps: [6; 20] };
    let key = item_key(&pair);
    let units = item_units(&pair, gpu::caps(Vendor::Nvidia)).unwrap();
    let map: HashMap<Key, Vec<Key>> = [(key, units)].into_iter().collect();
    let warmed_units: HashSet<Key> = [[5; 20], [6; 20]].into_iter().collect();
    let mut warmed = HashSet::new();
    let out = to_compile_covered(vec![pair], &[key], &mut warmed, |_| false, &warmed_units, &map);
    assert_eq!((out.pending.len(), out.covered), (0, 1));
    assert!(warmed.contains(&key));
}

#[test]
fn known_d3d12_stages_in_a_new_combination_are_covered_and_a_new_root_signature_is_not() {
    let pso = |vs: u8, ps: u8, root: u8| match graphics([vs; 20], 3) {
        Record::Graphics12(mut pso) => {
            pso.shaders[1] = [ps; 20];
            pso.root_signature = [root; 20];
            Record::Graphics12(pso)
        }
        other => other,
    };
    let compiled = [pso(10, 20, 1), pso(11, 21, 1)];
    let warmed_units: HashSet<Key> =
        compiled.iter().flat_map(|item| item_units(item, gpu::caps(Vendor::Nvidia)).unwrap()).collect();
    let items = vec![pso(10, 21, 1), pso(11, 20, 1), pso(10, 20, 2)];
    let item_keys: Vec<Key> = items.iter().map(item_key).collect();
    let map = unit_map(&items, &item_keys, Vendor::Nvidia);
    let mut warmed = HashSet::new();
    let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &warmed_units, &map);
    assert_eq!((out.pending.len(), out.covered), (1, 2), "only the pipeline on a new root signature compiles");
    assert!(!warmed.contains(&item_keys[2]));
    let amd = unit_map(&items, &item_keys, Vendor::Amd);
    let out = to_compile_covered(items, &item_keys, &mut HashSet::new(), |_| false, &warmed_units, &amd);
    assert_eq!(out.pending.len(), 3, "AMD compiles each pipeline whole");
}

fn root(flags: u32, samplers: &[(u32, u32)]) -> Vec<u8> {
    let mut part = Vec::new();
    for v in [2, 0, 24, samplers.len() as u32, 24, flags] {
        part.extend(v.to_le_bytes());
    }
    for (register, anisotropy) in samplers {
        for v in [0x55, 3, 3, 3, 0, *anisotropy, 0, 0, 0, 0x7f7f_ffff, *register, 0, 0] {
            part.extend(v.to_le_bytes());
        }
    }
    built(&[(b"RTS0", part)])
}

struct Roots(HashMap<Key, Vec<u8>>);

impl Roots {
    fn new(roots: &[Vec<u8>]) -> Roots {
        Roots(roots.iter().map(|bytes| (key_of(bytes), bytes.clone())).collect())
    }

    fn left_out(&self, pipelines: &[Record], own: usize) -> Vec<usize> {
        let filtering = other_filtering(pipelines, own, |key| self.0.get(key).map(Vec::as_slice));
        let mut left_out: Vec<usize> = filtering.left_out.into_iter().collect();
        left_out.sort_unstable();
        left_out
    }
}

fn cs(root: &[u8], shader: u8) -> Record<'static> {
    use peebify_helpers::shaders::d3d12::ComputePso;
    Record::Compute12(ComputePso { root_signature: key_of(root), shader: [shader; 20], node_mask: 0, flags: 0 })
}

#[test]
fn the_texture_filtering_this_pc_recorded_is_kept_and_another_setting_of_a_shared_pipeline_left_out() {
    let (a1, a16, b1) = (root(0, &[(0, 1)]), root(0, &[(0, 16)]), root(1, &[(0, 1)]));
    let roots = Roots::new(&[a1.clone(), a16.clone(), b1.clone()]);
    let pipelines = [cs(&a16, 1), cs(&a1, 2), cs(&a16, 3)];
    assert_eq!(roots.left_out(&pipelines, 1), vec![1], "own 16x keeps the shared 16x and leaves out 1x");
    let filtering = other_filtering(&pipelines, 1, |key| roots.0.get(key).map(Vec::as_slice));
    assert_eq!(filtering.kept, vec![16]);

    let unrecorded = [cs(&a16, 1), cs(&a1, 2), cs(&b1, 3)];
    assert_eq!(roots.left_out(&unrecorded, 1), vec![1, 2], "the same samplers at 1x on a base this PC never saw");
    assert_eq!(roots.left_out(&[cs(&a1, 1), cs(&a16, 2)], 1), vec![1], "an own pipeline is never left out");
}

#[test]
fn without_a_recording_the_setting_most_shared_pipelines_use_is_kept_the_lowest_bytes_on_a_tie() {
    let (a4, a16) = (root(0, &[(0, 4)]), root(0, &[(0, 16)]));
    let roots = Roots::new(&[a4.clone(), a16.clone()]);
    let shared = [cs(&a4, 1), cs(&a4, 2), cs(&a4, 3), cs(&a16, 4)];
    assert_eq!(roots.left_out(&shared, 0), vec![3], "three at 4x against one at 16x");
    assert_eq!(roots.left_out(&[cs(&a16, 1), cs(&a4, 2)], 0), vec![0], "a tie, whatever the order");
    assert_eq!(roots.left_out(&[cs(&a4, 1), cs(&a16, 2)], 0), vec![1]);
    let flat = [cs(&a4, 1), cs(&a16, 2), cs(&a16, 3), cs(&a4, 4)];
    assert_eq!(roots.left_out(&flat, 0), vec![1, 2]);
}

#[test]
fn a_base_seen_at_one_setting_two_own_settings_and_unreadable_root_signatures_stay() {
    let (a4, a16, c1) = (root(0, &[(0, 4)]), root(0, &[(0, 16)]), root(2, &[(5, 1)]));
    let roots = Roots::new(&[a4.clone(), a16.clone(), c1.clone()]);
    let shared = [cs(&a4, 1), cs(&a4, 2), cs(&a16, 3), cs(&c1, 4)];
    assert_eq!(roots.left_out(&shared, 0), vec![2], "the samplers only base C has stay");
    assert!(roots.left_out(&[cs(&c1, 1), cs(&a4, 2), cs(&c1, 3)], 0).is_empty(), "no base at two settings");

    let a1 = root(0, &[(0, 1)]);
    let roots = Roots::new(&[a1.clone(), a4.clone(), a16.clone()]);
    let both = [cs(&a16, 1), cs(&a4, 2), cs(&a1, 3), cs(&a4, 4), cs(&a16, 5)];
    assert_eq!(roots.left_out(&both, 2), vec![2], "an own recording at two settings keeps both");

    let (none, junk) = (root(0, &[]), b"not a root signature".to_vec());
    let roots = Roots::new(&[a1.clone(), a16.clone(), none.clone(), junk.clone()]);
    let odd = [cs(&a16, 1), cs(&none, 2), cs(&junk, 3), cs(&[7; 20], 4), cs(&a1, 5)];
    assert_eq!(roots.left_out(&odd, 1), vec![4], "root signatures without samplers or unread pass through");
}

#[test]
fn a_plan_counts_the_shared_pipelines_left_out_for_another_texture_filtering_setting() {
    let dir = std::env::temp_dir().join(format!("peebify-shader-filtering-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (a1, a16) = (root(0, &[(0, 1)]), root(0, &[(0, 16)]));
    let blobs = |list: &[(&[u8], Key)]| -> Vec<u8> {
        let records = list.iter().map(|(bytes, key)| pack::encode(&Record::Blob { key: *key, bytes }));
        records.flatten().collect()
    };
    let shaders: Vec<(&[u8], Key)> = (1..=3).map(|n| (&b"compute"[..], [n; 20])).collect();
    let mut recording = pack::header();
    recording.extend(blobs(&[(&a16, key_of(&a16)), shaders[0]]));
    recording.extend(pack::encode(&cs(&a16, 1)));
    std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();
    let mut shared = pack::header();
    shared.extend(blobs(&[(&a1, key_of(&a1)), shaders[1], shaders[2]]));
    shared.extend(pack::encode(&cs(&a1, 2)));
    shared.extend(pack::encode(&cs(&a16, 3)));
    std::fs::write(dir.join(SHARED_FILE), shared).unwrap();

    let library = Library::load_for_plan(&dir, false, true);
    let plan = library.plan_d3d12(None, true, &mut unlimited(&AtomicBool::new(false))).unwrap();
    assert_eq!(plan.items, vec![cs(&a16, 1), cs(&a16, 3)]);
    assert_eq!((plan.variants, plan.left_out.total()), (1, 0), "kept apart from what is left out");
    let go = AtomicBool::new(false);
    assert_eq!(library.plan_d3d11(None, &mut unlimited(&go)).unwrap().variants, 0);
    let _ = std::fs::remove_dir_all(&dir);
}
