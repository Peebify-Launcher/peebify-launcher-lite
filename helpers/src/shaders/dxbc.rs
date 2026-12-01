// ------------ DXBC Containers ------------
// Reads Direct3D shader containers (DXBC, with DXIL inside): stage, version, signatures, bindings, declarations.
// Also tells whether two stages link and writes a pass-through vertex shader for a stage nothing feeds.

use super::rootsig;

const MAGIC: &[u8; 4] = b"DXBC";
const HEADER: usize = 32;
const MAX_CHUNKS: usize = 64;
const LAST_PASSED_ON: u32 = 5;
const STENCIL_REF: u32 = 69;
const MAX_INPUT_REGISTERS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Other,
}

impl Stage {
    // Maps the program's stage number to a stage, with Other for anything unknown.
    fn from_kind(kind: u32) -> Stage {
        match kind {
            0 => Stage::Pixel,
            1 => Stage::Vertex,
            2 => Stage::Geometry,
            3 => Stage::Hull,
            4 => Stage::Domain,
            5 => Stage::Compute,
            _ => Stage::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub index: u32,
    pub system_value: u32,
    pub component_type: u32,
    pub register: u32,
    pub mask: u8,
    pub rw_mask: u8,
    pub min_precision: u32,
}

impl Element {
    // Tells whether the element is the position, by system value or by name.
    pub fn is_position(&self) -> bool {
        self.system_value == 1 || self.name.eq_ignore_ascii_case("SV_Position")
    }

    // Tells whether the element is the stencil reference, by system value or by name.
    pub fn is_stencil_ref(&self) -> bool {
        self.system_value == STENCIL_REF || self.name.eq_ignore_ascii_case("SV_StencilRef")
    }

    // Tells whether the element comes from a vertex buffer rather than the system.
    pub fn from_vertex_buffer(&self) -> bool {
        self.system_value == 0
    }

    // Returns how many components the element spans, up to its highest used one.
    pub fn components(&self) -> u32 {
        8 - (self.mask & 0x0f).leading_zeros()
    }

    // Returns the components an input element actually reads.
    pub fn read_mask(&self) -> u8 {
        self.mask & self.rw_mask & 0x0f
    }

    // Returns the components an output element always writes.
    pub fn written_mask(&self) -> u8 {
        self.mask & !self.rw_mask & 0x0f
    }

    // Tells whether the element holds signed or unsigned integers.
    fn is_integer(&self) -> bool {
        matches!(self.component_type, 1 | 2)
    }

    // Tells whether the element is a system value, by its value or an SV_ name.
    fn is_system(&self) -> bool {
        self.system_value != 0 || self.name.get(..3).is_some_and(|head| head.eq_ignore_ascii_case("SV_"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub kind: u32,
    pub dimension: u32,
    pub samples: u32,
    pub point: u32,
    pub count: u32,
    pub space: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Srv,
    Uav,
    Cbv,
    Sampler,
}

pub type Counts = [u32; 4];

impl Binding {
    // Tells whether the binding is any kind of UAV.
    pub fn is_uav(&self) -> bool {
        matches!(self.kind, bind::UAV_TYPED | bind::UAV_STRUCTURED | bind::UAV_BYTEADDRESS..=bind::UAV_STRUCTURED_COUNTER)
    }

    // Returns whether the binding is an SRV, UAV, CBV or sampler, or none for other kinds.
    pub fn class(&self) -> Option<Class> {
        match self.kind {
            bind::CBUFFER => Some(Class::Cbv),
            bind::TBUFFER | bind::TEXTURE | bind::STRUCTURED | bind::BYTEADDRESS => Some(Class::Srv),
            bind::SAMPLER => Some(Class::Sampler),
            _ if self.is_uav() => Some(Class::Uav),
            _ => None,
        }
    }

    // Tells whether the binding is an unbounded array.
    pub fn unbounded(&self) -> bool {
        self.count == 0 || self.count == u32::MAX
    }
}

// Counts the registers each binding class uses, counting an unbounded array as one.
pub fn counts(bindings: &[Binding]) -> Counts {
    let mut out = [0u32; 4];
    for binding in bindings {
        if let Some(class) = binding.class() {
            let each = if binding.unbounded() { 1 } else { binding.count };
            out[class as usize] = out[class as usize].saturating_add(each);
        }
    }
    out
}

pub mod bind {
    pub const CBUFFER: u32 = 0;
    pub const TBUFFER: u32 = 1;
    pub const TEXTURE: u32 = 2;
    pub const SAMPLER: u32 = 3;
    pub const UAV_TYPED: u32 = 4;
    pub const STRUCTURED: u32 = 5;
    pub const UAV_STRUCTURED: u32 = 6;
    pub const BYTEADDRESS: u32 = 7;
    pub const UAV_BYTEADDRESS: u32 = 8;
    pub const UAV_APPEND: u32 = 9;
    pub const UAV_CONSUME: u32 = 10;
    pub const UAV_STRUCTURED_COUNTER: u32 = 11;
}

#[derive(Clone, Copy)]
pub struct Container<'a> {
    bytes: &'a [u8],
}

// Reads a little-endian 32-bit number at an offset, or none past the end.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// Reads a null-terminated UTF-8 string at an offset, or none when it is not one.
fn cstr(bytes: &[u8], at: usize) -> Option<String> {
    let rest = bytes.get(at..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&rest[..end]).ok().map(str::to_string)
}

impl<'a> Container<'a> {
    // Checks a DXBC header and its part table, trimming to the stated size, or returns none.
    pub fn parse(bytes: &'a [u8]) -> Option<Container<'a>> {
        if bytes.get(..4)? != MAGIC || u32_at(bytes, 20)? != 1 {
            return None;
        }
        let size = u32_at(bytes, 24)? as usize;
        let count = u32_at(bytes, 28)? as usize;
        if count == 0 || count > MAX_CHUNKS || size < HEADER + 4 * count || size > bytes.len() {
            return None;
        }
        let bytes = &bytes[..size];
        for i in 0..count {
            let at = u32_at(bytes, HEADER + 4 * i)? as usize;
            let len = u32_at(bytes, at + 4)? as usize;
            if at < HEADER + 4 * count || at.checked_add(8 + len)? > size {
                return None;
            }
        }
        Some(Container { bytes })
    }

    // Returns the container's bytes, trimmed to its stated size.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    // Returns each part's four-letter name and its data, in order.
    pub(super) fn parts(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + 'a {
        let bytes = self.bytes;
        let count = u32_at(bytes, 28).unwrap_or(0) as usize;
        (0..count).filter_map(move |i| {
            let at = u32_at(bytes, HEADER + 4 * i)? as usize;
            let len = u32_at(bytes, at + 4)? as usize;
            Some((bytes.get(at..at + 4)?, bytes.get(at + 8..at + 8 + len)?))
        })
    }

    // Returns the data of the first part with the given name, or none.
    pub fn chunk(&self, fourcc: &[u8; 4]) -> Option<&'a [u8]> {
        self.parts().find(|(name, _)| name == fourcc).map(|(_, data)| data)
    }

    // Tells whether the container holds only a root signature.
    pub fn is_root_signature(&self) -> bool {
        self.parts().all(|(name, _)| name == rootsig::PART)
    }

    // Tells whether the container holds a DXIL program.
    pub fn is_dxil(&self) -> bool {
        self.chunk(b"DXIL").is_some()
    }

    // Returns the DXBC program part, or none for DXIL-only containers.
    fn program(&self) -> Option<&'a [u8]> {
        self.chunk(b"SHEX").or_else(|| self.chunk(b"SHDR"))
    }

    // Returns the shader's stage from its program, or Other when it has none.
    pub fn stage(&self) -> Stage {
        match self.program().or_else(|| self.chunk(b"DXIL")).and_then(|p| u32_at(p, 0)) {
            Some(version) => Stage::from_kind(version >> 16),
            None => Stage::Other,
        }
    }

    // Returns the shader model's major and minor version from a DXBC program.
    pub fn version(&self) -> Option<(u32, u32)> {
        let token = u32_at(self.program()?, 0)?;
        Some(((token >> 4) & 0xf, token & 0xf))
    }

    // Returns the program's declarations, or empty ones when it has no DXBC program.
    pub fn declarations(&self) -> Declarations {
        self.program().map(declarations).unwrap_or_default()
    }

    // Returns the input signature, preferring the wide form, or empty when there is none.
    pub fn inputs(&self) -> Vec<Element> {
        if let Some(chunk) = self.chunk(b"ISG1") {
            return signature(chunk, 32, 4);
        }
        self.chunk(b"ISGN")
            .map(|c| signature(c, 24, 0))
            .unwrap_or_default()
    }

    // Returns the output signature from whichever form the container has, or empty.
    pub fn outputs(&self) -> Vec<Element> {
        if let Some(chunk) = self.chunk(b"OSG1") {
            return signature(chunk, 32, 4);
        }
        if let Some(chunk) = self.chunk(b"OSG5") {
            return signature(chunk, 28, 4);
        }
        self.chunk(b"OSGN")
            .map(|c| signature(c, 24, 0))
            .unwrap_or_default()
    }

    // Returns the patch constant signature, preferring the wide form, or empty.
    pub fn patch_constants(&self) -> Vec<Element> {
        if let Some(chunk) = self.chunk(b"PSG1") {
            return signature(chunk, 32, 4);
        }
        self.chunk(b"PCSG")
            .map(|c| signature(c, 24, 0))
            .unwrap_or_default()
    }

    // Returns the bindings from the reflection part, or from the declarations when it is stripped.
    pub fn bindings(&self) -> Vec<Binding> {
        match self.chunk(b"RDEF") {
            Some(chunk) => bindings(chunk),
            None => self.program().map(declared_bindings).unwrap_or_default(),
        }
    }

    // Tells whether the shader binds anything in the given register space.
    pub fn binds_space(&self, space: u32) -> bool {
        self.bindings().iter().any(|binding| binding.space == space)
            || self.chunk(b"PSV0").is_some_and(|chunk| psv_spaces(chunk).contains(&space))
    }
}

// ------------ Register Spaces ------------
// AMD's shader intrinsics bind a UAV in a reserved space that only a device with intrinsics on accepts.
// A DXIL shader names its spaces in its PSV0 part, and a malformed part gives no spaces.
pub const AMD_INTRINSICS_SPACE: u32 = 0x7FFF_0ADE;
const PSV_RESOURCE_MIN: usize = 16;

// Returns the register spaces listed in a PSV0 part, or none when it is malformed.
fn psv_spaces(chunk: &[u8]) -> Vec<u32> {
    let read = || -> Option<Vec<u32>> {
        let at = 4usize.checked_add(u32_at(chunk, 0)? as usize)?;
        let count = u32_at(chunk, at)? as usize;
        if count == 0 {
            return Some(Vec::new());
        }
        let size = u32_at(chunk, at + 4)? as usize;
        let first = at + 8;
        let end = first.checked_add(count.checked_mul(size)?)?;
        if size < PSV_RESOURCE_MIN || end > chunk.len() {
            return None;
        }
        (0..count).map(|i| u32_at(chunk, first + i * size + 4)).collect()
    };
    read().unwrap_or_default()
}

// Reads a signature part's elements, or nothing at all when any element is malformed.
fn signature(chunk: &[u8], stride: usize, lead: usize) -> Vec<Element> {
    let (Some(count), Some(first)) = (u32_at(chunk, 0), u32_at(chunk, 4)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..(count as usize).min(128) {
        let at = first as usize + i * stride + lead;
        let read = || -> Option<Element> {
            let masks = u32_at(chunk, at + 20)?;
            Some(Element {
                name: cstr(chunk, u32_at(chunk, at)? as usize)?,
                index: u32_at(chunk, at + 4)?,
                system_value: u32_at(chunk, at + 8)?,
                component_type: u32_at(chunk, at + 12)?,
                register: u32_at(chunk, at + 16)?,
                mask: (masks & 0xff) as u8,
                rw_mask: ((masks >> 8) & 0xff) as u8,
                min_precision: if stride == 32 { u32_at(chunk, at + 24)? } else { 0 },
            })
        };
        match read() {
            Some(e) => out.push(e),
            None => return Vec::new(),
        }
    }
    out
}

// Reads the bindings from a reflection part, or nothing at all when any is malformed.
fn bindings(chunk: &[u8]) -> Vec<Binding> {
    let (Some(count), Some(first)) = (u32_at(chunk, 8), u32_at(chunk, 12)) else {
        return Vec::new();
    };
    let stride = match chunk.get(28..32) {
        Some(b"RD11") => u32_at(chunk, 52).unwrap_or(32) as usize,
        _ => 32,
    };
    if !(32..=64).contains(&stride) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..(count as usize).min(512) {
        let at = first as usize + i * stride;
        let read = || -> Option<Binding> {
            Some(Binding {
                kind: u32_at(chunk, at + 4)?,
                dimension: u32_at(chunk, at + 12)?,
                samples: u32_at(chunk, at + 16)?,
                point: u32_at(chunk, at + 20)?,
                count: u32_at(chunk, at + 24)?,
                space: if stride >= 40 { u32_at(chunk, at + 32)? } else { 0 },
            })
        };
        match read() {
            Some(b) => out.push(b),
            None => return Vec::new(),
        }
    }
    out
}

// Finds every valid DXBC container inside a block of bytes, such as a game file.
pub fn carve(data: &[u8]) -> Vec<Container<'_>> {
    let finder = memchr::memmem::Finder::new(MAGIC);
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = finder.find(&data[at..]) {
        let start = at + found;
        match Container::parse(&data[start..]) {
            Some(c) => {
                at = start + c.bytes.len();
                out.push(c);
            }
            None => at = start + 4,
        }
    }
    out
}

// ------------ Declarations ------------
// Hull shaders pair with domain shaders on 1 to 32 matching control points and the same domain.
// A shader stripped of its RDEF part has its bindings read from its resource declarations instead.
mod op {
    pub const CUSTOM_DATA: u32 = 0x35;
    pub const DCL_RESOURCE: u32 = 0x58;
    pub const DCL_CONSTANT_BUFFER: u32 = 0x59;
    pub const DCL_SAMPLER: u32 = 0x5a;
    pub const DCL_UAV_TYPED: u32 = 0x9c;
    pub const DCL_UAV_RAW: u32 = 0x9d;
    pub const DCL_UAV_STRUCTURED: u32 = 0x9e;
    pub const DCL_RESOURCE_RAW: u32 = 0xa1;
    pub const DCL_RESOURCE_STRUCTURED: u32 = 0xa2;
    pub const GS_INPUT_PRIMITIVE: u32 = 0x5d;
    pub const INPUT_PS: u32 = 0x62;
    pub const INPUT_PS_SIV: u32 = 0x64;
    pub const FUNCTION_BODY: u32 = 0x90;
    pub const INTERFACE: u32 = 0x92;
    pub const INPUT_CONTROL_POINTS: u32 = 0x93;
    pub const OUTPUT_CONTROL_POINTS: u32 = 0x94;
    pub const TESS_DOMAIN: u32 = 0x95;
}

pub mod interpolation {
    pub const CONSTANT: u32 = 1;
    pub const LINEAR: u32 = 2;
}

pub mod primitive {
    pub const POINT: u32 = 1;
    pub const LINE: u32 = 2;
    pub const TRIANGLE: u32 = 3;
    pub const LINE_ADJ: u32 = 6;
    pub const TRIANGLE_ADJ: u32 = 7;

    // Tells whether a geometry shader input primitive is one that can be drawn.
    pub fn drawable(primitive: u32) -> bool {
        matches!(primitive, POINT | LINE | TRIANGLE | LINE_ADJ | TRIANGLE_ADJ)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declarations {
    pub interpolation: [u8; MAX_INPUT_REGISTERS],
    pub class_linkage: bool,
    pub primitive: u32,
    pub input_points: u32,
    pub output_points: u32,
    pub domain: u32,
}

// Tells whether a hull shader and a domain shader can be used together.
pub fn tessellation_pairs(hull: &Declarations, domain: &Declarations) -> bool {
    hull.output_points == domain.input_points && hull.domain == domain.domain && (1..=32).contains(&hull.input_points)
}

// Returns the token after the one at the position and any extended tokens it carries.
fn past_extended(program: &[u8], mut at: usize) -> Option<usize> {
    while u32_at(program, at * 4)? & 0x8000_0000 != 0 {
        at += 1;
    }
    Some(at + 1)
}

// Returns the register an input declaration names, or none for any other operand shape.
fn input_register(program: &[u8], at: usize) -> Option<u32> {
    let operand_at = past_extended(program, at)?;
    let operand = u32_at(program, operand_at * 4)?;
    let one_immediate_index = (operand >> 20) & 0x3 == 1 && (operand >> 22) & 0x7 == 0;
    one_immediate_index.then(|| u32_at(program, past_extended(program, operand_at)? * 4)).flatten()
}

// Walks the program's instructions, giving each one's position, opcode token and length.
fn instructions(program: &[u8]) -> impl Iterator<Item = (usize, u32, usize)> + '_ {
    let words = u32_at(program, 4).map_or(0, |n| (n as usize).min(program.len() / 4));
    let mut at = 2;
    std::iter::from_fn(move || {
        let token = u32_at(program, at * 4).filter(|_| at < words)?;
        let len = match token & 0x7ff {
            op::CUSTOM_DATA => u32_at(program, at * 4 + 4).unwrap_or(0) as usize,
            _ => ((token >> 24) & 0x7f) as usize,
        };
        if len == 0 {
            return None;
        }
        let instruction = (at, token, len);
        at += len;
        Some(instruction)
    })
}

// Collects interpolation, class linkage, primitive and tessellation facts from a program.
fn declarations(program: &[u8]) -> Declarations {
    let mut out = Declarations::default();
    for (at, token, _) in instructions(program) {
        let field = token >> 11;
        match token & 0x7ff {
            op::INPUT_PS..=op::INPUT_PS_SIV => {
                let slot = input_register(program, at).and_then(|r| out.interpolation.get_mut(r as usize));
                if let Some(slot) = slot.filter(|slot| **slot == 0) {
                    *slot = (field & 0xf) as u8;
                }
            }
            op::GS_INPUT_PRIMITIVE => out.primitive = field & 0x3f,
            op::INPUT_CONTROL_POINTS => out.input_points = field & 0x3f,
            op::OUTPUT_CONTROL_POINTS => out.output_points = field & 0x3f,
            op::TESS_DOMAIN => out.domain = field & 0x3,
            op::FUNCTION_BODY..=op::INTERFACE => out.class_linkage = true,
            _ => {}
        }
    }
    out
}

const SRV_DIMENSION: [u32; 13] = [0, 1, 2, 4, 6, 8, 9, 3, 5, 7, 10, 1, 1];
const HAS_COUNTER: u32 = 1 << 23;

// Returns the bindings a program declares, for shaders stripped of their reflection part.
fn declared_bindings(program: &[u8]) -> Vec<Binding> {
    instructions(program).filter_map(|(at, token, len)| declared(program, at, token, len)).collect()
}

// Turns one resource declaration into a binding, or none for other instructions.
fn declared(program: &[u8], at: usize, token: u32, len: usize) -> Option<Binding> {
    let kind = match token & 0x7ff {
        op::DCL_CONSTANT_BUFFER => bind::CBUFFER,
        op::DCL_SAMPLER => bind::SAMPLER,
        op::DCL_RESOURCE => bind::TEXTURE,
        op::DCL_RESOURCE_RAW => bind::BYTEADDRESS,
        op::DCL_RESOURCE_STRUCTURED => bind::STRUCTURED,
        op::DCL_UAV_TYPED => bind::UAV_TYPED,
        op::DCL_UAV_RAW => bind::UAV_BYTEADDRESS,
        op::DCL_UAV_STRUCTURED if token & HAS_COUNTER != 0 => bind::UAV_STRUCTURED_COUNTER,
        op::DCL_UAV_STRUCTURED => bind::UAV_STRUCTURED,
        _ => return None,
    };
    let operand_at = past_extended(program, at)?;
    let operand = u32_at(program, operand_at * 4)?;
    let indices = ((operand >> 20) & 0x3) as usize;
    if (0..indices).any(|i| (operand >> (22 + 3 * i)) & 0x7 != 0) {
        return None;
    }
    let first = past_extended(program, operand_at)?;
    let index = |i: usize| u32_at(program, (first + i) * 4);
    let (point, count, space) = match indices {
        1 | 2 => (index(0)?, 1, 0),
        3 => {
            let (low, high) = (index(1)?, index(2)?);
            let count = if high == u32::MAX { u32::MAX } else { high.checked_sub(low)? + 1 };
            (low, count, u32_at(program, (at + len - 1) * 4)?)
        }
        _ => return None,
    };
    let (dimension, samples) = match kind {
        bind::TEXTURE | bind::UAV_TYPED => {
            let dimension = SRV_DIMENSION.get(((token >> 11) & 0x1f) as usize).copied().unwrap_or(0);
            (dimension, if kind == bind::TEXTURE { (token >> 16) & 0x7f } else { 0 })
        }
        bind::CBUFFER | bind::SAMPLER => (0, 0),
        _ => (1, 0),
    };
    Some(Binding { kind, dimension, samples, point, count, space })
}

// ------------ Linking ------------
// Each input of the next stage needs a matching output (semantic, index, register, mask, type, precision) unless the
// rasterizer or input assembler makes it, never for hull or domain inputs; a pixel shader needs SV_Position written.

// Tells whether one stage's outputs feed every input the next stage needs.
pub fn links(outputs: &[Element], inputs: &[Element], consumer: Stage) -> bool {
    let control_points = matches!(consumer, Stage::Hull | Stage::Domain);
    if consumer == Stage::Pixel && !outputs.iter().any(Element::is_position) {
        return false;
    }
    inputs.iter().all(|input| {
        (!control_points && input.system_value > LAST_PASSED_ON) || outputs.iter().any(|out| feeds(out, input))
    })
}

// Tells whether an output feeds the input, matching name, place, type and written parts.
fn feeds(out: &Element, input: &Element) -> bool {
    out.register == input.register
        && out.index == input.index
        && out.name.eq_ignore_ascii_case(&input.name)
        && out.mask & input.mask == input.mask
        && input.read_mask() & !out.written_mask() == 0
        && out.component_type == input.component_type
        && out.min_precision == input.min_precision
}

// Tells whether two signatures hold the same non-system elements, in any order.
pub fn same_signature(a: &[Element], b: &[Element]) -> bool {
    let plain = |elements: &[Element]| {
        let mut out: Vec<(u32, String, u32, u32)> = elements
            .iter()
            .filter(|e| e.system_value == 0)
            .map(|e| (e.register, e.name.to_ascii_uppercase(), e.index, e.component_type))
            .collect();
        out.sort();
        out
    };
    plain(a) == plain(b)
}

// ------------ Pass-through Vertex Shader ------------
// HLSL for a vertex shader writing every input a consumer reads, laid out the way fxc packs outputs (registers in
// order, gaps padded, zero values); a pixel shader always gets SV_Position. None when fxc didn't make that layout.

// Returns the HLSL interpolation modifier for a declared mode.
fn modifier(mode: u32) -> &'static str {
    match mode {
        interpolation::CONSTANT => "nointerpolation ",
        3 => "centroid ",
        4 => "noperspective ",
        5 => "noperspective centroid ",
        6 => "sample ",
        7 => "noperspective sample ",
        _ => "linear ",
    }
}

// Returns the HLSL type for an element's precision, type and width.
fn hlsl_type(e: &Element) -> String {
    let base = match (e.min_precision, e.component_type) {
        (1, _) => "min16float",
        (2, _) => "min10float",
        (4, _) => "min16int",
        (5, _) => "min16uint",
        (_, 1) => "uint",
        (_, 2) => "int",
        _ => "float",
    };
    match (e.mask & 0xf).count_ones() {
        1 => base.to_string(),
        width => format!("{base}{width}"),
    }
}

// Returns the element's HLSL semantic, or none when its name cannot be written in HLSL.
fn semantic(e: &Element) -> Option<String> {
    let mut chars = e.name.chars();
    let starts = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let fits = starts && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !fits || e.name.ends_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(match e.index {
        0 => e.name.clone(),
        index => format!("{}{index}", e.name),
    })
}

// Writes HLSL for a vertex shader feeding these inputs, or none when fxc's layout cannot match.
pub fn pass_through_hlsl(inputs: &[Element], declared: &Declarations, consumer: Stage) -> Option<String> {
    let written: Vec<&Element> =
        inputs.iter().filter(|e| e.system_value <= LAST_PASSED_ON && e.mask & 0xf != 0).collect();
    let top = written.iter().map(|e| e.register as usize).max();
    if top.is_some_and(|top| top >= MAX_INPUT_REGISTERS) {
        return None;
    }
    let mut fields = Vec::new();
    let mut pads = 0;
    let mut pad = |fields: &mut Vec<String>, modifier: &str, width: u32| {
        let ty = if width == 1 { "float".to_string() } else { format!("float{width}") };
        fields.push(format!("{modifier}{ty} o{} : PEEBIFYPAD{pads}", fields.len()));
        pads += 1;
    };
    for register in 0..top.map_or(0, |top| top + 1) {
        let mut here: Vec<&Element> = written.iter().copied().filter(|e| e.register as usize == register).collect();
        here.sort_by_key(|e| e.mask.trailing_zeros());
        let mode = match u32::from(declared.interpolation[register]) {
            0 if here.iter().any(|e| e.is_integer()) => interpolation::CONSTANT,
            0 => interpolation::LINEAR,
            mode => mode,
        };
        let modifier = modifier(mode);
        let (mut next, mut closed) = (0, false);
        for e in here {
            let mask = u32::from(e.mask & 0xf);
            let (first, width) = (mask.trailing_zeros(), mask.count_ones());
            if mask >> first != (1 << width) - 1 || first < next {
                return None;
            }
            if first > next {
                pad(&mut fields, modifier, first - next);
            }
            fields.push(format!("{modifier}{} o{} : {}", hlsl_type(e), fields.len(), semantic(e)?));
            (next, closed) = (first + width, e.is_system());
        }
        if next < 4 && !closed {
            pad(&mut fields, modifier, 4 - next);
        }
    }
    if consumer == Stage::Pixel && !written.iter().any(|e| e.is_position()) {
        fields.push(format!("float4 o{} : SV_Position", fields.len()));
    }
    let body: String = fields.iter().map(|field| format!("    {field};\n")).collect();
    Some(format!("struct Output\n{{\n{body}}};\n\nOutput main()\n{{\n    return (Output)0;\n}}\n"))
}

// ------------ Compiling HLSL ------------
// The HLSL compiler Windows ships, d3dcompiler_47.dll, loaded once and from System32 alone. A failure comes back with
// its HRESULT and the compiler's message.
#[cfg(all(windows, feature = "shader-warm"))]
type D3DCompile = unsafe extern "system" fn(
    *const core::ffi::c_void,
    usize,
    *const u8,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
    *const u8,
    *const u8,
    u32,
    u32,
    *mut *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> i32;

// Loads the HLSL compiler from System32 once, or none when it is missing.
#[cfg(all(windows, feature = "shader-warm"))]
fn compiler() -> Option<D3DCompile> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    static COMPILER: std::sync::OnceLock<Option<D3DCompile>> = std::sync::OnceLock::new();
    *COMPILER.get_or_init(|| {
        let name = crate::common::wide("d3dcompiler_47.dll");
        let module = unsafe { LoadLibraryExW(name.as_ptr(), core::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return None;
        }
        let found = unsafe { GetProcAddress(module, c"D3DCompile".as_ptr().cast()) }?;
        Some(unsafe { core::mem::transmute::<unsafe extern "system" fn() -> isize, D3DCompile>(found) })
    })
}

// Compiles HLSL to bytecode, failing with the HRESULT and the compiler's message.
#[cfg(all(windows, feature = "shader-warm"))]
pub fn compile(source: &str, target: &core::ffi::CStr) -> Result<Vec<u8>, (u32, String)> {
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    const MOD_NOT_FOUND: u32 = 0x8007_007e;
    let run = compiler().ok_or((MOD_NOT_FOUND, "d3dcompiler_47.dll could not be loaded from System32".into()))?;
    let (mut code, mut errors) = (core::ptr::null_mut(), core::ptr::null_mut());
    let hr = unsafe {
        run(
            source.as_ptr().cast(),
            source.len(),
            c"peebify".as_ptr().cast(),
            core::ptr::null(),
            core::ptr::null(),
            c"main".as_ptr().cast(),
            target.as_ptr().cast(),
            0,
            0,
            &mut code,
            &mut errors,
        )
    };
    let blob = |raw: *mut core::ffi::c_void| (!raw.is_null()).then(|| unsafe { ID3DBlob::from_raw(raw) });
    let bytes = |blob: &ID3DBlob| unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
    };
    let (code, errors) = (blob(code), blob(errors));
    match code {
        Some(code) if hr >= 0 => Ok(bytes(&code)),
        _ => {
            let message = errors.map(|e| String::from_utf8_lossy(&bytes(&e)).trim_end_matches('\0').trim().to_string());
            Err((hr as u32, message.unwrap_or_default()))
        }
    }
}

// ------------ DXBC Containers Tests ------------
// Stages, signatures and bindings read from containers, resource counts, AMD's intrinsics space, carving
// containers out of a buffer, and when two stages link.
#[cfg(test)]
pub(crate) mod tests {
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
        wrap(&[
            (b"ISGN", sig_chunk(inputs, false)),
            (b"OSGN", sig_chunk(outputs, false)),
            (b"SHEX", program(kind, 0x50, &[])),
        ])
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
        assert_eq!(
            (read.len(), read[0].kind, read[0].point),
            (1, TEXTURE, 7),
            "an RDEF part is read when there is one"
        );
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
        for (name, system_value) in
            [("SV_PrimitiveID", 7), ("SV_InstanceID", 8), ("SV_IsFrontFace", 9), ("SV_SampleIndex", 10)]
        {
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
        let hs_tokens =
            [0x0100_0071, 0x0100_0093 | (3 << 11), 0x0100_0094 | (4 << 11), 0x0100_0095 | (3 << 11), 0x0100_0072];
        let hs = Container::parse(&wrap(&[(b"SHEX", program(3, 0x50, &hs_tokens))])).unwrap().declarations();
        assert_eq!((hs.input_points, hs.output_points, hs.domain), (3, 4, 3));
        let linked = wrap(&[(b"SHEX", program(0, 0x50, &[0x0300_0092, 0, 0]))]);
        assert!(Container::parse(&linked).unwrap().declarations().class_linkage);
        let cut = wrap(&[(b"SHEX", program(0, 0x50, &[0x0000_0062, 1]))]);
        assert_eq!(
            Container::parse(&cut).unwrap().declarations(),
            Declarations::default(),
            "a zero length ends the walk"
        );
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
        assert_eq!(
            hull,
            golden(&[
                "linear float4 o0 : PEEBIFYPAD0",
                "linear float4 o1 : PEEBIFYPAD1",
                "linear min16float2 o2 : TEXCOORD1",
                "linear float2 o3 : PEEBIFYPAD2"
            ]),
            "no SV_Position for a hull shader"
        );
    }

    #[test]
    fn a_signature_fxc_could_not_have_made_gets_no_pass_through() {
        let none = Declarations::default();
        assert!(pass_through_hlsl(&[plain("A", 0, 0x3), plain("B", 0, 0x6)], &none, Stage::Pixel).is_none(), "overlap");
        assert!(pass_through_hlsl(&[plain("A", 0, 0x5)], &none, Stage::Pixel).is_none(), "not contiguous");
        assert!(
            pass_through_hlsl(&[plain("COLOR1", 0, 0x1)], &none, Stage::Pixel).is_none(),
            "a name ending in a digit"
        );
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
}
