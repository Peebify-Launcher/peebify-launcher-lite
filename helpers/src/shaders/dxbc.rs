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

#[cfg(test)]
pub(crate) mod tests;
