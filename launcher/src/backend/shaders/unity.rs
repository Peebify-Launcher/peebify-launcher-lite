// ------------ Unity Shader Reader ------------
// Reads, read-only, the compiled shaders a Unity game ships in its serialized files and UnityFS bundles, one group of
// DXBC containers per shader, plus the graphics APIs the build lists and the one its last run used.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use peebify_helpers::shaders::dxbc;

use super::library::mtime_ms;
use bundles::{expands_within, lz4_block, zeroed};

mod bundles;

const CLASS_SHADER: i32 = 48;
const CLASS_COMPUTE_SHADER: i32 = 72;
const CLASS_BUILD_SETTINGS: i32 = 141;
const MAX_OBJECT: u64 = 256 * 1024 * 1024;
const MAX_METADATA: u64 = 64 * 1024 * 1024;
const MAX_BLOCK: u32 = 256 * 1024 * 1024;
const MAX_EXPANSION: u64 = 256;
const MIN_OBJECT_ENTRY: usize = 12;
const BLOCK_CACHE: usize = 8;
const MAX_DEPTH: usize = 10;
const SKIPPED_EXTENSIONS: [&str; 22] = [
    "ress", "ress~", "resource", "dll", "exe", "pdb", "json", "txt", "xml", "ini", "log", "png", "jpg",
    "webp", "mp4", "usm", "wem", "bnk", "awb", "acb", "ogg", "wav",
];
const NOT_A_BUNDLE: &str = "its bundle header isn't one Peebify can read";
const BUNDLE_MAGIC: &[u8] = b"UnityFS\0";
const HEAD_LEN: u64 = 64;

pub type Group = Vec<Vec<u8>>;

pub enum FileShaders {
    Shaders(Vec<Group>),
    NoShaders,
    NotUnity,
    Unreadable(String),
    Failed(String),
    Stopped,
}

#[derive(Clone, Copy)]
enum Format {
    Bundle,
    Serialized,
}

// ------------ Finding Files ------------
// Every file under `<exe name>_Data`, links followed, unlistable folders named; a stop cuts a file short, an I/O error
// fails it (read again later), an unknown bundle is unreadable, a non-Unity head holds none; a new reader rereads.
pub const READER_VERSION: u32 = 2;

// Returns the game's exe name Data folder beside the exe, or nothing when it is missing.
pub fn data_dir(exe: &Path) -> Option<PathBuf> {
    let stem = exe.file_stem()?.to_string_lossy().to_string();
    let dir = exe.parent()?.join(format!("{stem}_Data"));
    dir.is_dir().then_some(dir)
}

// Lists the files under the Data folder worth scanning, plus the folders that could not be listed.
pub fn candidate_files(data_dir: &Path) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
    let (mut out, mut unlisted) = (Vec::new(), Vec::new());
    let mut stack = vec![(data_dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                unlisted.push((dir, e.to_string()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    unlisted.push((dir.clone(), e.to_string()));
                    break;
                }
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let folder = match kind.is_symlink() {
                true => std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()),
                false => kind.is_dir(),
            };
            if folder {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let skipped = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .is_some_and(|e| SKIPPED_EXTENSIONS.contains(&e.as_str()));
            if !skipped {
                out.push(path);
            }
        }
    }
    out.sort();
    (out, unlisted)
}

// Reads one file's shader groups, telling apart no shaders, not Unity, unreadable, failed and stopped.
pub fn scan_file(path: &Path, stop: &AtomicBool) -> FileShaders {
    let (mut disk, len) = match Disk::open(path) {
        Ok(opened) => opened,
        Err(e) => return FileShaders::Failed(e.to_string()),
    };
    let Some(head) = disk.read_at(0, len.min(HEAD_LEN) as usize) else {
        return disk.failed.map_or(FileShaders::NoShaders, FileShaders::Failed);
    };
    let groups = match format_of(&head, len) {
        Some(Format::Bundle) => match Bundle::open(&mut disk, len) {
            Some(mut bundle) => bundle.shaders(&mut disk, stop),
            None => return disk.failed.map_or(FileShaders::Unreadable(NOT_A_BUNDLE.into()), FileShaders::Failed),
        },
        Some(Format::Serialized) => {
            read_serialized(&mut FileSource { disk: &mut disk, len }, stop).unwrap_or_default()
        }
        None => return FileShaders::NotUnity,
    };
    if stop.load(Ordering::Relaxed) {
        FileShaders::Stopped
    } else if let Some(e) = disk.failed {
        FileShaders::Failed(e)
    } else if groups.is_empty() {
        FileShaders::NoShaders
    } else {
        FileShaders::Shaders(groups)
    }
}

// Tells whether a file's head looks like a Unity bundle or serialized file, or nothing when unreadable.
pub fn may_hold_shaders(path: &Path) -> Option<bool> {
    let (mut disk, len) = Disk::open(path).ok()?;
    let head = disk.read_at(0, len.min(HEAD_LEN) as usize)?;
    Some(format_of(&head, len).is_some())
}

// Tells from a file's head whether it is a UnityFS bundle, a serialized file or neither.
fn format_of(head: &[u8], len: u64) -> Option<Format> {
    if head.len() < 20 {
        None
    } else if head.starts_with(BUNDLE_MAGIC) {
        Some(Format::Bundle)
    } else {
        looks_serialized(head, len).then_some(Format::Serialized)
    }
}

// ------------ Byte Sources ------------
// A serialized file reads the same from disk or a bundle node, through one handle that keeps the first I/O error, so a
// failed read isn't taken for a file without shaders while bounds and format checks simply give nothing.
struct Disk {
    file: File,
    failed: Option<String>,
}

impl Disk {
    // Opens a file for reading and returns it with its length.
    pub(super) fn open(path: &Path) -> std::io::Result<(Disk, u64)> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok((Disk { file, failed: None }, len))
    }

    // Reads bytes at an offset, keeping the first I/O error so a failure is not taken for no shaders.
    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        let mut buf = zeroed(len)?;
        let read = self.file.seek(SeekFrom::Start(at)).and_then(|_| self.file.read_exact(&mut buf));
        match read {
            Ok(()) => Some(buf),
            Err(e) => {
                self.failed.get_or_insert_with(|| e.to_string());
                None
            }
        }
    }
}

trait Source {
    // Returns how many bytes the source holds.
    fn len(&self) -> u64;
    // Reads bytes at an offset in the source, or nothing when out of bounds or unreadable.
    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>>;
}

struct FileSource<'a> {
    disk: &'a mut Disk,
    len: u64,
}

impl Source for FileSource<'_> {
    // Returns the bundle node's length.
    fn len(&self) -> u64 {
        self.len
    }

    // Reads bytes at an offset in the file, or nothing when the read runs past its end.
    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        if at.checked_add(len as u64)? > self.len {
            return None;
        }
        self.disk.read_at(at, len)
    }
}

struct BlockInfo {
    file_offset: u64,
    stream_offset: u64,
    compressed: u32,
    uncompressed: u32,
    flags: u16,
}

struct Node {
    offset: u64,
    size: u64,
    name: String,
}

struct Bundle {
    blocks: Vec<BlockInfo>,
    nodes: Vec<Node>,
    cache: VecDeque<(usize, Vec<u8>)>,
}

struct NodeSource<'a> {
    bundle: &'a mut Bundle,
    disk: &'a mut Disk,
    base: u64,
    len: u64,
}

impl Source for NodeSource<'_> {
    // Returns the bundle node's length.
    fn len(&self) -> u64 {
        self.len
    }

    // Reads bytes at an offset in the bundle node, or nothing when the read runs past its end.
    fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        if at.checked_add(len as u64)? > self.len {
            return None;
        }
        self.bundle.read_stream(self.disk, self.base + at, len)
    }
}

// ------------ Serialized Files ------------
// A big-endian header, then the metadata (types and the object table) in the file's own byte order. Formats 9 to 64
// are read; an object whose type index points past the type list is skipped on its own.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
    big: bool,
}

impl<'a> Cursor<'a> {
    // Starts a reader at the front of the bytes in the given byte order.
    fn new(bytes: &'a [u8], big: bool) -> Self {
        Self { bytes, at: 0, big }
    }

    // Takes the next bytes, or nothing when too few are left.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let out = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(out)
    }

    // Skips the next bytes, or gives nothing when too few are left.
    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }

    // Reads the next byte.
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    // Reads the next 16-bit number in the reader's byte order.
    fn u16(&mut self) -> Option<u16> {
        let b: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(if self.big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) })
    }

    // Reads the next 32-bit number in the reader's byte order.
    fn u32(&mut self) -> Option<u32> {
        let b: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(if self.big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
    }

    // Reads the next signed 32-bit number in the reader's byte order.
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }

    // Reads the next 64-bit number in the reader's byte order.
    fn u64(&mut self) -> Option<u64> {
        let b: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(if self.big { u64::from_be_bytes(b) } else { u64::from_le_bytes(b) })
    }

    // Reads the next zero-terminated string.
    fn cstr(&mut self) -> Option<String> {
        let rest = self.bytes.get(self.at..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        let s = String::from_utf8_lossy(&rest[..end]).to_string();
        self.at += end + 1;
        Some(s)
    }

    // Moves the reader up to the next multiple of four bytes.
    fn align4(&mut self) {
        self.at = self.at.div_ceil(4) * 4;
    }
}

// Tells whether a head looks like a Unity serialized file whose sizes fit this length.
fn looks_serialized(head: &[u8], len: u64) -> bool {
    if head.len() < 20 {
        return false;
    }
    let be = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().expect("4 bytes")) as u64;
    let version = be(8);
    if !(9..=64).contains(&version) {
        return false;
    }
    if version >= 22 {
        if head.len() < 48 {
            return false;
        }
        let be64 = |at: usize| u64::from_be_bytes(head[at..at + 8].try_into().expect("8 bytes"));
        let file_size = be64(24);
        let data_offset = be64(32);
        file_size == len && data_offset <= len && be(20) as u64 <= len
    } else {
        be(4) == len && be(12) <= len && be(0) <= len
    }
}

struct Object {
    class: i32,
    offset: u64,
    size: u64,
}

struct Serialized {
    objects: Vec<Object>,
    data_offset: u64,
    big_endian: bool,
}

// Reads a serialized file's header and object table, or nothing when damaged.
fn serialized(source: &mut dyn Source) -> Option<Serialized> {
    let head = source.read_at(0, 48.min(source.len() as usize))?;
    let mut r = Cursor::new(&head, true);
    let mut metadata_size = r.u32()? as u64;
    r.u32()?;
    let version = r.u32()?;
    let mut data_offset = r.u32()? as u64;
    let big_endian = r.u8()? != 0;
    r.skip(3)?;
    if version >= 22 {
        metadata_size = r.u32()? as u64;
        r.u64()?;
        data_offset = r.u64()?;
        r.u64()?;
    }
    let metadata_at = r.at as u64;
    if metadata_size == 0 || metadata_size > MAX_METADATA || metadata_at + metadata_size > source.len() {
        return None;
    }
    let metadata = source.read_at(metadata_at, metadata_size as usize)?;
    let objects = object_table(&metadata, version, big_endian)?;
    Some(Serialized { objects, data_offset, big_endian })
}

// Collects the shader groups from a serialized file's shader and compute shader objects.
fn read_serialized(source: &mut dyn Source, stop: &AtomicBool) -> Option<Vec<Group>> {
    let file = serialized(source)?;
    let mut groups = Vec::new();
    for object in file.objects {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if object.class != CLASS_SHADER && object.class != CLASS_COMPUTE_SHADER {
            continue;
        }
        if object.size > MAX_OBJECT {
            continue;
        }
        let Some(at) = file.data_offset.checked_add(object.offset) else {
            continue;
        };
        let Some(bytes) = source.read_at(at, object.size as usize) else {
            continue;
        };
        let group = if object.class == CLASS_SHADER {
            shader_containers(&bytes, file.big_endian)
        } else {
            dxbc::carve(&bytes)
                .into_iter()
                .map(|c| c.bytes().to_vec())
                .collect()
        };
        if !group.is_empty() {
            groups.push(group);
        }
    }
    Some(groups)
}

// Reads the object table's class, offset and size for every object, or nothing when damaged.
fn object_table(metadata: &[u8], version: u32, big_endian: bool) -> Option<Vec<Object>> {
    let mut r = Cursor::new(metadata, big_endian);
    if version >= 7 {
        r.cstr()?;
    }
    if version >= 8 {
        r.u32()?;
    }
    let type_tree = if version >= 13 { r.u8()? != 0 } else { true };
    if type_tree && version < 12 && version != 10 {
        return None;
    }
    let type_count = r.i32()?;
    if !(0..=100_000).contains(&type_count) {
        return None;
    }
    let mut classes = Vec::with_capacity(type_count as usize);
    for _ in 0..type_count {
        let class = r.i32()?;
        if version >= 16 {
            r.u8()?;
        }
        if version >= 17 {
            r.u16()?;
        }
        if version >= 13 {
            if (version < 16 && class < 0) || (version >= 16 && class == 114) {
                r.skip(16)?;
            }
            r.skip(16)?;
        }
        if type_tree {
            let nodes = r.i32()?;
            let strings = r.i32()?;
            if nodes < 0 || strings < 0 {
                return None;
            }
            let node_size = if version >= 19 { 32 } else { 24 };
            r.skip(nodes as usize * node_size + strings as usize)?;
            if version >= 21 {
                let deps = r.i32()?;
                if deps < 0 {
                    return None;
                }
                r.skip(deps as usize * 4)?;
            }
        }
        classes.push(class);
    }
    if (7..14).contains(&version) {
        r.u32()?;
    }
    let object_count = r.i32()?;
    if !(0..=10_000_000).contains(&object_count)
        || object_count as usize > metadata.len().saturating_sub(r.at) / MIN_OBJECT_ENTRY
    {
        return None;
    }
    let mut objects = Vec::with_capacity(object_count as usize);
    for _ in 0..object_count {
        if version >= 14 {
            r.align4();
            r.u64()?;
        } else {
            r.u32()?;
        }
        let offset = if version >= 22 { r.u64()? } else { r.u32()? as u64 };
        let size = r.u32()? as u64;
        let type_id = r.i32()?;
        let mut class = if version >= 16 {
            usize::try_from(type_id).ok().and_then(|at| classes.get(at)).copied().unwrap_or(-1)
        } else {
            type_id
        };
        if version < 16 {
            class = r.u16()? as i32;
        }
        if version < 11 {
            r.u16()?;
        }
        if (11..17).contains(&version) {
            r.u16()?;
        }
        if version == 15 || version == 16 {
            r.u8()?;
        }
        objects.push(Object {
            class,
            offset,
            size,
        });
    }
    Some(objects)
}

// ------------ Shader Objects ------------
// A Shader's programs per platform are found by the blob's shape, nested or flat; only Direct3D 11's pieces (platform
// 4, run by DX11 and DX12) are decoded, stored or LZ4. Without such a piece the object is searched for stored DXBC.
const PLATFORM_D3D11: u32 = 4;
const MAX_PLATFORMS: usize = 32;
const MAX_PLATFORM_ID: u32 = 64;
const MAX_SEGMENTS: usize = 16;

// Returns a Shader object's distinct DXBC containers, searching the whole object when no blob is found.
fn shader_containers(object: &[u8], big_endian: bool) -> Group {
    let Some(pieces) = find_blob(object, big_endian) else {
        return dxbc::carve(object)
            .into_iter()
            .map(|c| c.bytes().to_vec())
            .collect();
    };
    let mut seen: HashSet<&[u8]> = HashSet::new();
    let mut out = Vec::new();
    for piece in &pieces {
        for c in dxbc::carve(piece) {
            if seen.insert(c.bytes()) {
                out.push(c.bytes().to_vec());
            }
        }
    }
    out
}

struct Piece {
    platform: u32,
    offset: u32,
    compressed: u32,
    decompressed: u32,
}

// Searches a Shader object for its per-platform program blob and returns the D3D11 programs.
fn find_blob(object: &[u8], big_endian: bool) -> Option<Vec<Vec<u8>>> {
    let mut at = 0;
    while at + 8 <= object.len() {
        if let Some(pieces) = blob_at(object, at, big_endian) {
            return Some(pieces);
        }
        at += 4;
    }
    None
}

// Tries to read the program blob at one offset, nested or flat, returning its D3D11 programs.
fn blob_at(object: &[u8], at: usize, big_endian: bool) -> Option<Vec<Vec<u8>>> {
    let mut r = Cursor::new(object, big_endian);
    r.at = at;
    let count = r.u32()? as usize;
    if !(1..=MAX_PLATFORMS).contains(&count) {
        return None;
    }
    let mut platforms = Vec::with_capacity(count);
    for _ in 0..count {
        let id = r.u32()?;
        if id > MAX_PLATFORM_ID {
            return None;
        }
        platforms.push(id);
    }
    let after_platforms = r.at;
    for nested in [true, false] {
        r.at = after_platforms;
        let Some(pieces) = read_pieces(&mut r, &platforms, nested) else {
            continue;
        };
        let Some(blob) = r.u32().filter(|len| *len > 0).and_then(|len| r.take(len as usize)) else {
            continue;
        };
        if let Some(programs) = d3d11_programs(&pieces, blob) {
            return Some(programs);
        }
    }
    None
}

// Returns the D3D11 programs from a blob, decoding LZ4 ones, or nothing when a piece is out of bounds.
fn d3d11_programs(pieces: &[Piece], blob: &[u8]) -> Option<Vec<Vec<u8>>> {
    let fits = pieces.iter().all(|p| {
        p.offset as u64 + p.compressed as u64 <= blob.len() as u64 && p.decompressed as u64 <= MAX_OBJECT
    });
    if !fits {
        return None;
    }
    let mut out = Vec::new();
    for p in pieces.iter().filter(|p| p.platform == PLATFORM_D3D11 && p.compressed > 0) {
        let raw = &blob[p.offset as usize..p.offset as usize + p.compressed as usize];
        if p.compressed == p.decompressed {
            out.push(raw.to_vec());
            continue;
        }
        if !expands_within(2, p.compressed as u64, p.decompressed as u64) {
            return None;
        }
        out.push(lz4_block(raw, p.decompressed as usize)?);
    }
    (!out.is_empty()).then_some(out)
}

// Reads the offset, packed and unpacked size columns of a blob's pieces, nested or flat.
fn read_pieces(r: &mut Cursor, platforms: &[u32], nested: bool) -> Option<Vec<Piece>> {
    let mut columns: Vec<Vec<u32>> = Vec::with_capacity(3);
    let mut shape: Vec<usize> = Vec::with_capacity(platforms.len());
    for column in 0..3 {
        if r.u32()? as usize != platforms.len() {
            return None;
        }
        let mut values = Vec::new();
        for p in 0..platforms.len() {
            let count = if nested { r.u32()? as usize } else { 1 };
            if !(1..=MAX_SEGMENTS).contains(&count) {
                return None;
            }
            if column == 0 {
                shape.push(count);
            } else if shape[p] != count {
                return None;
            }
            for _ in 0..count {
                values.push(r.u32()?);
            }
        }
        columns.push(values);
    }
    let owners = shape.iter().zip(platforms).flat_map(|(count, id)| std::iter::repeat_n(*id, *count));
    Some(
        owners
            .enumerate()
            .map(|(i, platform)| Piece {
                platform,
                offset: columns[0][i],
                compressed: columns[1][i],
                decompressed: columns[2][i],
            })
            .collect(),
    )
}

// ------------ Graphics APIs ------------
// BuildSettings (globalgamemanagers, loose or in data.unity3d) ends with the renderers in try order; the last run's API
// is the first "Version:" line naming one in the head of the game's LocalLow log, read without blocking the game.
const RENDERERS: [(u32, &str); 4] = [(2, "dx11"), (17, "gl"), (18, "dx12"), (21, "vulkan")];
const MAX_RENDERERS: usize = 8;
const MANAGERS: &str = "globalgamemanagers";
const LOG_HEAD: u64 = 256 * 1024;
const PLAYER_LOG: &str = "Player.log";

// Returns the graphics APIs the build lists in try order, or none when they cannot be read.
pub fn build_apis(data_dir: &Path) -> Vec<&'static str> {
    let loose = data_dir.join(MANAGERS);
    let found = match loose.is_file() {
        true => Disk::open(&loose).ok().and_then(|(mut disk, len)| {
            build_settings(&mut FileSource { disk: &mut disk, len })
        }),
        false => bundled_build_settings(&data_dir.join("data.unity3d")),
    };
    found.and_then(|(object, big_endian)| graphics_apis(&object, big_endian)).unwrap_or_default()
}

// Finds the build settings object inside the game's data bundle.
fn bundled_build_settings(path: &Path) -> Option<(Vec<u8>, bool)> {
    let (mut disk, len) = Disk::open(path).ok()?;
    let mut bundle = Bundle::open(&mut disk, len)?;
    let node = bundle.nodes.iter().find(|node| node.name.eq_ignore_ascii_case(MANAGERS))?;
    let (base, len) = (node.offset, node.size);
    build_settings(&mut NodeSource { bundle: &mut bundle, disk: &mut disk, base, len })
}

// Returns the build settings object's bytes and byte order from a serialized file.
fn build_settings(source: &mut dyn Source) -> Option<(Vec<u8>, bool)> {
    let head = source.read_at(0, 64.min(source.len() as usize))?;
    if !looks_serialized(&head, source.len()) {
        return None;
    }
    let file = serialized(source)?;
    let object = file.objects.iter().find(|o| o.class == CLASS_BUILD_SETTINGS && o.size <= MAX_METADATA)?;
    let bytes = source.read_at(file.data_offset.checked_add(object.offset)?, object.size as usize)?;
    Some((bytes, file.big_endian))
}

// Reads the renderer list at the end of the build settings object, or nothing when unknown.
fn graphics_apis(object: &[u8], big_endian: bool) -> Option<Vec<&'static str>> {
    let named = |id: u32| RENDERERS.iter().find(|(known, _)| *known == id).map(|(_, api)| *api);
    (1..=MAX_RENDERERS).find_map(|n| {
        let start = object.len().checked_sub(4 * (n + 1))?;
        let mut r = Cursor::new(&object[start..], big_endian);
        if r.u32()? as usize != n {
            return None;
        }
        (0..n).map(|_| r.u32().and_then(named)).collect()
    })
}

// Returns the API the game's last run used, from its LocalLow log, with a stamp of that log.
pub fn last_run(data_dir: &Path, log_name: Option<&str>) -> Option<(&'static str, String)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

    let info = std::fs::read(data_dir.join("app.info")).ok()?;
    let (company, product) = app_info(&String::from_utf8_lossy(&info))?;
    let path = local_low()?.join(company).join(product).join(log_name.unwrap_or(PLAYER_LOG));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    let mut head = Vec::new();
    file.take(LOG_HEAD).read_to_end(&mut head).ok()?;
    let api = log_api(&String::from_utf8_lossy(&head))?;
    Some((api, format!("{}:{}", meta.len(), mtime_ms(&meta))))
}

// Reads the company and product names from app.info, refusing names that would leave the folder.
fn app_info(text: &str) -> Option<(String, String)> {
    let mut lines = text.lines().map(str::trim);
    let name = |line: Option<&str>| {
        line.filter(|name| !name.is_empty() && *name != ".." && !name.contains(['/', '\\', ':'])).map(str::to_string)
    };
    Some((name(lines.next())?, name(lines.next())?))
}

// Returns the API named on the log's first matching Version line.
fn log_api(text: &str) -> Option<&'static str> {
    const NAMED: [(&str, &str); 3] = [("Direct3D 11", "dx11"), ("Direct3D 12", "dx12"), ("Vulkan", "vulkan")];
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("Version:")?.trim_start();
        NAMED.iter().find(|(name, _)| rest.starts_with(name)).map(|(_, api)| *api)
    })
}

// Returns the user's LocalLow folder.
pub(super) fn local_low() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppDataLow, SHGetKnownFolderPath};

    let mut path: *mut u16 = std::ptr::null_mut();
    let found = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppDataLow, 0, std::ptr::null_mut(), &mut path) };
    let dir = (found >= 0 && !path.is_null()).then(|| {
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(path, len) }))
    });
    unsafe { CoTaskMemFree(Some(path as *const _)) };
    dir
}

#[cfg(test)]
pub(super) mod tests;
