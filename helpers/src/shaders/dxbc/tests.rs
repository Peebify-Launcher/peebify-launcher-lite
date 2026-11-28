// ------------ DXBC Containers Tests ------------
// Stages, signatures and bindings read from containers, resource counts, AMD's intrinsics space, carving
// containers out of a buffer, and when two stages link.

use super::*;

pub(crate) type Raw = (String, [u32; 7]);

pub(crate) fn element(name: &str, index: u32, sv: u32, register: u32, mask: u8) -> Raw {
    (name.to_string(), [index, sv, 3, register, mask as u32, 0, 0])
}

pub(crate) fn sig_chunk(elems: &[Raw], wide: bool) -> Vec<u8> {
    let stride = if wide { 32 } else { 24 };
    let mut head = Vec::new();
    head.extend((elems.len() as u32).to_le_bytes());
    head.extend(8u32.to_le_bytes());
    let names_at = 8 + elems.len() * stride;
    let mut names = Vec::new();
    for (name, v) in elems {
        if wide {
            head.extend(0u32.to_le_bytes());
        }
        for word in [(names_at + names.len()) as u32, v[0], v[1], v[2], v[3], v[4] | (v[5] << 8)] {
            head.extend(word.to_le_bytes());
        }
        if wide {
            head.extend(v[6].to_le_bytes());
        }
        names.extend(name.as_bytes());
        names.push(0);
    }
    head.extend(names);
    head
}

pub(crate) fn wrap(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut offsets = Vec::new();
    let base = HEADER + 4 * chunks.len();
    for (cc, data) in chunks {
        offsets.push((base + body.len()) as u32);
        body.extend(cc.iter());
        body.extend((data.len() as u32).to_le_bytes());
        body.extend(data);
    }
    let total = base + body.len();
    let mut out = MAGIC.to_vec();
    out.extend([0u8; 16]);
    out.extend(1u32.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend((chunks.len() as u32).to_le_bytes());
    for o in offsets {
        out.extend(o.to_le_bytes());
    }
    out.extend(body);
    out
}

pub(crate) fn program(kind: u32, version: u32, tokens: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for word in [(kind << 16) | version, 2 + tokens.len() as u32].iter().chain(tokens) {
        out.extend(word.to_le_bytes());
    }
    out
}

pub(crate) fn rdef(bindings: &[(u32, u32, u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    for word in [0u32, 0, bindings.len() as u32, 28, 0x0500_ffff, 0, 0] {
        out.extend(word.to_le_bytes());
    }
    for (kind, dimension, samples, point) in bindings {
        for word in [0u32, *kind, 5, *dimension, *samples, *point, 1, 0] {
            out.extend(word.to_le_bytes());
        }
    }
    out
}

pub(crate) fn container(kind: u32, inputs: &[Raw], outputs: &[Raw]) -> Vec<u8> {
    wrap(&[(b"ISGN", sig_chunk(inputs, false)), (b"OSGN", sig_chunk(outputs, false)), (b"SHEX", program(kind, 0x50, &[]))])
}

fn sv(name: &str, system_value: u32, component_type: u32, register: u32, mask: u8) -> Element {
    Element {
        name: name.into(),
        index: 0,
        system_value,
        component_type,
        register,
        mask,
        rw_mask: 0,
        min_precision: 0,
    }
}

fn plain(name: &str, register: u32, mask: u8) -> Element {
    sv(name, 0, 3, register, mask)
}

#[test]
fn only_list_primitives_draw_and_a_hull_pairs_with_a_domain_of_its_points_and_domain() {
    use primitive::{LINE, LINE_ADJ, POINT, TRIANGLE, TRIANGLE_ADJ};
    for drawn in [POINT, LINE, TRIANGLE, LINE_ADJ, TRIANGLE_ADJ] {
        assert!(primitive::drawable(drawn));
    }
    assert!(!primitive::drawable(0) && !primitive::drawable(11), "undefined and patch inputs");
    let hull = Declarations { input_points: 3, output_points: 4, domain: 3, ..Declarations::default() };
    let domain = Declarations { input_points: 4, domain: 3, ..Declarations::default() };
    assert!(tessellation_pairs(&hull, &domain));
    assert!(!tessellation_pairs(&hull, &Declarations { input_points: 3, ..domain.clone() }), "control points");
    assert!(!tessellation_pairs(&hull, &Declarations { domain: 2, ..domain.clone() }), "domain");
    assert!(!tessellation_pairs(&Declarations { input_points: 33, ..hull.clone() }, &domain), "33 control points");
    assert!(!tessellation_pairs(&Declarations { input_points: 0, ..hull }, &domain));
}

#[test]
fn reads_stage_and_signatures() {
    let vs = container(
        1,
        &[element("POSITION", 0, 0, 0, 0x7)],
        &[element("SV_Position", 0, 1, 0, 0xf), element("TEXCOORD", 0, 0, 1, 0x3)],
    );
    let c = Container::parse(&vs).unwrap();
    assert_eq!(c.stage(), Stage::Vertex);
    assert_eq!(c.version(), Some((5, 0)));
    assert_eq!(c.inputs()[0].name, "POSITION");
    assert_eq!(c.inputs()[0].components(), 3);
    assert_eq!(c.outputs().len(), 2);
    assert!(!c.is_dxil());
}

#[test]
fn a_pixel_shader_writing_the_stencil_reference_is_told_apart() {
    let target = element("SV_Target", 0, 0, 0, 0xf);
    let writes = container(0, &[], &[target.clone(), element("SV_StencilRef", 0, STENCIL_REF, u32::MAX, 0x1)]);
    let outputs = Container::parse(&writes).unwrap().outputs();
    assert!(outputs.iter().any(Element::is_stencil_ref));
    let plain = container(0, &[], &[target]);
    assert!(!Container::parse(&plain).unwrap().outputs().iter().any(Element::is_stencil_ref));
    assert!(sv("sv_stencilref", 0, 1, 0, 1).is_stencil_ref(), "by name when the system value is missing");
}

#[test]
fn wide_signatures_carry_masks_and_minimum_precision_and_5_1_is_told_apart() {
    let mut half = element("TEXCOORD", 2, 0, 1, 0xc);
    half.1[5] = 0x4;
    half.1[6] = 1;
    let ps = wrap(&[
        (b"ISG1", sig_chunk(&[element("SV_Position", 0, 1, 0, 0xf), half], true)),
        (b"PCSG", sig_chunk(&[element("SV_TessFactor", 0, 13, 0, 0x1)], false)),
        (b"SHEX", program(0, 0x51, &[])),
    ]);
    let c = Container::parse(&ps).unwrap();
    let inputs = c.inputs();
    assert_eq!((inputs[1].index, inputs[1].min_precision, inputs[1].read_mask()), (2, 1, 0x4));
    assert_eq!(inputs[1].written_mask(), 0x8, "as an output, the byte names what is never written");
    assert_eq!(c.patch_constants()[0].system_value, 13);
    assert_eq!(c.version(), Some((5, 1)));
}

#[test]
fn a_binding_carries_its_sample_count_and_says_whether_it_is_a_uav() {
    let bindings = rdef(&[(bind::TEXTURE, 6, 4, 3), (bind::UAV_STRUCTURED, 1, 0, 1)]);
    let c = wrap(&[(b"RDEF", bindings), (b"SHEX", program(0, 0x50, &[]))]);
    let bindings = Container::parse(&c).unwrap().bindings();
    assert_eq!((bindings[0].dimension, bindings[0].samples, bindings[0].point), (6, 4, 3));
    assert!(!bindings[0].is_uav() && bindings[1].is_uav());
}

pub(crate) fn rdef51(bindings: &[(u32, u32, u32, u32)]) -> Vec<u8> {
    let words = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let mut out = words(&[0, 0, bindings.len() as u32, 60, 0x0501_ffff, 0, 0]);
    out.extend(b"RD11");
    out.extend(words(&[60, 24, 32, 40, 36, 40, 0]));
    for (kind, point, count, space) in bindings {
        out.extend(words(&[0, *kind, 5, 4, 1, *point, *count, 0, *space, 0]));
    }
    out
}

#[test]
fn a_shader_stripped_of_its_rdef_part_gives_the_bindings_it_declares() {
    use bind::*;
    let dcl = |opcode: u32, field: u32, len: u32| opcode | (field << 11) | (len << 24);
    let one = 1 << 20;
    let sm50 = program(0, 0x50, &[
        dcl(op::DCL_CONSTANT_BUFFER, 0, 4), 2 << 20, 0, 4,
        dcl(op::DCL_SAMPLER, 0, 3), one, 1,
        dcl(op::DCL_RESOURCE, 3, 4), one, 2, 0x5555,
        dcl(op::DCL_RESOURCE, 4 | (4 << 5), 4), one, 3, 0x5555,
        dcl(op::DCL_UAV_STRUCTURED, 1 << 12, 4), one, 1, 16,
        dcl(op::DCL_RESOURCE_RAW, 0, 3), one, 4,
    ]);
    let c = wrap(&[(b"SHDR", sm50)]);
    let got: Vec<(u32, u32, u32, u32, u32)> = Container::parse(&c)
        .unwrap()
        .bindings()
        .iter()
        .map(|b| (b.kind, b.point, b.count, b.dimension, b.samples))
        .collect();
    let want = vec![
        (CBUFFER, 0, 1, 0, 0),
        (SAMPLER, 1, 1, 0, 0),
        (TEXTURE, 2, 1, 4, 0),
        (TEXTURE, 3, 1, 6, 4),
        (UAV_STRUCTURED_COUNTER, 1, 1, 1, 0),
        (BYTEADDRESS, 4, 1, 1, 0),
    ];
    assert_eq!(got, want, "a 2D texture, a 4-sample one and a structured UAV with a counter");

    let three = 3 << 20;
    let sm51 = program(0, 0x51, &[
        dcl(op::DCL_RESOURCE, 3, 7), three, 0, 3, 5, 0x5555, 2,
        dcl(op::DCL_SAMPLER, 0, 6), three, 1, 0, u32::MAX, 1,
        dcl(op::DCL_CONSTANT_BUFFER, 0, 7), three, 2, 1, 1, 8, 0,
    ]);
    let c = wrap(&[(b"SHEX", sm51)]);
    let bindings = Container::parse(&c).unwrap().bindings();
    let ranges: Vec<(u32, u32, u32)> = bindings.iter().map(|b| (b.point, b.count, b.space)).collect();
    assert_eq!(ranges, vec![(3, 3, 2), (0, u32::MAX, 1), (1, 1, 0)], "shader model 5.1 ranges with their spaces");
    assert!(bindings[1].unbounded());
    let counted = counts(&bindings);
    let of = |class: Class| counted[class as usize];
    assert_eq!((of(Class::Srv), of(Class::Sampler), of(Class::Cbv)), (3, 1, 1));

    let sampler = program(0, 0x50, &[dcl(op::DCL_SAMPLER, 0, 3), one, 1]);
    let with_rdef = wrap(&[(b"RDEF", rdef(&[(TEXTURE, 4, 0, 7)])), (b"SHDR", sampler)]);
    let read = Container::parse(&with_rdef).unwrap().bindings();
    assert_eq!((read.len(), read[0].kind, read[0].point), (1, TEXTURE, 7), "an RDEF part is read when there is one");
}

#[test]
fn resources_are_counted_per_class_with_an_unbounded_range_counted_once() {
    use bind::*;
    let declared = rdef51(&[
        (CBUFFER, 0, 1, 0),
        (CBUFFER, 3, 1, 0),
        (TEXTURE, 0, 4, 0),
        (TBUFFER, 5, 1, 0),
        (STRUCTURED, 6, 1, 0),
        (BYTEADDRESS, 7, 1, 0),
        (TEXTURE, 0, 0, 1),
        (UAV_TYPED, 0, 1, 0),
        (UAV_STRUCTURED, 1, 1, 0),
        (UAV_BYTEADDRESS, 2, 1, 0),
        (UAV_APPEND, 3, 1, 0),
        (UAV_CONSUME, 4, 1, 0),
        (UAV_STRUCTURED_COUNTER, 5, 1, 0),
        (SAMPLER, 0, 2, 0),
        (SAMPLER, 2, u32::MAX, 3),
        (12, 9, 1, 0),
    ]);
    let c = wrap(&[(b"RDEF", declared), (b"SHEX", program(0, 0x51, &[]))]);
    let bindings = Container::parse(&c).unwrap().bindings();
    assert_eq!((bindings[6].space, bindings[6].unbounded(), bindings[14].unbounded()), (1, true, true));
    let counted = counts(&bindings);
    let of = |class: Class| counted[class as usize];
    assert_eq!((of(Class::Cbv), of(Class::Srv), of(Class::Uav), of(Class::Sampler)), (2, 8, 6, 3));
    assert_eq!(bindings[15].class(), None, "a kind Direct3D 11 doesn't have");
}

fn psv0(spaces: &[u32], entry: usize) -> Vec<u8> {
    let words = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let mut out = words(&[8, 0, 0, spaces.len() as u32, entry as u32]);
    for space in spaces {
        let mut one = words(&[3, *space, 0, 0]);
        one.resize(entry, 0);
        out.extend(one);
    }
    out
}

#[test]
fn a_shader_binding_amds_intrinsics_space_is_found_in_psv0_or_rdef_and_a_malformed_psv0_names_none() {
    let dxil = |psv: Vec<u8>| wrap(&[(b"DXIL", program(5, 0x60, &[])), (b"PSV0", psv)]);
    let binds = |bytes: &[u8]| Container::parse(bytes).unwrap().binds_space(AMD_INTRINSICS_SPACE);
    assert!(binds(&dxil(psv0(&[0, AMD_INTRINSICS_SPACE], 24))), "entries of a later version are longer");
    assert!(binds(&dxil(psv0(&[AMD_INTRINSICS_SPACE], 16))));
    assert!(!binds(&dxil(psv0(&[0, 1], 16))), "other spaces");
    assert!(!binds(&dxil(psv0(&[], 16))), "no resources");
    let whole = psv0(&[0, AMD_INTRINSICS_SPACE], 16);
    assert!(!binds(&dxil(whole[..whole.len() - 4].to_vec())), "truncated");
    assert!(!binds(&dxil(psv0(&[AMD_INTRINSICS_SPACE], 12))), "an entry too short to hold its space");
    let mut far = psv0(&[AMD_INTRINSICS_SPACE], 16);
    far[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!binds(&dxil(far)), "runtime info past the end");
    let mut many = psv0(&[AMD_INTRINSICS_SPACE], 16);
    many[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(!binds(&dxil(many)), "more entries than the part holds");
    assert!(!binds(&dxil(vec![1, 2])), "cut inside its first word");
    let sm51 = rdef51(&[(bind::UAV_STRUCTURED, 0, 1, AMD_INTRINSICS_SPACE)]);
    let fxc = wrap(&[(b"RDEF", sm51), (b"SHEX", program(5, 0x51, &[]))]);
    assert!(binds(&fxc), "a shader model 5.1 binding in that space");
    assert!(!Container::parse(&fxc).unwrap().binds_space(0));
}

#[test]
fn carves_containers_out_of_noise() {
    let ps = container(0, &[element("SV_Position", 0, 1, 0, 0xf)], &[element("SV_Target", 0, 64, 0, 0xf)]);
    let mut noise = b"xxDXBCjunk".to_vec();
    noise.extend(&ps);
    noise.extend(b"tail");
    noise.extend(&ps);
    let found = carve(&noise);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].bytes(), &ps[..]);
    assert_eq!(found[1].stage(), Stage::Pixel);
}

#[test]
fn carving_finds_what_a_byte_by_byte_search_finds_in_a_large_buffer() {
    let ps = container(0, &[element("SV_Position", 0, 1, 0, 0xf)], &[element("SV_Target", 0, 64, 0, 0xf)]);
    let (mut noise, mut state) = (Vec::with_capacity(4 << 20), 0x2545_f491_4f6c_dd1du64);
    while noise.len() < 4 << 20 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend(state.to_le_bytes());
        if state % 4099 == 0 {
            noise.extend(&ps);
        } else if state % 1021 == 0 {
            noise.extend(MAGIC);
        }
    }
    let mut expected: Vec<&[u8]> = Vec::new();
    let mut at = 0;
    while let Some(found) = noise[at..].windows(4).position(|w| w == MAGIC) {
        let start = at + found;
        match Container::parse(&noise[start..]) {
            Some(c) => {
                at = start + c.bytes().len();
                expected.push(c.bytes());
            }
            None => at = start + 4,
        }
    }
    let carved: Vec<&[u8]> = carve(&noise).iter().map(Container::bytes).collect();
    assert!(carved.len() > 50, "{} containers", carved.len());
    assert_eq!(carved, expected);
}

#[test]
fn links_by_register_semantic_and_mask() {
    let vs_out = vec![sv("SV_Position", 1, 3, 0, 0xf), plain("TEXCOORD", 1, 0x3)];
    let mut ps_in = vs_out.clone();
    assert!(links(&vs_out, &ps_in, Stage::Pixel));
    ps_in[1].mask = 0x7;
    assert!(!links(&vs_out, &ps_in, Stage::Pixel));
    ps_in[1].mask = 0x1;
    ps_in.push(sv("SV_IsFrontFace", 9, 1, 2, 1));
    assert!(links(&vs_out, &ps_in, Stage::Pixel));
    assert!(!links(&vs_out[1..], &ps_in, Stage::Pixel));
}

#[test]
fn a_type_or_precision_mismatch_does_not_link() {
    let vs_out = vec![sv("SV_Position", 1, 3, 0, 0xf), plain("TEXCOORD", 1, 0x3)];
    let mut ps_in = vs_out.clone();
    ps_in[1].component_type = 1;
    assert!(!links(&vs_out, &ps_in, Stage::Pixel), "uint against float");
    ps_in[1].component_type = 3;
    ps_in[1].min_precision = 1;
    assert!(!links(&vs_out, &ps_in, Stage::Pixel), "min16float against float");
}

#[test]
fn only_inputs_the_rasterizer_makes_need_no_vertex_shader_output() {
    let vs_out = vec![sv("SV_Position", 1, 3, 0, 0xf)];
    for (name, system_value) in [("SV_PrimitiveID", 7), ("SV_InstanceID", 8), ("SV_IsFrontFace", 9), ("SV_SampleIndex", 10)] {
        let input = sv(name, system_value, 1, 1, 1);
        assert!(links(&vs_out, &[vs_out[0].clone(), input], Stage::Pixel), "{name}");
    }
    let clip = sv("SV_ClipDistance", 2, 3, 1, 1);
    assert!(!links(&vs_out, &[vs_out[0].clone(), clip.clone()], Stage::Pixel), "a clip distance must be written");
    assert!(links(&[vs_out[0].clone(), clip.clone()], &[vs_out[0].clone(), clip], Stage::Pixel));
}

#[test]
fn links_by_the_components_written_and_read() {
    let mut vs_out = vec![sv("SV_Position", 1, 3, 0, 0xf), plain("TEXCOORD", 1, 0xf)];
    vs_out[1].rw_mask = 0x8;
    let mut ps_in = vs_out.clone();
    ps_in[1].rw_mask = 0x9;
    assert!(!links(&vs_out, &ps_in, Stage::Pixel), "w is read but never written");
    ps_in[1].rw_mask = 0x3;
    assert!(links(&vs_out, &ps_in, Stage::Pixel), "w is declared but never read");
}

#[test]
fn sv_position_sits_in_the_same_register_and_control_points_carry_system_values() {
    let vs_out = vec![plain("TEXCOORD", 0, 0xf), sv("SV_Position", 1, 3, 1, 0xf)];
    let ps_in = vec![sv("SV_Position", 1, 3, 0, 0xf)];
    assert!(!links(&vs_out, &ps_in, Stage::Pixel));
    let hs_in = vec![sv("SV_Position", 1, 3, 0, 0xf)];
    assert!(!links(&[plain("TEXCOORD", 0, 0xf)], &hs_in, Stage::Hull), "the vertex shader must write it");
    assert!(links(&ps_in, &hs_in, Stage::Hull));
    let tess = vec![sv("SV_TessFactor", 11, 3, 1, 1)];
    assert!(links(&ps_in, &tess, Stage::Pixel) && !links(&ps_in, &tess, Stage::Domain));
    assert!(links(&[plain("TEXCOORD", 0, 0xf)], &[plain("TEXCOORD", 0, 0x3)], Stage::Geometry));
}

#[test]
fn signatures_compare_without_their_system_values() {
    let a = vec![sv("SV_Position", 1, 3, 0, 0xf), plain("texcoord", 1, 0x3)];
    let b = vec![plain("TEXCOORD", 1, 0xf)];
    assert!(same_signature(&a, &b));
    assert!(!same_signature(&a, &[plain("TEXCOORD", 2, 0x3)]));
    assert!(!same_signature(&a, &[sv("TEXCOORD", 0, 1, 1, 0x3)]));
}

#[test]
fn the_walk_reads_interpolation_primitives_control_points_and_class_linkage() {
    let input_ps = |mode: u32, register: u32| [0x0300_0062 | (mode << 11), 0x0010_1012, register];
    let mut tokens = vec![0x0100_086a];
    tokens.extend(input_ps(4, 0));
    tokens.extend([0x0300_0035, 3, 0xdead_beef]);
    tokens.extend(input_ps(1, 2));
    tokens.extend(input_ps(2, 2));
    tokens.extend([0x0500_0064 | (6 << 11), 0x8010_1012, 0x0000_0001, 3, 1]);
    let ps = wrap(&[(b"SHEX", program(0, 0x50, &tokens))]);
    let declared = Container::parse(&ps).unwrap().declarations();
    assert_eq!(&declared.interpolation[..4], &[4, 0, 1, 6], "the first declaration of a register counts");
    assert!(!declared.class_linkage);

    let gs = wrap(&[(b"SHDR", program(2, 0x40, &[0x0100_005d | (primitive::TRIANGLE_ADJ << 11)]))]);
    assert_eq!(Container::parse(&gs).unwrap().declarations().primitive, primitive::TRIANGLE_ADJ);
    let hs_tokens = [0x0100_0071, 0x0100_0093 | (3 << 11), 0x0100_0094 | (4 << 11), 0x0100_0095 | (3 << 11), 0x0100_0072];
    let hs = Container::parse(&wrap(&[(b"SHEX", program(3, 0x50, &hs_tokens))])).unwrap().declarations();
    assert_eq!((hs.input_points, hs.output_points, hs.domain), (3, 4, 3));
    let linked = wrap(&[(b"SHEX", program(0, 0x50, &[0x0300_0092, 0, 0]))]);
    assert!(Container::parse(&linked).unwrap().declarations().class_linkage);
    let cut = wrap(&[(b"SHEX", program(0, 0x50, &[0x0000_0062, 1]))]);
    assert_eq!(Container::parse(&cut).unwrap().declarations(), Declarations::default(), "a zero length ends the walk");
}

fn golden(fields: &[&str]) -> String {
    let body: String = fields.iter().map(|f| format!("    {f};\n")).collect();
    format!("struct Output\n{{\n{body}}};\n\nOutput main()\n{{\n    return (Output)0;\n}}\n")
}

#[test]
fn a_pass_through_pads_gaps_and_takes_each_register_mode() {
    let mut declared = Declarations::default();
    declared.interpolation[0] = 4;
    let inputs = vec![plain("TEXCOORD", 0, 0xc), sv("COLOR", 0, 1, 2, 0x1), sv("SV_IsFrontFace", 9, 1, 3, 0x1)];
    let hlsl = pass_through_hlsl(&inputs, &declared, Stage::Pixel).unwrap();
    assert_eq!(
        hlsl,
        golden(&[
            "noperspective float2 o0 : PEEBIFYPAD0",
            "noperspective float2 o1 : TEXCOORD",
            "linear float4 o2 : PEEBIFYPAD1",
            "nointerpolation uint o3 : COLOR",
            "nointerpolation float3 o4 : PEEBIFYPAD2",
            "float4 o5 : SV_Position",
        ])
    );
}

#[test]
fn a_pass_through_packs_nothing_after_a_system_value_and_keeps_minimum_precision() {
    let mut declared = Declarations::default();
    declared.interpolation[..3].copy_from_slice(&[4, 2, 2]);
    let mut half = plain("TEXCOORD", 2, 0x3);
    (half.index, half.min_precision) = (1, 1);
    let inputs = vec![sv("SV_Position", 1, 3, 0, 0xf), sv("SV_ClipDistance", 2, 3, 1, 0x1), half];
    let fields = [
        "noperspective float4 o0 : SV_Position",
        "linear float o1 : SV_ClipDistance",
        "linear min16float2 o2 : TEXCOORD1",
        "linear float2 o3 : PEEBIFYPAD0",
    ];
    assert_eq!(pass_through_hlsl(&inputs, &declared, Stage::Pixel).unwrap(), golden(&fields));
    let hull = pass_through_hlsl(&inputs[2..], &Declarations::default(), Stage::Hull).unwrap();
    assert_eq!(hull, golden(&["linear float4 o0 : PEEBIFYPAD0", "linear float4 o1 : PEEBIFYPAD1", "linear min16float2 o2 : TEXCOORD1", "linear float2 o3 : PEEBIFYPAD2"]), "no SV_Position for a hull shader");
}

#[test]
fn a_signature_fxc_could_not_have_made_gets_no_pass_through() {
    let none = Declarations::default();
    assert!(pass_through_hlsl(&[plain("A", 0, 0x3), plain("B", 0, 0x6)], &none, Stage::Pixel).is_none(), "overlap");
    assert!(pass_through_hlsl(&[plain("A", 0, 0x5)], &none, Stage::Pixel).is_none(), "not contiguous");
    assert!(pass_through_hlsl(&[plain("COLOR1", 0, 0x1)], &none, Stage::Pixel).is_none(), "a name ending in a digit");
    assert!(pass_through_hlsl(&[plain("A;B", 0, 0x1)], &none, Stage::Pixel).is_none());
    assert!(pass_through_hlsl(&[plain("A", 40, 0x1)], &none, Stage::Pixel).is_none(), "past the last register");
}

#[cfg(all(windows, feature = "shader-warm"))]
mod with_fxc {
    use super::super::*;

    fn shader(source: &str, target: &core::ffi::CStr) -> Vec<u8> {
        compile(source, target).unwrap_or_else(|(hr, message)| panic!("{hr:#010x}: {message}\n{source}"))
    }

    fn fed(consumer: &[u8], stage: Stage) -> bool {
        let c = Container::parse(consumer).unwrap();
        let hlsl = pass_through_hlsl(&c.inputs(), &c.declarations(), stage).unwrap();
        let vs = shader(&hlsl, c"vs_5_0");
        let vs = Container::parse(&vs).unwrap();
        assert_eq!((vs.stage(), vs.inputs().len()), (Stage::Vertex, 0));
        links(&vs.outputs(), &c.inputs(), stage)
    }

    const MIXED: &str = r#"
struct In {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    nointerpolation uint id : TEXCOORD1;
    float3 n : NORMAL;
    centroid float c : COLOR0;
    min16float2 h : TEXCOORD2;
    float clip : SV_ClipDistance0;
    float unused : TEXCOORD5;
    noperspective float2 e : TEXCOORD4;
    sample float f : TEXCOORD7;
    bool face : SV_IsFrontFace;
};
float4 main(In i) : SV_Target {
    return float4(i.uv, i.n.x + i.c + i.h.x + i.clip + i.e.y + i.f, (float)i.id + (i.face ? 1 : 0) + i.pos.x);
}"#;

    #[test]
    fn a_generated_vertex_shader_lines_up_with_pixel_shaders_fxc_made() {
        let ps = shader(MIXED, c"ps_5_0");
        let declared = Container::parse(&ps).unwrap().declarations();
        assert_eq!(&declared.interpolation[..9], &[4, 2, 1, 2, 3, 2, 4, 6, 1]);
        assert!(fed(&ps, Stage::Pixel));
        let bare = shader("float4 main(float2 uv : TEXCOORD3) : SV_Target { return uv.xyxy; }", c"ps_5_0");
        assert!(fed(&bare, Stage::Pixel), "SV_Position is added after the last register");
        let plain_after_system = shader(
            "float4 main(nointerpolation uint i : SV_InstanceID, uint p : SV_PrimitiveID, uint r : \
                 SV_RenderTargetArrayIndex) : SV_Target { return i + p + r; }",
            c"ps_5_0",
        );
        assert!(!fed(&plain_after_system, Stage::Pixel), "a layout fxc can't pack is caught, never drawn");
    }

    #[test]
    fn geometry_and_tessellation_stages_are_fed_and_read() {
        let gs = shader(
            "struct V { float4 pos : SV_Position; float3 n : NORMAL; nointerpolation uint m : MATERIAL; };\n\
                 [maxvertexcount(3)] void main(triangle V v[3], inout TriangleStream<V> s) \
                 { s.Append(v[0]); s.Append(v[1]); s.Append(v[2]); }",
            c"gs_5_0",
        );
        assert_eq!(Container::parse(&gs).unwrap().declarations().primitive, primitive::TRIANGLE);
        assert!(fed(&gs, Stage::Geometry));

        let common = "struct CP { float4 pos : SV_Position; float2 uv : TEXCOORD0; };\n\
                          struct PC { float e[3] : SV_TessFactor; float i : SV_InsideTessFactor; float k : KEEP; };\n";
        let hs = shader(
            &format!(
                "{common}PC patch(InputPatch<CP, 3> p) {{ PC o; o.e[0] = o.e[1] = o.e[2] = p[0].uv.x; o.i = 1; \
                     o.k = 2; return o; }}\n[domain(\"tri\")] [partitioning(\"integer\")] \
                     [outputtopology(\"triangle_cw\")] [outputcontrolpoints(3)] [patchconstantfunc(\"patch\")]\n\
                     CP main(InputPatch<CP, 3> p, uint i : SV_OutputControlPointID) {{ return p[i]; }}"
            ),
            c"hs_5_0",
        );
        let ds = shader(
            &format!(
                "{common}[domain(\"tri\")] float4 main(PC pc, float3 b : SV_DomainLocation, \
                     const OutputPatch<CP, 3> p) : SV_Position {{ return p[0].pos * b.x + p[1].pos * b.y + \
                     p[2].pos * b.z + pc.k + p[0].uv.x; }}"
            ),
            c"ds_5_0",
        );
        let (hs, ds) = (Container::parse(&hs).unwrap(), Container::parse(&ds).unwrap());
        let (h, d) = (hs.declarations(), ds.declarations());
        assert_eq!((h.input_points, h.output_points, h.domain, d.input_points, d.domain), (3, 3, 2, 3, 2));
        assert!(same_signature(&hs.outputs(), &ds.inputs()) && links(&hs.outputs(), &ds.inputs(), Stage::Domain));
        assert!(same_signature(&hs.patch_constants(), &ds.patch_constants()));
        assert!(fed(hs.bytes(), Stage::Hull));
    }

    #[test]
    fn class_linkage_is_seen_in_what_fxc_writes() {
        let linked = shader(
            "interface I { float4 f(); }; class A : I { float4 f() { return 1; } };\n\
                 class B : I { float4 v; float4 f() { return v; } }; I g;\n\
                 float4 main() : SV_Target { return g.f(); }",
            c"ps_5_0",
        );
        assert!(Container::parse(&linked).unwrap().declarations().class_linkage);
        assert!(compile("not hlsl", c"vs_5_0").is_err());
    }
}
