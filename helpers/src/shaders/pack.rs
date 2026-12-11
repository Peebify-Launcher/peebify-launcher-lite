// ------------ Shader Pack ------------
// The file the launcher and the warm helper share, also the per-game library: SHA-1-keyed blobs and items as tagged
// records (an all-zero key needs no blob). Older builds step over tags they don't know, as from any newer build.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::d3d12::{ComputePso, GraphicsPso, InputElement, StateObject, NONE};
use super::vulkan;

const MAGIC: &[u8; 8] = b"PBSHPACK";
const VERSION: u32 = 1;
pub const HEADER_LEN: usize = 12;
pub const MAX_ITEM_BYTES: usize = 64 * 1024;
const WALK_BUFFER: usize = 64 * 1024;

pub type Key = [u8; 20];

const TAG_END: u8 = 0;
const TAG_BLOB: u8 = b'B';
const TAG_VERTEX: u8 = b'V';
const TAG_PIXEL: u8 = b'P';
const TAG_COMPUTE: u8 = b'C';
const TAG_GEOMETRY: u8 = b'G';
const TAG_TESSELLATION: u8 = b'T';
const TAG_GRAPHICS12: u8 = b'g';
const TAG_COMPUTE12: u8 = b'c';
pub const TAG_STATE12: u8 = b'r';
pub const TAG_LAYOUT11: u8 = b'L';
pub const TAG_VK_GRAPHICS: u8 = b'K';
pub const TAG_VK_COMPUTE: u8 = b'k';
const ITEM_TAGS: [u8; 6] = [TAG_GRAPHICS12, TAG_COMPUTE12, TAG_STATE12, TAG_LAYOUT11, TAG_VK_GRAPHICS, TAG_VK_COMPUTE];
pub const TAG_SESSION: u8 = b'M';
const SESSION_FORMAT: u8 = 1;
const MAX_LABEL: usize = 32;
const MAX_SESSION: u64 = 3 + MAX_LABEL as u64;
pub const SESSION_LAYERS: u8 = 1;
pub const SESSION_OTHER_GPU: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record<'a> {
    Blob { key: Key, bytes: &'a [u8] },
    Vertex { vs: Key },
    Pixel { vs: Key, ps: Key },
    Compute { cs: Key },
    Geometry { gs: Key },
    Tessellation { hs: Key, ds: Key },
    Graphics12(Box<GraphicsPso>),
    Compute12(ComputePso),
    State12(Box<StateObject>),
    Layout11(Box<Layout11>),
    VkGraphics(Box<vulkan::Graphics>),
    VkCompute(Box<vulkan::Compute>),
    Other { tag: u8, payload: &'a [u8] },
}

impl Record<'_> {
    // Tells whether the record is a warm item rather than a blob or an unknown tag.
    pub fn is_item(&self) -> bool {
        matches!(
            self,
            Record::Vertex { .. }
                | Record::Pixel { .. }
                | Record::Compute { .. }
                | Record::Geometry { .. }
                | Record::Tessellation { .. }
                | Record::Graphics12(_)
                | Record::Compute12(_)
                | Record::State12(_)
                | Record::Layout11(_)
                | Record::VkGraphics(_)
                | Record::VkCompute(_)
        )
    }

    // Lists the shader blob keys the record needs, each once and never the all-zero key.
    pub fn keys(&self) -> Vec<Key> {
        let keys = match self {
            Record::Vertex { vs } => vec![*vs],
            Record::Pixel { vs, ps } => vec![*vs, *ps],
            Record::Compute { cs } => vec![*cs],
            Record::Geometry { gs } => vec![*gs],
            Record::Tessellation { hs, ds } => vec![*hs, *ds],
            Record::Graphics12(pso) => pso.keys(),
            Record::Compute12(pso) => pso.keys(),
            Record::State12(object) => object.keys(),
            Record::Layout11(layout) => vec![layout.vs],
            Record::VkGraphics(pipeline) => pipeline.keys(),
            Record::VkCompute(pipeline) => pipeline.keys(),
            Record::Blob { .. } | Record::Other { .. } => Vec::new(),
        };
        let mut seen = HashSet::new();
        keys.into_iter().filter(|k| *k != NONE && seen.insert(*k)).collect()
    }

    // Lists the root signature keys the record needs, each once, empty for Direct3D 11 items.
    pub fn roots(&self) -> Vec<Key> {
        let roots = match self {
            Record::Graphics12(pso) => vec![pso.root_signature],
            Record::Compute12(pso) => vec![pso.root_signature],
            Record::State12(object) => object.roots(),
            Record::VkGraphics(pipeline) => pipeline.roots(),
            Record::VkCompute(pipeline) => pipeline.roots(),
            Record::Vertex { .. }
            | Record::Pixel { .. }
            | Record::Compute { .. }
            | Record::Geometry { .. }
            | Record::Tessellation { .. }
            | Record::Layout11(_)
            | Record::Blob { .. }
            | Record::Other { .. } => Vec::new(),
        };
        let mut seen = HashSet::new();
        roots.into_iter().filter(|k| *k != NONE && seen.insert(*k)).collect()
    }
}

// Encodes a record with its tag and length into a new byte buffer.
pub fn encode(record: &Record) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(&mut out, record).expect("a Vec takes every write");
    out
}

// Writes a record with its tag and length straight to a writer, keeping unknown tags whole.
pub fn encode_into(out: &mut impl Write, record: &Record) -> std::io::Result<()> {
    let (tag, payload): (u8, Cow<[u8]>) = match record {
        Record::Blob { key, bytes } => return write_blob(out, key, bytes),
        Record::Vertex { vs } => (TAG_VERTEX, Cow::Borrowed(vs)),
        Record::Pixel { vs, ps } => (TAG_PIXEL, Cow::Owned([*vs, *ps].concat())),
        Record::Compute { cs } => (TAG_COMPUTE, Cow::Borrowed(cs)),
        Record::Geometry { gs } => (TAG_GEOMETRY, Cow::Borrowed(gs)),
        Record::Tessellation { hs, ds } => (TAG_TESSELLATION, Cow::Owned([*hs, *ds].concat())),
        Record::Graphics12(pso) => (TAG_GRAPHICS12, Cow::Owned(pso.encode())),
        Record::Compute12(pso) => (TAG_COMPUTE12, Cow::Owned(pso.encode())),
        Record::State12(object) => (TAG_STATE12, Cow::Owned(object.encode())),
        Record::Layout11(layout) => (TAG_LAYOUT11, Cow::Owned(layout.encode())),
        Record::VkGraphics(pipeline) => (TAG_VK_GRAPHICS, Cow::Owned(pipeline.encode())),
        Record::VkCompute(pipeline) => (TAG_VK_COMPUTE, Cow::Owned(pipeline.encode())),
        Record::Other { tag, payload } => (*tag, Cow::Borrowed(payload)),
    };
    out.write_all(&[tag])?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(&payload)
}

// Writes a blob record with its key and bytes straight to a writer.
pub fn write_blob(out: &mut impl Write, key: &Key, bytes: &[u8]) -> std::io::Result<()> {
    out.write_all(&[TAG_BLOB])?;
    out.write_all(&((key.len() + bytes.len()) as u32).to_le_bytes())?;
    out.write_all(key)?;
    out.write_all(bytes)
}

// Gives the pack header with its magic and format version.
pub fn header() -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&VERSION.to_le_bytes());
    out
}

// Reads a 20-byte key at an offset, or none when the payload is too short.
fn key_at(payload: &[u8], at: usize) -> Option<Key> {
    payload.get(at..at + 20)?.try_into().ok()
}

// Decodes a record payload by its tag, refusing a known item of the wrong size and keeping unknown tags.
fn decode(tag: u8, payload: &[u8]) -> Option<Record<'_>> {
    Some(match tag {
        TAG_BLOB => Record::Blob {
            key: key_at(payload, 0)?,
            bytes: &payload[20..],
        },
        TAG_VERTEX if payload.len() == 20 => Record::Vertex {
            vs: key_at(payload, 0)?,
        },
        TAG_PIXEL if payload.len() == 40 => Record::Pixel {
            vs: key_at(payload, 0)?,
            ps: key_at(payload, 20)?,
        },
        TAG_COMPUTE if payload.len() == 20 => Record::Compute {
            cs: key_at(payload, 0)?,
        },
        TAG_GEOMETRY if payload.len() == 20 => Record::Geometry {
            gs: key_at(payload, 0)?,
        },
        TAG_TESSELLATION if payload.len() == 40 => Record::Tessellation {
            hs: key_at(payload, 0)?,
            ds: key_at(payload, 20)?,
        },
        TAG_GRAPHICS12 => Record::Graphics12(Box::new(GraphicsPso::decode(payload)?)),
        TAG_COMPUTE12 => Record::Compute12(ComputePso::decode(payload)?),
        TAG_STATE12 if 5 + payload.len() <= MAX_ITEM_BYTES => Record::State12(Box::new(StateObject::decode(payload)?)),
        TAG_LAYOUT11 => Record::Layout11(Box::new(Layout11::decode(payload)?)),
        TAG_VK_GRAPHICS => Record::VkGraphics(Box::new(vulkan::Graphics::decode(payload)?)),
        TAG_VK_COMPUTE => Record::VkCompute(Box::new(vulkan::Compute::decode(payload)?)),
        TAG_VERTEX | TAG_PIXEL | TAG_COMPUTE | TAG_GEOMETRY | TAG_TESSELLATION | TAG_STATE12 => return None,
        other => Record::Other { tag: other, payload },
    })
}

// Decodes one framed record, only when its length field matches the bytes given.
pub fn decode_framed(raw: &[u8]) -> Option<Record<'_>> {
    let head = raw.get(..5)?;
    let len = u32::from_le_bytes(head[1..5].try_into().ok()?) as usize;
    (len == raw.len() - 5).then(|| decode(head[0], &raw[5..])).flatten()
}

// ------------ Direct3D 11 Input Layouts ------------
// A layout the game made for a vertex shader, saved where each layout compiles the shader again, and a warm item: its
// key and each element as given, read back only within Direct3D 11's own limits on elements, names, formats and slots.
pub const MAX_LAYOUT_ELEMENTS: usize = 32;
pub const MAX_SEMANTIC: usize = 64;
pub const MAX_LAYOUT_BYTES: usize = 5 + 24 + MAX_LAYOUT_ELEMENTS * (28 + MAX_SEMANTIC);
const LAYOUT_SLOTS: u32 = 32;
const MAX_FORMAT: u32 = 255;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout11 {
    pub vs: Key,
    pub input: Vec<InputElement>,
}

// Tells whether a semantic name fits Direct3D 11: 1 to 64 letters, digits or underscores.
pub fn semantic_ok(name: &[u8]) -> bool {
    (1..=MAX_SEMANTIC).contains(&name.len()) && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

// Tells whether an input element stays within Direct3D 11's limits on names, formats, slots and steps.
fn element_ok(e: &InputElement) -> bool {
    let stepped = match e.class {
        0 => e.step == 0,
        1 => true,
        _ => false,
    };
    semantic_ok(e.name.as_bytes()) && (1..=MAX_FORMAT).contains(&e.format) && e.slot < LAYOUT_SLOTS && stepped
}

impl Layout11 {
    // Tells whether the layout names a shader and holds 1 to 32 elements Direct3D 11 accepts.
    pub fn valid(&self) -> bool {
        self.vs != NONE && (1..=MAX_LAYOUT_ELEMENTS).contains(&self.input.len()) && self.input.iter().all(element_ok)
    }

    // Encodes the layout as its shader key, element count and each element in turn.
    fn encode(&self) -> Vec<u8> {
        let mut out = self.vs.to_vec();
        out.extend_from_slice(&(self.input.len() as u32).to_le_bytes());
        for e in &self.input {
            out.extend_from_slice(&(e.name.len() as u32).to_le_bytes());
            out.extend_from_slice(e.name.as_bytes());
            for v in [e.semantic_index, e.format, e.slot, e.offset, e.class, e.step] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    // Decodes a layout, refusing one with trailing bytes or outside Direct3D 11's limits.
    fn decode(payload: &[u8]) -> Option<Layout11> {
        let word = |at: usize| Some(u32::from_le_bytes(payload.get(at..at + 4)?.try_into().ok()?));
        let vs = key_at(payload, 0)?;
        let count = word(20)? as usize;
        if count > MAX_LAYOUT_ELEMENTS {
            return None;
        }
        let (mut input, mut at) = (Vec::with_capacity(count), 24);
        for _ in 0..count {
            let len = word(at)? as usize;
            if len > MAX_SEMANTIC {
                return None;
            }
            let name = std::str::from_utf8(payload.get(at + 4..at + 4 + len)?).ok()?.to_string();
            let field = |n: usize| word(at + 4 + len + 4 * n);
            input.push(InputElement {
                name,
                semantic_index: field(0)?,
                format: field(1)?,
                slot: field(2)?,
                offset: field(3)?,
                class: field(4)?,
                step: field(5)?,
            });
            at += 28 + len;
        }
        let layout = Layout11 { vs, input };
        (at == payload.len() && layout.valid()).then_some(layout)
    }
}

// ------------ Session Records ------------
// The launcher's mark where a recording session starts: the installed version as a short label and flags for mods or a
// graphics layer and a GPU that isn't NVIDIA. Entries after a mark are that session's; anything else steps over it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub label: String,
    pub flags: u8,
}

// Tells whether a byte may appear in a session's version label.
fn label_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+')
}

// Trims a version into a session label, or none when it is empty, too long or has odd characters.
pub fn version_label(text: &str) -> Option<&str> {
    let label = text.trim();
    ((1..=MAX_LABEL).contains(&label.len()) && label.bytes().all(label_byte)).then_some(label)
}

// Builds a session mark record, leaving the label empty when the version does not fit.
pub fn session_record(label: &str, flags: u8) -> Vec<u8> {
    let label = version_label(label).unwrap_or("");
    let mut payload = vec![SESSION_FORMAT, flags, label.len() as u8];
    payload.extend_from_slice(label.as_bytes());
    encode(&Record::Other { tag: TAG_SESSION, payload: &payload })
}

// Reads a session mark's label and flags, or none for an unknown format or a bad label.
pub fn parse_session(payload: &[u8]) -> Option<Session> {
    let (&[format, flags, len], label) = payload.split_first_chunk::<3>()?;
    let fits = format == SESSION_FORMAT && label.len() == len as usize && label.len() <= MAX_LABEL;
    if !fits || !label.iter().all(|b| label_byte(*b)) {
        return None;
    }
    Some(Session { label: String::from_utf8(label.to_vec()).ok()?, flags })
}

// ------------ Holding A Pack File ------------
// A pack Peebify wrote, held whole: mapped read-only so Windows can drop and reload its pages, else read into memory.
// What it holds never changes while it is held, and a mapped pack can't be cut until it is let go.
pub struct View(Held);

enum Held {
    #[cfg(windows)]
    Mapped(super::Mapped),
    Read(Vec<u8>),
}

impl View {
    // Holds a pack file whole, mapped read-only when it can be, else read into memory.
    pub fn open(path: &Path) -> std::io::Result<View> {
        #[cfg(windows)]
        if let Ok(mapped) = super::Mapped::whole(path) {
            return Ok(View(Held::Mapped(mapped)));
        }
        std::fs::read(path).map(|bytes| View(Held::Read(bytes)))
    }

    // Gives the held pack's bytes, which never change while it is held.
    pub fn bytes(&self) -> &[u8] {
        match &self.0 {
            #[cfg(windows)]
            Held::Mapped(mapped) => mapped.bytes(),
            Held::Read(bytes) => bytes,
        }
    }
}

// ------------ Reading A Whole Pack ------------
// The strict parse, for the warm helper, refuses anything wrong; the lenient one skips and counts records that don't
// decode and ends at a cut one. Both pass over zero bytes a power cut left, at the end or with records after them.
struct Parsed<'a> {
    records: Vec<Record<'a>>,
    skipped: usize,
    problem: Option<String>,
}

// Parses a whole pack strictly, failing on the first record that is cut or does not decode.
pub fn parse(bytes: &[u8]) -> Result<Vec<Record<'_>>, String> {
    let parsed = parse_prefix(bytes, false)?;
    match parsed.problem {
        Some(problem) => Err(problem),
        None => Ok(parsed.records),
    }
}

// Parses a pack leniently, skipping and counting records that do not decode and stopping at a cut one.
pub fn parse_lenient(bytes: &[u8]) -> Result<(Vec<Record<'_>>, usize), String> {
    parse_prefix(bytes, true).map(|parsed| (parsed.records, parsed.skipped))
}

// Parses records after the header, passing over zero runs and noting the first problem found.
fn parse_prefix(bytes: &[u8], lenient: bool) -> Result<Parsed<'_>, String> {
    if bytes.len() < HEADER_LEN || &bytes[..8] != MAGIC {
        return Err("not a shader pack".into());
    }
    let version = u32::from_le_bytes(bytes[8..HEADER_LEN].try_into().expect("4 bytes"));
    if version != VERSION {
        return Err(format!("shader pack version {version} is not supported"));
    }
    let mut parsed = Parsed { records: Vec::new(), skipped: 0, problem: None };
    let mut at = HEADER_LEN;
    while at < bytes.len() {
        if bytes[at] == TAG_END {
            at += bytes[at..].iter().take_while(|&&b| b == TAG_END).count();
            continue;
        }
        let Some(head) = bytes.get(at..at + 5) else {
            parsed.problem = Some(format!("truncated record at {at}"));
            break;
        };
        let tag = head[0];
        let len = u32::from_le_bytes(head[1..5].try_into().expect("4 bytes")) as usize;
        let Some(payload) = bytes.get(at + 5..at + 5 + len) else {
            parsed.problem = Some(format!("record at {at} runs past the end"));
            break;
        };
        match decode(tag, payload) {
            Some(record) => parsed.records.push(record),
            None if lenient => parsed.skipped += 1,
            None => {
                parsed.problem = Some(format!("malformed record at {at}"));
                break;
            }
        }
        at += 5 + len;
    }
    Ok(parsed)
}

// ------------ Walking A Pack File ------------
// Reads a pack through one buffer: each blob's key and place, each item's framed record up to a size, each session
// mark. It ends at a cut or oversized record or a failed read, and returns where the last whole record ends.
pub enum Found {
    Blob { key: Key, at: u64, len: u64 },
    Item { at: u64, raw: Vec<u8> },
    Session(Option<Session>),
}

#[derive(Default)]
pub struct Scan {
    pub blobs: HashSet<Key>,
    pub items: HashSet<Key>,
    pub good: u64,
}

// Skips a run of zero bytes in the reader and gives how many it passed.
fn skip_zeros(reader: &mut impl BufRead) -> std::io::Result<u64> {
    let mut skipped = 0;
    loop {
        let buffer = reader.fill_buf()?;
        let zeros = buffer.iter().take_while(|&&b| b == TAG_END).count();
        let more = zeros > 0 && zeros == buffer.len();
        reader.consume(zeros);
        skipped += zeros as u64;
        if !more {
            return Ok(skipped);
        }
    }
}

// Walks a pack through one buffer, handing over blobs, items and session marks, and gives the good length.
pub fn walk(mut reader: impl Read + Seek, item_limit: usize, mut found: impl FnMut(Found)) -> std::io::Result<u64> {
    let length = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::with_capacity(WALK_BUFFER, reader);
    let mut head = [0u8; HEADER_LEN];
    if length < HEADER_LEN as u64 || reader.read_exact(&mut head).is_err() || head[..] != header()[..] {
        return Ok(0);
    }
    let mut at = HEADER_LEN as u64;
    let mut good = at;
    loop {
        let Ok(zeros) = skip_zeros(&mut reader) else {
            break;
        };
        at += zeros;
        let mut record = [0u8; 5];
        if reader.read_exact(&mut record).is_err() {
            break;
        }
        let len = u32::from_le_bytes(record[1..5].try_into().expect("4 bytes")) as u64;
        if at + 5 + len > length {
            break;
        }
        match record[0] {
            TAG_BLOB if len >= 20 => {
                let mut key = [0u8; 20];
                if reader.read_exact(&mut key).is_err() {
                    break;
                }
                reader.seek_relative(len as i64 - 20)?;
                found(Found::Blob { key, at: at + 25, len: len - 20 });
            }
            tag if ITEM_TAGS.contains(&tag) && 5 + len > MAX_ITEM_BYTES as u64 => break,
            tag if ITEM_TAGS.contains(&tag) && 5 + len <= item_limit as u64 => {
                let mut raw = record.to_vec();
                raw.resize(5 + len as usize, 0);
                if reader.read_exact(&mut raw[5..]).is_err() {
                    break;
                }
                found(Found::Item { at, raw });
            }
            TAG_SESSION if len <= MAX_SESSION => {
                let mut payload = vec![0u8; len as usize];
                if reader.read_exact(&mut payload).is_err() {
                    break;
                }
                found(Found::Session(parse_session(&payload)));
            }
            TAG_SESSION => {
                reader.seek_relative(len as i64)?;
                found(Found::Session(None));
            }
            _ => reader.seek_relative(len as i64)?,
        }
        at += 5 + len;
        good = at;
    }
    Ok(good)
}

// Collects a pack's blob keys, item hashes and where its last whole record ends.
pub fn scan_pack(reader: &mut (impl Read + Seek)) -> std::io::Result<Scan> {
    let (mut blobs, mut items) = (HashSet::new(), HashSet::new());
    let good = walk(reader, MAX_ITEM_BYTES, |found| match found {
        Found::Blob { key, .. } => {
            blobs.insert(key);
        }
        Found::Item { raw, .. } => {
            items.insert(sha1_of(&raw));
        }
        Found::Session(_) => {}
    })?;
    Ok(Scan { blobs, items, good })
}

// Gives the SHA-1 digest of the bytes as a pack key.
pub fn sha1_of(bytes: &[u8]) -> Key {
    use sha1::Digest;
    sha1::Sha1::digest(bytes).into()
}

// ------------ Shader Pack Tests ------------
// Reading packs whole, cut short or through a file, walks and scans, blobs written in place, unknown tags, lenient
// reads and records that end the good part.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::shaders::d3d12::{self, ComputePso};

    #[test]
    fn records_round_trip() {
        let a = [1u8; 20];
        let b = [2u8; 20];
        let records = vec![
            Record::Blob { key: a, bytes: b"DXBC-bytes" },
            Record::Vertex { vs: a },
            Record::Pixel { vs: a, ps: b },
            Record::Compute { cs: b },
            Record::Pixel { vs: d3d12::NONE, ps: b },
            Record::Geometry { gs: a },
            Record::Tessellation { hs: a, ds: b },
            Record::Graphics12(Box::new(d3d12::sample_graphics())),
            Record::Compute12(ComputePso { root_signature: a, shader: b, node_mask: 0, flags: 0 }),
        ];
        let mut file = header();
        for r in &records {
            file.extend(encode(r));
        }
        assert_eq!(parse(&file).unwrap(), records);
        assert_eq!(header().len(), HEADER_LEN);
        let mut streamed = header();
        for r in &records {
            encode_into(&mut streamed, r).unwrap();
        }
        assert_eq!(streamed, file, "a record written straight to its file reads the same");
    }

    #[cfg(windows)]
    #[test]
    fn a_held_pack_keeps_what_it_read_and_cannot_be_cut_until_it_is_let_go() {
        let dir = std::env::temp_dir().join(format!("peebify-pack-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared.pack");
        let mut file = header();
        file.extend(encode(&Record::Blob { key: [1; 20], bytes: b"held" }));
        std::fs::write(&path, &file).unwrap();
        let view = View::open(&path).unwrap();
        assert_eq!(view.bytes(), &file[..]);
        let mut grown = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        grown.write_all(&encode(&Record::Blob { key: [2; 20], bytes: b"later" })).unwrap();
        drop(grown);
        assert_eq!(view.bytes(), &file[..], "an append isn't seen");
        let cut = std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(HEADER_LEN as u64);
        assert_eq!(cut.unwrap_err().raw_os_error(), Some(1224), "Windows refuses to cut a mapped file");
        std::fs::write(dir.join("next.pack"), header()).unwrap();
        std::fs::rename(dir.join("next.pack"), &path).unwrap();
        assert_eq!(view.bytes(), &file[..], "a file renamed over it leaves what was held");
        drop(view);

        std::fs::write(&path, b"").unwrap();
        assert!(View::open(&path).unwrap().bytes().is_empty(), "an empty file is read instead");
        assert!(View::open(&dir.join("missing.pack")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pack_cut_mid_record_keeps_everything_before_the_cut() {
        let a = [1u8; 20];
        let b = [2u8; 20];
        let mut file = header();
        file.extend(encode(&Record::Blob { key: a, bytes: b"first" }));
        let whole = file.len();
        file.extend(encode(&Record::Blob { key: b, bytes: b"second" }));
        let cut = &file[..file.len() - 3];
        assert!(parse(cut).is_err());
        let (kept, skipped) = parse_lenient(cut).unwrap();
        assert_eq!((kept, skipped), (vec![Record::Blob { key: a, bytes: b"first" }], 0));

        let scan = scan_pack(&mut std::io::Cursor::new(cut)).unwrap();
        assert_eq!(scan.good as usize, whole);
        assert_eq!(scan.blobs, [a].into_iter().collect());
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.good as usize, file.len());
        assert_eq!(scan.blobs.len(), 2);
        assert_eq!(scan_pack(&mut std::io::Cursor::new(&b"junk"[..])).unwrap().good, 0);
    }

    #[test]
    fn a_scan_reads_the_same_through_a_buffer_or_a_file_as_from_memory_cut_tail_and_all() {
        let item =
            encode(&Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 }));
        let mut file = header();
        file.extend(encode(&Record::Blob { key: [1; 20], bytes: b"first" }));
        file.extend(&item);
        file.extend(vec![0u8; 3 * WALK_BUFFER]);
        file.extend(encode(&Record::Blob { key: [2; 20], bytes: &vec![9u8; 2 * WALK_BUFFER] }));
        file.extend(&encode(&Record::Blob { key: [3; 20], bytes: b"cut" })[..9]);
        let dir = std::env::temp_dir().join(format!("peebify-pack-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("recording.pack"), &file).unwrap();

        let fields =
            |scan: Scan| (scan.blobs.into_iter().collect::<std::collections::BTreeSet<_>>(), scan.items, scan.good);
        let memory = fields(scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap());
        let buffered = fields(scan_pack(&mut BufReader::with_capacity(16, std::io::Cursor::new(&file[..]))).unwrap());
        let on_disk = fields(scan_pack(&mut std::fs::File::open(dir.join("recording.pack")).unwrap()).unwrap());
        assert_eq!(memory.0.len(), 2);
        assert_eq!(memory.2 as usize, file.len() - 9, "the cut record is left out");
        assert_eq!(buffered, memory);
        assert_eq!(on_disk, memory);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_walk_hands_over_blob_places_and_whole_pipeline_records_up_to_the_size_asked() {
        let blob = [4u8; 20];
        let small =
            encode(&Record::Compute12(ComputePso { root_signature: blob, shader: blob, node_mask: 0, flags: 0 }));
        let big = encode(&Record::Graphics12(Box::new(d3d12::sample_graphics())));
        let mut file = header();
        file.extend(encode(&Record::Blob { key: blob, bytes: b"shader" }));
        file.extend(&big);
        file.extend(encode(&Record::Vertex { vs: blob }));
        file.extend(&small);
        let cut = file.len();
        file.extend(&small[..small.len() - 1]);

        let mut seen = Vec::new();
        let good = walk(std::io::Cursor::new(&file[..]), small.len(), |found| seen.push(found)).unwrap();
        assert_eq!(good as usize, cut, "the cut pipeline at the end is not handed over");
        assert_eq!(seen.len(), 2, "the big pipeline is passed over");
        let Found::Blob { key, at, len } = &seen[0] else { panic!("a blob comes first") };
        assert_eq!((*key, &file[*at as usize..(*at + *len) as usize]), (blob, &b"shader"[..]));
        let Found::Item { at, raw } = &seen[1] else { panic!("then the small pipeline") };
        assert_eq!(raw, &small);
        assert_eq!(&file[*at as usize..*at as usize + raw.len()], &small[..], "with where it starts");
    }

    #[test]
    fn a_scan_finds_blob_keys_and_hashes_pipeline_records_the_way_the_launcher_does() {
        let blob = [4u8; 20];
        let pso = Record::Graphics12(Box::new(d3d12::sample_graphics()));
        let mut file = header();
        file.extend(encode(&Record::Blob { key: blob, bytes: b"shader" }));
        let item = encode(&pso);
        file.extend(&item);
        file.extend(encode(&Record::Vertex { vs: blob }));
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.blobs, [blob].into_iter().collect());
        assert_eq!(scan.items, [sha1_of(&item)].into_iter().collect());
        assert_eq!(scan.good as usize, file.len());
    }

    #[test]
    fn a_blob_written_in_place_matches_its_record_and_a_foreign_version_is_not_scanned() {
        let key = [3u8; 20];
        let mut written = Vec::new();
        write_blob(&mut written, &key, b"bytes").unwrap();
        assert_eq!(written, encode(&Record::Blob { key, bytes: b"bytes" }));

        let mut foreign = b"PBSHPACK".to_vec();
        foreign.extend(9u32.to_le_bytes());
        foreign.extend(&written);
        let scan = scan_pack(&mut std::io::Cursor::new(&foreign[..])).unwrap();
        assert_eq!((scan.good, scan.blobs.len()), (0, 0));
    }

    #[test]
    fn unknown_tags_are_kept_whole_and_bad_items_rejected() {
        let mut file = header();
        let other = Record::Other { tag: b'Z', payload: b"from a newer build" };
        file.extend(encode(&other));
        assert_eq!(parse(&file).unwrap(), vec![other.clone()]);
        assert_eq!(encode(&parse(&file).unwrap()[0]), file[HEADER_LEN..]);

        let mut bad = header();
        bad.extend([TAG_PIXEL, 3, 0, 0, 0, 1, 2, 3]);
        assert!(parse(&bad).is_err());
        for (tag, len) in [(TAG_GEOMETRY, 40usize), (TAG_TESSELLATION, 20)] {
            let mut wrong = header();
            wrong.push(tag);
            wrong.extend((len as u32).to_le_bytes());
            wrong.extend(vec![1u8; len]);
            assert!(parse(&wrong).is_err(), "{}", tag as char);
        }
        assert!(parse(b"PBSHPACK\x09\0\0\0").is_err());
    }

    #[test]
    fn a_lenient_read_skips_a_record_that_does_not_decode_and_keeps_the_rest() {
        let (a, b) = ([1u8; 20], [2u8; 20]);
        let mut file = header();
        file.extend(encode(&Record::Blob { key: a, bytes: b"first" }));
        file.extend([TAG_PIXEL, 3, 0, 0, 0, 1, 2, 3]);
        let mut broken = encode(&Record::Graphics12(Box::new(d3d12::sample_graphics())));
        broken.truncate(broken.len() - 4);
        let len = (broken.len() - 5) as u32;
        broken[1..5].copy_from_slice(&len.to_le_bytes());
        file.extend(&broken);
        file.extend(encode(&Record::Vertex { vs: b }));
        assert!(parse(&file).is_err(), "the strict read used by the warm still refuses it");
        let (kept, skipped) = parse_lenient(&file).unwrap();
        assert_eq!(kept, vec![Record::Blob { key: a, bytes: b"first" }, Record::Vertex { vs: b }]);
        assert_eq!(skipped, 2);

        let cut = &file[..file.len() - 1];
        let (kept, _) = parse_lenient(cut).unwrap();
        assert_eq!(kept, vec![Record::Blob { key: a, bytes: b"first" }], "a cut record still ends the read");
    }

    #[test]
    fn a_pipeline_record_longer_than_any_pipeline_ends_the_good_part() {
        let key = [5u8; 20];
        let mut file = header();
        file.extend(encode(&Record::Blob { key, bytes: b"kept" }));
        let whole = file.len();
        file.push(TAG_GRAPHICS12);
        file.extend(((MAX_ITEM_BYTES - 4) as u32).to_le_bytes());
        file.extend(vec![7u8; MAX_ITEM_BYTES - 4]);
        file.extend(encode(&Record::Blob { key: [6; 20], bytes: b"after" }));

        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.good as usize, whole, "a writer appends where the damaged record starts");
        assert_eq!((scan.blobs, scan.items.len()), ([key].into_iter().collect(), 0));
        let mut seen = 0;
        let good = walk(std::io::Cursor::new(&file[..]), usize::MAX, |_| seen += 1).unwrap();
        assert_eq!((good as usize, seen), (whole, 1), "even a walk that asks for every pipeline stops there");
    }

    #[test]
    fn a_pipeline_with_a_name_too_long_to_read_back_hides_nothing_after_it() {
        let mut long = d3d12::sample_graphics();
        long.input[0].name = "A".repeat(200);
        let after = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 });
        let mut file = header();
        file.extend(encode(&Record::Graphics12(Box::new(long))));
        file.extend(encode(&after));
        assert!(parse(&file).is_err());
        assert_eq!(parse_lenient(&file).unwrap(), (vec![after], 1));
    }

    #[test]
    fn a_zero_filled_tail_ends_the_data() {
        let key = [5u8; 20];
        let mut file = header();
        file.extend(encode(&Record::Blob { key, bytes: b"kept" }));
        let whole = file.len();
        file.extend([0u8; 4096]);

        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.good as usize, whole, "a writer appends where the zeros start");
        assert_eq!(scan.blobs, [key].into_iter().collect());
        let kept = vec![Record::Blob { key, bytes: b"kept" }];
        assert_eq!(parse_lenient(&file).unwrap(), (kept.clone(), 0));
        assert_eq!(parse(&file).unwrap(), kept, "the strict read keeps what comes before the zeros");

        let mut cut = file.clone();
        cut.extend(&encode(&Record::Blob { key: [6; 20], bytes: b"cut" })[..9]);
        assert_eq!(scan_pack(&mut std::io::Cursor::new(&cut[..])).unwrap().good as usize, whole);
    }

    #[test]
    fn records_an_older_build_appended_after_a_run_of_zeros_are_still_read() {
        let (a, b) = ([5u8; 20], [6u8; 20]);
        let item = encode(&Record::Compute12(ComputePso { root_signature: b, shader: b, node_mask: 0, flags: 0 }));
        let mut file = header();
        file.extend(encode(&Record::Blob { key: a, bytes: b"before" }));
        file.extend(vec![0u8; 5 * 30_000]);
        file.extend(encode(&Record::Blob { key: b, bytes: b"after the zeros" }));
        file.extend(&item);

        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.good as usize, file.len(), "nothing after the zeros is cut off");
        assert_eq!(scan.blobs, [a, b].into_iter().collect());
        assert_eq!(scan.items, [sha1_of(&item)].into_iter().collect());
        let records = vec![
            Record::Blob { key: a, bytes: b"before" },
            Record::Blob { key: b, bytes: b"after the zeros" },
            decode_framed(&item).unwrap(),
        ];
        assert_eq!(parse_lenient(&file).unwrap(), (records.clone(), 0));
        assert_eq!(parse(&file).unwrap(), records);

        let mut places = Vec::new();
        walk(std::io::Cursor::new(&file[..]), 0, |found| {
            if let Found::Blob { at, len, .. } = found {
                places.push(file[at as usize..(at + len) as usize].to_vec());
            }
        })
        .unwrap();
        assert_eq!(places, vec![b"before".to_vec(), b"after the zeros".to_vec()]);
    }

    #[test]
    fn a_record_names_each_key_it_needs_once() {
        let (a, b) = ([1u8; 20], [2u8; 20]);
        assert_eq!(Record::Pixel { vs: a, ps: b }.keys(), vec![a, b]);
        assert_eq!(Record::Pixel { vs: a, ps: a }.keys(), vec![a]);
        assert_eq!(
            Record::Pixel { vs: d3d12::NONE, ps: b }.keys(),
            vec![b],
            "a vertex shader the warm makes needs no blob"
        );
        assert_eq!(Record::Tessellation { hs: a, ds: b }.keys(), vec![a, b]);
        assert_eq!(Record::Geometry { gs: b }.keys(), vec![b]);
        let mut pso = d3d12::sample_graphics();
        pso.root_signature = a;
        pso.shaders = [a, b, d3d12::NONE, b, d3d12::NONE];
        assert_eq!(Record::Graphics12(Box::new(pso)).keys(), vec![a, b], "no empty stages and no repeats");
        assert_eq!(
            Record::Compute12(ComputePso { root_signature: d3d12::NONE, shader: b, node_mask: 0, flags: 0 }).keys(),
            vec![b]
        );
        assert!(Record::Blob { key: a, bytes: b"x" }.keys().is_empty());
        assert_eq!(
            Record::Compute12(ComputePso { root_signature: a, shader: b, node_mask: 0, flags: 0 }).roots(),
            vec![a]
        );
        assert!(Record::Compute12(ComputePso { root_signature: d3d12::NONE, shader: b, node_mask: 0, flags: 0 })
            .roots()
            .is_empty());
        assert!(Record::Pixel { vs: a, ps: b }.roots().is_empty(), "Direct3D 11 has no root signatures");
    }

    #[test]
    fn a_session_record_round_trips_and_every_reader_steps_over_it() {
        let key = [7u8; 20];
        let mark = session_record(" 1.2.0+hotfix ", SESSION_LAYERS);
        let Some(Record::Other { tag: TAG_SESSION, payload }) = decode_framed(&mark) else { panic!("an M record") };
        assert_eq!(parse_session(payload), Some(Session { label: "1.2.0+hotfix".into(), flags: SESSION_LAYERS }));

        let mut file = header();
        file.extend(encode(&Record::Blob { key, bytes: b"before" }));
        file.extend(&mark);
        file.extend(encode(&Record::Blob { key: [8; 20], bytes: b"after" }));
        let marked = file.len();
        file.extend(session_record("", 0));
        assert_eq!(parse(&file).unwrap().len(), 4);
        let (kept, skipped) = parse_lenient(&file).unwrap();
        assert_eq!((kept.iter().filter(|r| matches!(r, Record::Blob { .. })).count(), skipped), (2, 0));
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!((scan.good as usize, scan.blobs.len()), (file.len(), 2), "a writer appends after the last mark");

        let mut sessions = Vec::new();
        walk(std::io::Cursor::new(&file[..marked]), 0, |found| {
            if let Found::Session(session) = found {
                sessions.push(session);
            }
        })
        .unwrap();
        assert_eq!(sessions, vec![Some(Session { label: "1.2.0+hotfix".into(), flags: SESSION_LAYERS })]);
    }

    #[test]
    fn a_label_that_does_not_fit_is_left_empty_and_a_strange_mark_reads_as_unknown() {
        assert_eq!(version_label(" 5.1.0 "), Some("5.1.0"));
        assert_eq!(version_label("1.0 beta"), None);
        assert_eq!(version_label(&"9".repeat(MAX_LABEL + 1)), None);
        assert_eq!(version_label(""), None);
        let unfit = session_record("1.0 beta", 0);
        let Some(Record::Other { payload, .. }) = decode_framed(&unfit) else { panic!("an M record") };
        assert_eq!(parse_session(payload), Some(Session { label: String::new(), flags: 0 }));
        assert_eq!(parse_session(&[2, 0, 0]), None, "a format this build doesn't know");
        assert_eq!(parse_session(&[SESSION_FORMAT, 0, 3, b'1', b'.']), None, "a cut label");
        assert_eq!(parse_session(&[SESSION_FORMAT, 0, 1, b' ']), None);

        let mut file = header();
        file.extend(encode(&Record::Other { tag: TAG_SESSION, payload: &[SESSION_FORMAT; 40] }));
        let mut sessions = Vec::new();
        walk(std::io::Cursor::new(&file[..]), 0, |found| {
            if let Found::Session(session) = found {
                sessions.push(session);
            }
        })
        .unwrap();
        assert_eq!(sessions, vec![None]);
    }

    #[test]
    fn a_state_object_is_an_item_every_reader_takes_like_a_pipeline_up_to_the_item_size() {
        use crate::shaders::d3d12::{state, StateObject, Subobject};
        let (library, root) = ([3u8; 20], [4u8; 20]);
        let object = StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil: library, exports: Vec::new() }],
        };
        let record = Record::State12(Box::new(object));
        assert!(record.is_item());
        assert_eq!(record.keys(), vec![root, library]);
        assert_eq!(record.roots(), vec![root], "the library is a shader, not a root signature");
        let raw = encode(&record);
        assert_eq!(raw[0], b'r', "a tag older builds pass over as a record from a newer build");
        assert_eq!(decode_framed(&raw), Some(record.clone()));

        let mut file = header();
        file.extend(encode(&Record::Blob { key: library, bytes: b"library" }));
        file.extend(&raw);
        assert_eq!(parse(&file).unwrap()[1], record);
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.items, [sha1_of(&raw)].into_iter().collect(), "a writer knows it holds the object");

        let whole = file.len();
        file.push(TAG_STATE12);
        file.extend(((MAX_ITEM_BYTES - 4) as u32).to_le_bytes());
        file.extend(vec![0u8; MAX_ITEM_BYTES - 4]);
        assert_eq!(scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap().good as usize, whole);
        assert!(parse(&file).is_err());
    }

    #[test]
    fn vulkan_pipelines_are_items_every_reader_takes_with_their_blobs_as_roots() {
        let graphics = crate::shaders::vulkan::sample_graphics();
        let compute = crate::shaders::vulkan::Compute {
            flags: 0,
            device: graphics.device,
            layout: graphics.layout,
            stage: graphics.stages[0].clone(),
        };
        let records = [Record::VkGraphics(Box::new(graphics.clone())), Record::VkCompute(Box::new(compute))];
        assert!(records.iter().all(Record::is_item));
        assert_eq!(records[0].roots(), vec![graphics.layout, graphics.render_pass, graphics.device]);
        assert_eq!(records[1].keys(), vec![[1; 20], graphics.layout, graphics.device]);

        let mut file = header();
        let raws: Vec<Vec<u8>> = records.iter().map(encode).collect();
        assert_eq!((raws[0][0], raws[1][0]), (b'K', b'k'), "tags older builds pass over");
        raws.iter().for_each(|raw| file.extend(raw));
        assert_eq!(parse(&file).unwrap(), records);
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.items, raws.iter().map(|raw| sha1_of(raw)).collect());
    }

    fn element(name: &str, semantic_index: u32, format: u32, slot: u32, offset: u32) -> InputElement {
        InputElement { name: name.into(), semantic_index, format, slot, offset, class: 0, step: 0 }
    }

    fn sample_layout() -> Layout11 {
        Layout11 { vs: [7; 20], input: vec![element("POSITION", 0, 6, 0, 0), element("TEXCOORD", 0, 16, 0, u32::MAX)] }
    }

    #[test]
    fn an_input_layout_is_an_item_every_reader_takes_and_its_bytes_are_pinned() {
        let record = Record::Layout11(Box::new(sample_layout()));
        assert!(record.is_item());
        assert_eq!(record.keys(), vec![[7; 20]]);
        assert!(record.roots().is_empty());
        let raw = encode(&record);
        assert_eq!(raw[0], b'L', "a tag older builds pass over as a record from a newer build");
        assert_eq!(decode_framed(&raw), Some(record.clone()));
        assert_eq!(
            raw.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            concat!(
                "4c60000000", "0707070707070707070707070707070707070707", "02000000",
                "08000000", "504f534954494f4e", "00000000", "06000000", "00000000", "00000000", "00000000", "00000000",
                "08000000", "544558434f4f5244", "00000000", "10000000", "00000000", "ffffffff", "00000000", "00000000",
            ),
            "the server checks the same bytes"
        );

        let mut file = header();
        file.extend(encode(&Record::Blob { key: [7; 20], bytes: b"vertex" }));
        file.extend(&raw);
        assert_eq!(parse(&file).unwrap()[1], record);
        let scan = scan_pack(&mut std::io::Cursor::new(&file[..])).unwrap();
        assert_eq!(scan.items, [sha1_of(&raw)].into_iter().collect(), "a writer knows it holds the layout");
        let mut seen = Vec::new();
        walk(std::io::Cursor::new(&file[..]), MAX_ITEM_BYTES, |found| {
            if let Found::Item { raw, .. } = found {
                seen.push(raw);
            }
        })
        .unwrap();
        assert_eq!(seen, vec![raw]);
    }

    #[test]
    fn an_input_layout_reads_back_only_within_what_direct3d_11_takes() {
        let fits = |change: &dyn Fn(&mut Layout11)| {
            let mut layout = sample_layout();
            change(&mut layout);
            decode_framed(&encode(&Record::Layout11(Box::new(layout)))).is_some()
        };
        assert!(fits(&|_| {}));
        assert!(fits(&|l| l.input = vec![element("A_1", 3, 255, 31, 0); MAX_LAYOUT_ELEMENTS]));
        assert!(fits(&|l| l.input[0].name = "N".repeat(MAX_SEMANTIC)));
        assert!(fits(&|l| (l.input[1].class, l.input[1].step) = (1, 4)), "per-instance data steps");
        assert!(!fits(&|l| l.vs = NONE), "a layout for no shader");
        assert!(!fits(&|l| l.input.clear()), "no elements");
        assert!(!fits(&|l| l.input = vec![element("A", 0, 6, 0, 0); MAX_LAYOUT_ELEMENTS + 1]));
        assert!(!fits(&|l| l.input[0].name = "N".repeat(MAX_SEMANTIC + 1)));
        assert!(!fits(&|l| l.input[0].name = String::new()));
        assert!(!fits(&|l| l.input[0].name = "TEX COORD".into()), "a space");
        assert!(!fits(&|l| l.input[0].name = "POSITIÖN".into()), "not ASCII");
        assert!(!fits(&|l| l.input[0].format = 0), "an unknown format");
        assert!(!fits(&|l| l.input[0].format = 256));
        assert!(!fits(&|l| l.input[0].slot = 32), "past the last slot");
        assert!(!fits(&|l| l.input[0].class = 2), "neither per-vertex nor per-instance");
        assert!(!fits(&|l| l.input[0].step = 1), "per-vertex data with a step rate");

        let raw = encode(&Record::Layout11(Box::new(sample_layout())));
        let reframed = |payload: &[u8]| {
            let mut out = vec![b'L'];
            out.extend((payload.len() as u32).to_le_bytes());
            out.extend(payload);
            out
        };
        assert!(decode_framed(&reframed(&[&raw[5..], &[0]].concat())).is_none(), "a byte past the last element");
        assert!(decode_framed(&reframed(&raw[5..raw.len() - 1])).is_none(), "cut inside the last element");
        let mut counted = raw[5..].to_vec();
        counted[20] = 3;
        assert!(decode_framed(&reframed(&counted)).is_none(), "more elements named than written");
        let mut file = header();
        file.extend(reframed(&counted));
        assert!(parse(&file).is_err());
        assert_eq!(parse_lenient(&file).unwrap(), (Vec::new(), 1), "a lenient read skips it");
    }

    #[test]
    fn a_framed_record_decodes_only_when_its_length_is_right() {
        let item = Record::Compute12(ComputePso { root_signature: [1; 20], shader: [2; 20], node_mask: 0, flags: 0 });
        let raw = encode(&item);
        assert_eq!(decode_framed(&raw), Some(item));
        let mut longer = raw.clone();
        longer.push(0);
        assert!(decode_framed(&longer).is_none());
        assert!(decode_framed(&raw[..raw.len() - 1]).is_none());
        assert!(decode_framed(&raw[..4]).is_none());
    }
}
