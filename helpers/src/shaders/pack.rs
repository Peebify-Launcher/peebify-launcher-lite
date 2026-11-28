// ------------ Shader Pack ------------
// The file the launcher and the warm helper share, also the per-game library: SHA-1-keyed blobs and items as tagged
// records (an all-zero key needs no blob). Older builds step over tags they don't know, as from any newer build.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::d3d12::{ComputePso, GraphicsPso, InputElement, StateObject, NONE};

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
            TAG_GRAPHICS12 | TAG_COMPUTE12 | TAG_STATE12 | TAG_LAYOUT11 if 5 + len > MAX_ITEM_BYTES as u64 => break,
            TAG_GRAPHICS12 | TAG_COMPUTE12 | TAG_STATE12 | TAG_LAYOUT11 if 5 + len <= item_limit as u64 => {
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

#[cfg(test)]
mod tests;
