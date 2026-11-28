// ------------ Serialized Root Signatures ------------
// Reads a Direct3D 12 root signature as a game serialized it, bare or as the RTS0 part of a DXBC container: whether it
// stays within bounds, the registers it gives each stage, its static samplers and a key that ignores how they filter.

use super::dxbc::{bind, Binding, Class, Container, Stage};
use super::pack::{sha1_of, Key};

pub(super) const PART: &[u8; 4] = b"RTS0";
const MAGIC: &[u8; 4] = b"DXBC";
const HEADER: usize = 24;
const PARAMETER: usize = 12;
const MAX_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 4096;
const FILTERING: usize = 40;
const ANISOTROPY_AT: usize = 20;

pub struct Samplers<'a> {
    pub set: &'a [u8],
    pub base: Key,
    desc: usize,
}

impl Samplers<'_> {
    // Gives the highest anisotropy the static samplers ask for, kept between 1 and 16.
    pub fn anisotropy(&self) -> u32 {
        let each = self.set.chunks_exact(self.desc).filter_map(|desc| u32_at(desc, ANISOTROPY_AT));
        each.map(|anisotropy| anisotropy.clamp(1, 16)).max().unwrap_or(1)
    }
}

// Reads a little-endian 32-bit number at an offset, or none past the end.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// Gives the byte span of a table in the part, or none when it starts in the header or runs past the end.
fn table(part: &[u8], count: usize, offset: usize, size: usize) -> Option<std::ops::Range<usize>> {
    let end = count.checked_mul(size)?.checked_add(offset)?;
    (count == 0 || (offset >= HEADER && end <= part.len())).then_some(offset..end)
}

struct Layout {
    sampler: usize,
    range: usize,
    descriptor: usize,
    parameters: std::ops::Range<usize>,
    samplers: std::ops::Range<usize>,
}

// Reads the entry sizes and the parameter and sampler tables, spending from the entry count left.
fn layout(part: &[u8], left: &mut usize) -> Option<Layout> {
    let at = |offset: usize| u32_at(part, offset).map(|v| v as usize);
    if part.len() < HEADER || part.len() > MAX_BYTES {
        return None;
    }
    let (sampler, range, descriptor) = match at(0)? {
        1 => (52, 20, 8),
        2 => (52, 24, 12),
        3 => (56, 24, 12),
        _ => return None,
    };
    let (parameters, samplers) = (at(4)?, at(12)?);
    *left = left.checked_sub(parameters)?.checked_sub(samplers)?;
    let parameters = table(part, parameters, at(8)?, PARAMETER)?;
    let samplers = table(part, samplers, at(16)?, sampler)?;
    Some(Layout { sampler, range, descriptor, parameters, samplers })
}

// Gives the root signature part of a DXBC container, or the bytes as they are when bare.
fn part(bytes: &[u8]) -> Option<&[u8]> {
    match bytes.get(..4) == Some(MAGIC) {
        true => Container::parse(bytes)?.chunk(PART),
        false => Some(bytes),
    }
}

// Gives the static samplers and a key with their filtering cleared, or none when there are none.
pub fn static_samplers(bytes: &[u8]) -> Option<Samplers<'_>> {
    let part = part(bytes)?;
    let mut left = MAX_ENTRIES;
    let Layout { sampler, samplers, .. } = layout(part, &mut left)?;
    if samplers.is_empty() {
        return None;
    }
    let mut cleared = part.to_vec();
    for at in samplers.clone().step_by(sampler) {
        cleared[at..at + FILTERING].fill(0);
    }
    Some(Samplers { set: &part[samplers], base: sha1_of(&cleared), desc: sampler })
}

// ------------ What Each Stage Is Given ------------
// Every register a root signature gives, with its visibility: descriptor table ranges, root descriptors and constants
// as one register, static samplers as sampler registers. A stage it denies root access is given none of them.
pub const ALLOW_INPUT_LAYOUT: u32 = 0x1;
const UNBOUNDED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    Table,
    Descriptor,
    Constants,
    Static,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub class: Class,
    pub count: u32,
    pub base: u32,
    pub space: u32,
    pub visibility: u32,
    pub holder: Holder,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranges {
    pub flags: u32,
    pub ranges: Vec<Range>,
}

// Turns a descriptor range type into its register class.
fn range_class(kind: u32) -> Option<Class> {
    match kind {
        0 => Some(Class::Srv),
        1 => Some(Class::Uav),
        2 => Some(Class::Cbv),
        3 => Some(Class::Sampler),
        _ => None,
    }
}

// Turns a root descriptor parameter type into its register class.
fn descriptor_class(kind: u32) -> Option<Class> {
    match kind {
        2 => Some(Class::Cbv),
        3 => Some(Class::Srv),
        4 => Some(Class::Uav),
        _ => None,
    }
}

// Lists every register the root signature gives, with visibility and what holds it, plus its flags.
pub fn ranges(bytes: &[u8]) -> Option<Ranges> {
    let part = part(bytes)?;
    let at = |offset: usize| u32_at(part, offset);
    let mut left = MAX_ENTRIES;
    let layout = layout(part, &mut left)?;
    let mut ranges = Vec::new();
    for parameter in layout.parameters.step_by(PARAMETER) {
        let (kind, visibility, payload) = (at(parameter)?, at(parameter + 4)?, at(parameter + 8)? as usize);
        let one = |class: Class, holder: Holder| -> Option<Range> {
            Some(Range { class, count: 1, base: at(payload)?, space: at(payload + 4)?, visibility, holder })
        };
        match kind {
            0 => {
                let count = at(payload)? as usize;
                left = left.checked_sub(count)?;
                for range in table(part, count, at(payload + 4)? as usize, layout.range)?.step_by(layout.range) {
                    let class = range_class(at(range)?)?;
                    let (count, base, space) = (at(range + 4)?, at(range + 8)?, at(range + 12)?);
                    ranges.push(Range { class, count, base, space, visibility, holder: Holder::Table });
                }
            }
            1 => ranges.push(one(Class::Cbv, Holder::Constants)?),
            _ => ranges.push(one(descriptor_class(kind)?, Holder::Descriptor)?),
        }
    }
    for sampler in layout.samplers.step_by(layout.sampler) {
        let (base, space, visibility) = (at(sampler + 40)?, at(sampler + 44)?, at(sampler + 48)?);
        ranges.push(Range { class: Class::Sampler, count: 1, base, space, visibility, holder: Holder::Static });
    }
    Some(Ranges { flags: at(20)?, ranges })
}

// Gives a stage's visibility value and the flag that denies it root access.
fn visibility_of(stage: Stage) -> Option<(u32, u32)> {
    match stage {
        Stage::Vertex => Some((1, 0x2)),
        Stage::Hull => Some((2, 0x4)),
        Stage::Domain => Some((3, 0x8)),
        Stage::Geometry => Some((4, 0x10)),
        Stage::Pixel => Some((5, 0x20)),
        Stage::Compute => Some((0, 0)),
        Stage::Other => None,
    }
}

// Tells whether a range given by the root signature holds a shader's binding.
fn holds(range: &Range, binding: &Binding) -> bool {
    if binding.class() != Some(range.class) || binding.space != range.space || binding.point < range.base {
        return false;
    }
    let wanted = if binding.unbounded() { 1 } else { binding.count.max(1) };
    let single = !binding.unbounded() && wanted == 1 && binding.point == range.base;
    let buffer = matches!(binding.kind, bind::STRUCTURED | bind::BYTEADDRESS | bind::UAV_STRUCTURED..=bind::UAV_BYTEADDRESS);
    match range.holder {
        Holder::Table => {
            let end = u64::from(range.base) + u64::from(range.count);
            range.count == UNBOUNDED || u64::from(binding.point) + u64::from(wanted) <= end
        }
        Holder::Constants | Holder::Static => single,
        Holder::Descriptor => single && (range.class == Class::Cbv || buffer),
    }
}

// Finds the first binding a stage needs that the root signature doesn't give, or none when all are.
pub fn uncovered<'b>(given: &Ranges, stage: Stage, bindings: &'b [Binding]) -> Option<&'b Binding> {
    let Some((visibility, deny)) = visibility_of(stage) else {
        return bindings.first();
    };
    let seen: Vec<&Range> =
        given.ranges.iter().filter(|range| range.visibility == 0 || range.visibility == visibility).collect();
    let open = given.flags & deny == 0;
    bindings.iter().find(|binding| !open || !seen.iter().any(|range| holds(range, binding)))
}

// ------------ Within Bounds ------------
// A root signature from elsewhere is at most 64 KiB, version 1 to 3, has every table inside its part and at most 4096
// parameters, static samplers and descriptor ranges in all, counted before any range table is walked.

// Tells whether every part of a root signature from elsewhere stays within size and count limits.
pub fn root_signature_ok(container: &Container) -> bool {
    let mut left = MAX_ENTRIES;
    container.bytes().len() <= MAX_BYTES && container.parts().all(|(_, part)| within_bounds(part, &mut left).is_some())
}

// Checks that every parameter and range table of a part lies inside it, spending from the entry count.
fn within_bounds(part: &[u8], left: &mut usize) -> Option<()> {
    let at = |offset: usize| u32_at(part, offset).map(|v| v as usize);
    let layout = layout(part, left)?;
    let mut tables = Vec::new();
    for parameter in layout.parameters.step_by(PARAMETER) {
        let (kind, payload) = (at(parameter)?, at(parameter + 8)?);
        let size = match kind {
            0 => 8,
            1 => 12,
            2..=4 => layout.descriptor,
            _ => return None,
        };
        table(part, 1, payload, size)?;
        if kind == 0 {
            let ranges = at(payload)?;
            *left = left.checked_sub(ranges)?;
            tables.push((ranges, at(payload + 4)?));
        }
    }
    for (ranges, offset) in tables {
        table(part, ranges, offset, layout.range)?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::super::dxbc::tests::{container, program, wrap};
    use super::*;

    fn sampler(desc: usize, filter: u32, anisotropy: u32, register: u32, space: u32, visibility: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [filter, 3, 3, 3, 0, anisotropy, 0, 0, 0, 0x7f7f_ffff, register, space, visibility] {
            out.extend(v.to_le_bytes());
        }
        out.resize(desc, 0);
        out
    }

    fn signature(version: u32, parameters: &[[u32; 3]], samplers: &[Vec<u8>]) -> Vec<u8> {
        let params_at = HEADER as u32;
        let samplers_at = params_at + (PARAMETER * parameters.len()) as u32;
        let mut out = Vec::new();
        for v in [version, parameters.len() as u32, params_at, samplers.len() as u32, samplers_at, 0] {
            out.extend(v.to_le_bytes());
        }
        for parameter in parameters {
            for v in parameter {
                out.extend(v.to_le_bytes());
            }
        }
        for s in samplers {
            out.extend(s);
        }
        out
    }

    fn contained(part: &[u8]) -> Vec<u8> {
        let base = 36u32;
        let mut out = MAGIC.to_vec();
        out.extend([0u8; 16]);
        for v in [1, base + 8 + part.len() as u32, 1, base] {
            out.extend(v.to_le_bytes());
        }
        out.extend(PART);
        out.extend((part.len() as u32).to_le_bytes());
        out.extend(part);
        out
    }

    #[test]
    fn the_samplers_are_read_bare_and_from_a_container_at_every_version() {
        for (version, desc) in [(1, 52), (2, 52), (3, 56)] {
            let samplers = [sampler(desc, 0x55, 16, 0, 0, 0), sampler(desc, 0x15, 1, 1, 0, 5)];
            let bare = signature(version, &[[0, 0, 0]], &samplers);
            for bytes in [bare.clone(), contained(&bare)] {
                let read = static_samplers(&bytes).expect("a root signature with samplers");
                assert_eq!(read.set, samplers.concat().as_slice(), "version {version}");
                assert_eq!(read.anisotropy(), 16);
            }
            assert_eq!(static_samplers(&contained(&bare)).unwrap().base, static_samplers(&bare).unwrap().base);
        }
    }

    #[test]
    fn a_root_signature_that_runs_past_its_end_or_has_no_samplers_gives_nothing() {
        let samplers = [sampler(52, 0x55, 16, 0, 0, 0)];
        let good = signature(1, &[], &samplers);
        assert!(static_samplers(&good).is_some());
        assert!(static_samplers(&good[..good.len() - 1]).is_none(), "the last sampler is cut");
        let mut far = good.clone();
        far[16..20].copy_from_slice(&1000u32.to_le_bytes());
        assert!(static_samplers(&far).is_none(), "samplers past the end");
        let mut inside = good.clone();
        inside[16..20].copy_from_slice(&4u32.to_le_bytes());
        assert!(static_samplers(&inside).is_none(), "samplers inside the header");
        let mut many = good.clone();
        many[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(static_samplers(&many).is_none(), "a count that would overrun");
        let mut params = good.clone();
        params[4..8].copy_from_slice(&10u32.to_le_bytes());
        assert!(static_samplers(&params).is_none(), "parameters past the end");
        let mut version = good.clone();
        version[0] = 4;
        assert!(static_samplers(&version).is_none(), "an unknown version");
        assert!(static_samplers(&signature(2, &[[0, 0, 0]], &[])).is_none(), "no static samplers");
        assert!(static_samplers(&good[..20]).is_none());
        assert!(static_samplers(b"DXBC and not a container").is_none());
    }

    #[test]
    fn the_base_ignores_only_how_the_samplers_filter() {
        let base = |filter: u32, anisotropy: u32, register: u32, space: u32, visibility: u32, parameter: u32| {
            let samplers = [sampler(56, filter, anisotropy, register, space, visibility), sampler(56, 0x15, 1, 1, 0, 0)];
            static_samplers(&signature(3, &[[parameter, 0, 0]], &samplers)).unwrap().base
        };
        let first = base(0x55, 16, 0, 0, 0, 0);
        assert_eq!(first, base(0x15, 1, 0, 0, 0, 0), "another filter and anisotropy");
        assert_ne!(first, base(0x55, 16, 2, 0, 0, 0), "another register");
        assert_ne!(first, base(0x55, 16, 0, 1, 0, 0), "another space");
        assert_ne!(first, base(0x55, 16, 0, 0, 5, 0), "another visibility");
        assert_ne!(first, base(0x55, 16, 0, 0, 0, 1), "another parameter");
    }

    #[test]
    fn the_anisotropy_is_the_highest_and_kept_within_range() {
        let samplers = [sampler(52, 0x55, 0, 0, 0, 0), sampler(52, 0x55, 64, 1, 0, 0)];
        assert_eq!(static_samplers(&signature(1, &[], &samplers)).unwrap().anisotropy(), 16);
        let low = [sampler(52, 0x15, 0, 0, 0, 0)];
        assert_eq!(static_samplers(&signature(1, &[], &low)).unwrap().anisotropy(), 1);
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    type Table<'a> = (u32, &'a [[u32; 4]]);

    fn serialized(version: u32, flags: u32, tables: &[Table], roots: &[[u32; 4]], samplers: &[Vec<u8>]) -> Vec<u8> {
        let range = if version == 1 { 20 } else { 24 };
        let payloads_at = HEADER + PARAMETER * (tables.len() + roots.len());
        let root_size = |kind: u32| if kind == 1 || version > 1 { 12 } else { 8 };
        let payload_size = 8 * tables.len() + roots.iter().map(|root| root_size(root[0])).sum::<usize>();
        let (mut parameters, mut payloads, mut listed) = (Vec::new(), Vec::new(), Vec::new());
        let mut next = payloads_at + payload_size;
        for (visibility, ranges) in tables {
            parameters.extend(words(&[0, *visibility, (payloads_at + payloads.len()) as u32]));
            payloads.extend(words(&[ranges.len() as u32, next as u32]));
            for [kind, count, base, space] in ranges.iter() {
                listed.extend(words(&[*kind, *count, *base, *space, 0]));
                listed.extend(if version > 1 { words(&[0]) } else { Vec::new() });
            }
            next += range * ranges.len();
        }
        for [kind, visibility, register, space] in roots {
            parameters.extend(words(&[*kind, *visibility, (payloads_at + payloads.len()) as u32]));
            payloads.extend(words(&[*register, *space, 4]));
            payloads.truncate(payloads.len() + root_size(*kind) - 12);
        }
        let mut out = words(&[version, (tables.len() + roots.len()) as u32, HEADER as u32, samplers.len() as u32]);
        out.extend(words(&[next as u32, flags]));
        out.extend([parameters, payloads, listed, samplers.concat()].concat());
        out
    }

    fn binding(kind: u32, point: u32, count: u32, space: u32) -> Binding {
        Binding { kind, dimension: 4, samples: 0, point, count, space }
    }

    #[test]
    fn the_registers_each_stage_is_given_are_read_bare_and_from_a_container_at_every_version() {
        for (version, desc) in [(1, 52), (2, 52), (3, 56)] {
            let tables: &[Table] = &[(0, &[[0, 4, 0, 0], [2, 1, 1, 0]]), (5, &[[3, UNBOUNDED, 0, 1]])];
            let samplers = [sampler(desc, 0x55, 16, 2, 0, 5)];
            let bytes = serialized(version, ALLOW_INPUT_LAYOUT, tables, &[[1, 1, 0, 0], [3, 0, 7, 2]], &samplers);
            let range =
                |class, count, base, space, visibility, holder| Range { class, count, base, space, visibility, holder };
            let expected = vec![
                range(Class::Srv, 4, 0, 0, 0, Holder::Table),
                range(Class::Cbv, 1, 1, 0, 0, Holder::Table),
                range(Class::Sampler, UNBOUNDED, 0, 1, 5, Holder::Table),
                range(Class::Cbv, 1, 0, 0, 1, Holder::Constants),
                range(Class::Srv, 1, 7, 2, 0, Holder::Descriptor),
                range(Class::Sampler, 1, 2, 0, 5, Holder::Static),
            ];
            for bytes in [bytes.clone(), contained(&bytes)] {
                let read = Ranges { flags: ALLOW_INPUT_LAYOUT, ranges: expected.clone() };
                assert_eq!(ranges(&bytes), Some(read), "{version}");
            }
            assert_eq!(ranges(&bytes[..bytes.len() - 1]), None, "the last sampler is cut");
            let mut unknown = bytes.clone();
            let first_range = HEADER + 4 * PARAMETER + 16 + 12 + if version == 1 { 8 } else { 12 };
            unknown[first_range..first_range + 4].copy_from_slice(&7u32.to_le_bytes());
            assert_eq!(ranges(&unknown), None, "a range of no known type");
        }
    }

    #[test]
    fn a_stage_is_covered_only_by_registers_it_can_see_and_that_can_hold_its_resources() {
        let tables: &[Table] = &[(0, &[[0, 4, 0, 0], [2, 2, 0, 0]]), (5, &[[0, UNBOUNDED, 0, 1]])];
        let roots = [[4, 0, 0, 0], [3, 0, 5, 0]];
        let given = ranges(&serialized(2, 0, tables, &roots, &[sampler(52, 0x55, 16, 0, 0, 5)])).unwrap();
        let ps = [
            binding(bind::CBUFFER, 1, 1, 0),
            binding(bind::TEXTURE, 0, 4, 0),
            binding(bind::TEXTURE, 3, 0, 1),
            binding(bind::SAMPLER, 0, 1, 0),
            binding(bind::UAV_STRUCTURED, 0, 1, 0),
            binding(bind::STRUCTURED, 5, 1, 0),
            binding(bind::TEXTURE, 2, 0, 0),
        ];
        assert_eq!(uncovered(&given, Stage::Pixel, &ps), None, "an unbounded array needs only its first register");
        let other_space = binding(bind::TEXTURE, 0, 1, 2);
        assert_eq!(uncovered(&given, Stage::Pixel, &[ps[0].clone(), other_space.clone()]), Some(&other_space));
        assert_eq!(uncovered(&given, Stage::Vertex, &ps[2..3]), Some(&ps[2]), "a table only the pixel stage sees");
        assert_eq!(uncovered(&given, Stage::Vertex, &ps[3..4]), Some(&ps[3]), "a static sampler for pixels");
        let wide = [binding(bind::TEXTURE, 2, 3, 0)];
        assert_eq!(uncovered(&given, Stage::Pixel, &wide), Some(&wide[0]), "an array past its range");
        let texture = [binding(bind::TEXTURE, 5, 1, 0)];
        assert_eq!(uncovered(&given, Stage::Pixel, &texture), Some(&texture[0]), "a texture in a root descriptor");
        assert_eq!(uncovered(&given, Stage::Compute, &ps[..2]), None);
        assert_eq!(uncovered(&given, Stage::Compute, &ps[2..3]), Some(&ps[2]), "compute sees only what all stages see");
        let denied = ranges(&serialized(2, 0x20, tables, &roots, &[])).unwrap();
        assert_eq!(uncovered(&denied, Stage::Pixel, &ps[..1]), Some(&ps[0]));
        assert_eq!(uncovered(&denied, Stage::Vertex, &ps[..1]), None);
        assert_eq!(uncovered(&denied, Stage::Pixel, &[]), None, "nothing declared, nothing denied");
    }

    fn root_signature(version: u32, ranges: u32) -> Vec<u8> {
        let mut part = words(&[version, 2, 24, 1, 72, 0, 0, 0, 48, 1, 0, 56, ranges, 128, 0, 0, 4, 0]);
        part.extend(vec![0u8; if version == 3 { 56 } else { 52 }]);
        part.resize(128, 0);
        part.extend(vec![0u8; if version == 1 { 20 } else { 24 } * ranges as usize]);
        part
    }

    fn checked(part: Vec<u8>) -> bool {
        let bytes = wrap(&[(b"RTS0", part)]);
        let container = Container::parse(&bytes).expect("a container");
        assert!(container.is_root_signature());
        root_signature_ok(&container)
    }

    #[test]
    fn a_root_signature_from_elsewhere_is_kept_within_bounds() {
        for version in 1..=3 {
            assert!(checked(root_signature(version, 3)), "version {version}");
        }
        let shader = container(1, &[], &[]);
        assert!(!Container::parse(&shader).unwrap().is_root_signature());
        let both = wrap(&[(b"RTS0", root_signature(2, 1)), (b"SHEX", program(1, 0x50, &[]))]);
        assert!(!Container::parse(&both).unwrap().is_root_signature(), "a shader carrying its root signature");
        assert!(!checked(root_signature(4, 3)), "an unknown version");
        assert!(!checked(root_signature(1, 3)[..20].to_vec()), "a part shorter than its header");
        let mut far = root_signature(2, 3);
        far[52..56].copy_from_slice(&4000u32.to_le_bytes());
        assert!(!checked(far), "a range table past the end of its part");
        let mut inside = root_signature(2, 3);
        inside[8..12].copy_from_slice(&4u32.to_le_bytes());
        assert!(!checked(inside), "parameters inside the header");
        let mut unknown = root_signature(2, 3);
        unknown[24..28].copy_from_slice(&9u32.to_le_bytes());
        assert!(!checked(unknown), "a parameter of no known type");
        assert!(!checked(root_signature(1, 3300)), "larger than 64 KiB");

        let parameters = 2000u32;
        let payload = 24 + 12 * parameters;
        let mut aliased = words(&[2, parameters, 24, 0, 0, 0]);
        for _ in 0..parameters {
            aliased.extend(words(&[0, 0, payload]));
        }
        aliased.extend(words(&[1000, payload + 8]));
        aliased.extend(vec![0u8; 24 * 1000]);
        let started = std::time::Instant::now();
        assert!(!checked(aliased), "tables that all claim the same thousand ranges");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
