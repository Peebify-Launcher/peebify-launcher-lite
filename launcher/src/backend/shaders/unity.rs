// ------------ Unity Shader Reader ------------
// Reads, read-only, the compiled shaders a Unity game ships in its serialized files and UnityFS bundles, one group of
// DXBC containers per shader, plus the graphics APIs the build lists and the one its last run used.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use peebify_helpers::shaders::dxbc;

use crate::backend::shaders::library::mtime_ms;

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
// is the first "Version:" line naming one in the game's LocalLow log, else Vulkan when a Vulkan-only line is there.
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
    let (meta, text) = log_head(&game_local_low(data_dir)?.join(log_name.unwrap_or(PLAYER_LOG)))?;
    let api = log_api(&text)?;
    Some((api, format!("{}:{}", meta.len(), mtime_ms(&meta))))
}

// Returns the game's own LocalLow folder, under the names in its app.info.
fn game_local_low(data_dir: &Path) -> Option<PathBuf> {
    let info = std::fs::read(data_dir.join("app.info")).ok()?;
    let (company, product) = app_info(&String::from_utf8_lossy(&info))?;
    Some(local_low()?.join(company).join(product))
}

// Reads the head of a log the game may still be writing, with the log's metadata.
fn log_head(path: &Path) -> Option<(std::fs::Metadata, String)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    let mut head = Vec::new();
    file.take(LOG_HEAD).read_to_end(&mut head).ok()?;
    Some((meta, String::from_utf8_lossy(&head).into_owned()))
}

// Reads the company and product names from app.info, refusing names that would leave the folder.
fn app_info(text: &str) -> Option<(String, String)> {
    let mut lines = text.lines().map(str::trim);
    let name = |line: Option<&str>| {
        line.filter(|name| !name.is_empty() && *name != ".." && !name.contains(['/', '\\', ':'])).map(str::to_string)
    };
    Some((name(lines.next())?, name(lines.next())?))
}

// Returns the API named on the log's first matching Version line, or Vulkan when the log has a line only it prints.
fn log_api(text: &str) -> Option<&'static str> {
    const NAMED: [(&str, &str); 3] = [("Direct3D 11", "dx11"), ("Direct3D 12", "dx12"), ("Vulkan", "vulkan")];
    const VULKAN_ONLY: [&str; 2] = ["Vulkan PSO:", "(colorspace: "];
    let named = text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("Version:")?.trim_start();
        NAMED.iter().find(|(name, _)| rest.starts_with(name)).map(|(_, api)| *api)
    });
    named.or_else(|| VULKAN_ONLY.iter().any(|mark| text.contains(mark)).then_some("vulkan"))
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

// ------------ Unity's Vulkan Pipeline Cache ------------
// A Vulkan game keeps its pipeline cache file beside its log. A compile starts from it and saves into a copy of its own
// in the shader folder, which is handed to the game; the game's next log tells whether it took the file's header.
pub(super) const PSO_PENDING: &str = "vulkan.pso";
const PSO_CACHE: &str = "vulkan_pso_cache.bin";
const PSO_REFUSED: &str = "Vulkan PSO: Invalid or outdated unity cache header";
const PSO_HEAD: usize = 32;
const PSO_LENGTH: std::ops::Range<usize> = 24..28;

// Returns where the game keeps its Vulkan pipeline cache file.
pub(super) fn pso_cache(data_dir: &Path) -> Option<PathBuf> {
    Some(game_local_low(data_dir)?.join(PSO_CACHE))
}

// Reads a cache file's Unity header, all but its data length, as hex, or nothing when the file is shorter than one.
pub(super) fn pso_header(path: &Path) -> Option<String> {
    let mut head = [0u8; PSO_HEAD];
    File::open(path).and_then(|mut file| file.read_exact(&mut head)).ok()?;
    let kept = head.iter().enumerate().filter(|(at, _)| !PSO_LENGTH.contains(at));
    Some(kept.map(|(_, byte)| format!("{byte:02x}")).collect())
}

// Returns a stamp of a file's size and modified time, or nothing when it isn't there.
pub(super) fn file_stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    Some(format!("{}:{}", meta.len(), mtime_ms(&meta)))
}

// Puts the compile's cache file in the game's place through a part file, so a cut copy leaves the game's file whole.
pub(super) fn hand_over_pso(pending: &Path, game: &Path) -> std::io::Result<()> {
    let part = game.with_extension("peebify-part");
    std::fs::copy(pending, &part)?;
    std::fs::rename(&part, game)
}

// Tells whether the game took the cache file handed to it, from a Vulkan run logged after the handover, or nothing yet.
pub fn pso_taken(data_dir: &Path, log_name: Option<&str>, since_ms: i64) -> Option<bool> {
    let (meta, text) = log_head(&game_local_low(data_dir)?.join(log_name.unwrap_or(PLAYER_LOG)))?;
    took_pso(&text, mtime_ms(&meta), since_ms)
}

// Tells from a log and when it was written whether a Vulkan run after the handover took the file, or nothing yet.
fn took_pso(log: &str, written_ms: i64, since_ms: i64) -> Option<bool> {
    (written_ms > since_ms && log_api(log) == Some("vulkan")).then(|| !log.contains(PSO_REFUSED))
}

// ------------ UnityFS Bundles ------------
// The header, then the block and directory info (often LZ4 itself), then data blocks decompressed on demand. An LZ4
// block may claim at most 256 times its packed size, checked before anything is read for it.

impl Bundle {
    // Reads a UnityFS bundle's header, blocks and nodes, or nothing when they are damaged or oversized.
    fn open(disk: &mut Disk, file_len: u64) -> Option<Bundle> {
        let head = disk.read_at(0, file_len.min(512) as usize)?;
        let mut r = Cursor::new(&head, true);
        r.skip(8)?;
        let format = r.u32()?;
        r.cstr()?;
        r.cstr()?;
        r.u64()?;
        let info_compressed = r.u32()? as u64;
        let info_uncompressed = r.u32()? as u64;
        let flags = r.u32()?;
        if info_compressed > file_len.min(MAX_METADATA)
            || info_uncompressed > MAX_METADATA
            || !expands_within((flags & 0x3f) as u16, info_compressed, info_uncompressed)
        {
            return None;
        }
        let info_uncompressed = info_uncompressed as usize;
        let mut header_end = r.at as u64;
        if format >= 7 {
            header_end = align(header_end, 16);
        }
        let info_at_end = flags & 0x80 != 0;
        let info_offset = if info_at_end {
            file_len.checked_sub(info_compressed)?
        } else {
            header_end
        };
        if info_offset + info_compressed > file_len {
            return None;
        }
        let raw = disk.read_at(info_offset, info_compressed as usize)?;
        let info = decompress(&raw, info_uncompressed, (flags & 0x3f) as u16)?;
        let mut r = Cursor::new(&info, true);
        r.skip(16)?;
        let block_count = r.i32()?;
        if !(0..=1_000_000).contains(&block_count) || block_count as usize > info.len() / 10 {
            return None;
        }
        let mut data_at = if info_at_end {
            header_end
        } else {
            header_end + info_compressed
        };
        if flags & 0x200 != 0 {
            data_at = align(data_at, 16);
        }
        let mut blocks = Vec::with_capacity(block_count as usize);
        let mut stream = 0u64;
        for _ in 0..block_count {
            let uncompressed = r.u32()?;
            let compressed = r.u32()?;
            let block_flags = r.u16()?;
            let stored = block_flags & 0x3f == 0;
            let packed_ok = uncompressed <= MAX_BLOCK
                && compressed <= MAX_BLOCK
                && expands_within(block_flags & 0x3f, compressed as u64, uncompressed as u64);
            if (!stored && !packed_ok) || (stored && compressed != uncompressed) {
                return None;
            }
            blocks.push(BlockInfo {
                file_offset: data_at,
                stream_offset: stream,
                compressed,
                uncompressed,
                flags: block_flags,
            });
            data_at += compressed as u64;
            stream += uncompressed as u64;
        }
        if data_at > file_len {
            return None;
        }
        let node_count = r.i32()?;
        if !(0..=100_000).contains(&node_count) {
            return None;
        }
        let mut nodes = Vec::new();
        for _ in 0..node_count {
            let offset = r.u64()?;
            let size = r.u64()?;
            r.u32()?;
            let name = r.cstr()?;
            if offset.checked_add(size)? <= stream {
                nodes.push(Node { offset, size, name });
            }
        }
        Some(Bundle {
            blocks,
            nodes,
            cache: VecDeque::new(),
        })
    }

    // Returns a decompressed data block, keeping the last few in a small cache.
    fn block(&mut self, disk: &mut Disk, index: usize) -> Option<&[u8]> {
        if let Some(pos) = self.cache.iter().position(|(i, _)| *i == index) {
            let entry = self.cache.remove(pos)?;
            self.cache.push_front(entry);
        } else {
            let info = self.blocks.get(index)?;
            let (offset, compressed, uncompressed, flags) =
                (info.file_offset, info.compressed, info.uncompressed, info.flags);
            let raw = disk.read_at(offset, compressed as usize)?;
            let data = decompress(&raw, uncompressed as usize, flags & 0x3f)?;
            self.cache.push_front((index, data));
            self.cache.truncate(BLOCK_CACHE);
        }
        self.cache.front().map(|(_, d)| d.as_slice())
    }

    // Reads a span of the bundle's data stream across its blocks, reading stored blocks straight from disk.
    fn read_stream(&mut self, disk: &mut Disk, at: u64, len: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        out.try_reserve_exact(len).ok()?;
        let mut pos = at;
        let end = at.checked_add(len as u64)?;
        while pos < end {
            let index = self
                .blocks
                .partition_point(|b| b.stream_offset + b.uncompressed as u64 <= pos);
            let info = self.blocks.get(index)?;
            let (start, file_offset, size, stored) = (info.stream_offset, info.file_offset, info.uncompressed as u64, info.flags & 0x3f == 0);
            let from = pos - start;
            if stored {
                let take = (end - pos).min(size.checked_sub(from)?) as usize;
                if take == 0 {
                    return None;
                }
                out.extend(disk.read_at(file_offset + from, take)?);
                pos += take as u64;
                continue;
            }
            let block = self.block(disk, index)?;
            let from = from as usize;
            let take = ((end - pos) as usize).min(block.len().checked_sub(from)?);
            if take == 0 {
                return None;
            }
            out.extend_from_slice(&block[from..from + take]);
            pos += take as u64;
        }
        Some(out)
    }

    // Collects the shader groups from every serialized node in the bundle, skipping resource nodes.
    fn shaders(&mut self, disk: &mut Disk, stop: &AtomicBool) -> Vec<Group> {
        let nodes: Vec<(u64, u64)> = self
            .nodes
            .iter()
            .filter(|node| {
                let lower = node.name.to_ascii_lowercase();
                !lower.ends_with(".ress") && !lower.ends_with(".resource")
            })
            .map(|node| (node.offset, node.size))
            .collect();
        let mut out = Vec::new();
        for (base, len) in nodes {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(head) = self.read_stream(disk, base, len.min(64) as usize) else {
                continue;
            };
            if !looks_serialized(&head, len) {
                continue;
            }
            let mut source = NodeSource { bundle: self, disk: &mut *disk, base, len };
            if let Some(groups) = read_serialized(&mut source, stop) {
                out.extend(groups);
            }
        }
        out
    }
}

// Rounds a value up to a multiple.
fn align(value: u64, to: u64) -> u64 {
    value.div_ceil(to) * to
}

// Returns a zeroed buffer of this length, or nothing when the memory cannot be had.
fn zeroed(len: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).ok()?;
    buf.resize(len, 0);
    Some(buf)
}

// Tells whether an LZ4 block's claimed size stays within the allowed expansion of its packed size.
fn expands_within(kind: u16, packed: u64, unpacked: u64) -> bool {
    !matches!(kind, 2 | 3) || unpacked <= packed.saturating_mul(MAX_EXPANSION).saturating_add(64)
}

// Decompresses a stored or LZ4 block to its expected size, or nothing for other kinds.
fn decompress(raw: &[u8], uncompressed: usize, kind: u16) -> Option<Vec<u8>> {
    match kind {
        0 => (raw.len() == uncompressed).then(|| raw.to_vec()),
        2 | 3 => lz4_block(raw, uncompressed),
        _ => None,
    }
}

// Decodes a raw LZ4 block, or nothing when it is damaged or not exactly the expected size.
fn lz4_block(src: &[u8], out_len: usize) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(out_len).ok()?;
    let mut i = 0;
    let long_len = |i: &mut usize, mut n: usize| -> Option<usize> {
        loop {
            let b = *src.get(*i)?;
            *i += 1;
            n += b as usize;
            if b != 255 {
                return Some(n);
            }
        }
    };
    while i < src.len() {
        let token = src[i];
        i += 1;
        let mut literals = (token >> 4) as usize;
        if literals == 15 {
            literals = long_len(&mut i, literals)?;
        }
        out.extend_from_slice(src.get(i..i.checked_add(literals)?)?);
        i += literals;
        if i >= src.len() {
            break;
        }
        let offset = u16::from_le_bytes([*src.get(i)?, *src.get(i + 1)?]) as usize;
        i += 2;
        if offset == 0 || offset > out.len() {
            return None;
        }
        let mut matched = (token & 15) as usize;
        if matched == 15 {
            matched = long_len(&mut i, matched)?;
        }
        matched += 4;
        if out.len() + matched > out_len {
            return None;
        }
        let start = out.len() - offset;
        if offset >= matched {
            out.extend_from_within(start..start + matched);
        } else {
            for k in 0..matched {
                let b = out[start + k];
                out.push(b);
            }
        }
    }
    (out.len() == out_len).then_some(out)
}

// ------------ Tests ------------

#[cfg(test)]
pub(super) mod tests {
    use super::{align, *};

    // ------------ Unity Shader Reader Tests ------------
    // LZ4, finding shader blobs by shape, the serialized and UnityFS formats with their limits and stops, Direct3D 11
    // programs only, and the graphics APIs a build lists.

    fn lz4_literals(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let n = data.len();
        if n < 15 {
            out.push((n as u8) << 4);
        } else {
            out.push(0xf0);
            let mut rest = n - 15;
            while rest >= 255 {
                out.push(255);
                rest -= 255;
            }
            out.push(rest as u8);
        }
        out.extend_from_slice(data);
        out
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-unity-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn lz4_handles_literals_and_overlapping_matches() {
        assert_eq!(lz4_block(&lz4_literals(b"hello"), 5).unwrap(), b"hello");
        let block = [0x33, b'a', b'b', b'c', 3, 0, 0x10, b'z'];
        assert_eq!(lz4_block(&block, 11).unwrap(), b"abcabcabcaz");
        let overlap = [0x1f, b'x', 1, 0, 2, 0x10, b'y'];
        let mut expected = vec![b'x'; 22];
        expected.push(b'y');
        assert_eq!(lz4_block(&overlap, 23).unwrap(), expected);
        assert!(lz4_block(&block, 12).is_none());
        assert!(lz4_block(&[0x10, b'a', 9, 0], 10).is_none());
        let long = vec![7u8; 300];
        assert_eq!(lz4_block(&lz4_literals(&long), 300).unwrap(), long);
    }

    type Pieces = Vec<(Vec<u8>, u32)>;

    fn blob_object(prefix: &[u8], platforms: &[(u32, Pieces)], nested: bool) -> Vec<u8> {
        let mut obj = prefix.to_vec();
        let push = |obj: &mut Vec<u8>, v: u32| obj.extend(v.to_le_bytes());
        push(&mut obj, platforms.len() as u32);
        for (id, _) in platforms {
            push(&mut obj, *id);
        }
        let mut blob: Vec<u8> = Vec::new();
        let mut columns: [Vec<Vec<u32>>; 3] = Default::default();
        for (_, pieces) in platforms {
            let mut rows: [Vec<u32>; 3] = Default::default();
            for (raw, decompressed) in pieces {
                rows[0].push(blob.len() as u32);
                rows[1].push(raw.len() as u32);
                rows[2].push(*decompressed);
                blob.extend(raw);
            }
            for (column, row) in columns.iter_mut().zip(rows) {
                column.push(row);
            }
        }
        for column in &columns {
            push(&mut obj, platforms.len() as u32);
            for values in column {
                if nested {
                    push(&mut obj, values.len() as u32);
                }
                for value in values {
                    push(&mut obj, *value);
                }
            }
        }
        push(&mut obj, blob.len() as u32);
        obj.extend(blob);
        obj
    }

    #[test]
    fn finds_a_flat_or_nested_blob_by_shape() {
        let payload = b"....DXBCnot-a-real-container....".to_vec();
        let compressed = lz4_literals(&payload);
        for nested in [false, true] {
            let obj = blob_object(&[0xAA; 12], &[(4, vec![(compressed.clone(), payload.len() as u32)])], nested);
            let pieces = find_blob(&obj, false).expect("blob found");
            assert_eq!(pieces, vec![payload.clone()]);
        }
    }

    #[test]
    fn only_direct3d_11_pieces_are_decoded_whether_packed_or_stored() {
        let dx = dxbc();
        let packed = (lz4_literals(&dx), dx.len() as u32);
        let spirv = vec![0x03, 0x02, 0x23, 0x07, 1, 2, 3, 4];
        for nested in [true, false] {
            let stored_vulkan =
                blob_object(&[], &[(4, vec![packed.clone()]), (18, vec![(spirv.clone(), spirv.len() as u32)])], nested);
            assert_eq!(find_blob(&stored_vulkan, false), Some(vec![dx.clone()]), "a stored Vulkan piece");
            let empty_gl = blob_object(&[], &[(15, vec![(Vec::new(), 0)]), (4, vec![packed.clone()])], nested);
            assert_eq!(find_blob(&empty_gl, false), Some(vec![dx.clone()]), "an empty GL piece");
            let stored = blob_object(&[], &[(4, vec![(dx.clone(), dx.len() as u32)])], nested);
            assert_eq!(find_blob(&stored, false), Some(vec![dx.clone()]), "a stored piece is taken as it is");
        }
        let segments = blob_object(&[], &[(4, vec![packed.clone(), (dx.clone(), dx.len() as u32)])], true);
        assert_eq!(find_blob(&segments, false), Some(vec![dx.clone(), dx.clone()]));
        let too_many = blob_object(&[], &[(4, vec![packed.clone(); MAX_SEGMENTS + 1])], true);
        assert!(find_blob(&too_many, false).is_none());
    }

    #[test]
    fn a_decoy_with_the_right_shape_but_no_lz4_inside_is_passed_over() {
        let dx = dxbc();
        let packed = (lz4_literals(&dx), dx.len() as u32);
        for nested in [true, false] {
            let decoy = blob_object(&[], &[(4, vec![(vec![0xff; 8], 64)])], nested);
            let real = blob_object(&[], &[(4, vec![packed.clone()])], nested);
            assert_eq!(find_blob(&[decoy, real].concat(), false), Some(vec![dx.clone()]), "nested: {nested}");
        }
    }

    #[test]
    fn a_vulkan_only_shader_has_no_direct3d_11_programs() {
        let spirv = vec![0x03u8, 0x02, 0x23, 0x07, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
        let object = blob_object(&[], &[(18, vec![(lz4_literals(&spirv), spirv.len() as u32)])], true);
        assert!(find_blob(&object, false).is_none());
        assert!(shader_containers(&object, false).is_empty());
    }

    fn dxbc() -> Vec<u8> {
        let mut container = b"DXBC".to_vec();
        container.extend([0u8; 16]);
        for value in [1u32, 44, 1, 36] {
            container.extend(value.to_le_bytes());
        }
        container.extend(b"SHEX");
        container.extend(0u32.to_le_bytes());
        container
    }

    fn serialized_as(version: u32, classes: &[i32], objects: &[(i32, Vec<u8>)]) -> Vec<u8> {
        serialized_with(version, classes, objects, false)
    }

    fn serialized_with(version: u32, classes: &[i32], objects: &[(i32, Vec<u8>)], tree: bool) -> Vec<u8> {
        let mut meta = b"2021.3.0f1\0".to_vec();
        meta.extend(19u32.to_le_bytes());
        meta.push(u8::from(tree));
        meta.extend((classes.len() as i32).to_le_bytes());
        for class in classes {
            meta.extend(class.to_le_bytes());
            meta.push(0);
            if version >= 17 {
                meta.extend(0u16.to_le_bytes());
            }
            if *class == 114 {
                meta.extend([0u8; 16]);
            }
            meta.extend([0u8; 16]);
            if tree {
                let node = if version >= 19 { 32 } else { 24 };
                meta.extend(2i32.to_le_bytes());
                meta.extend(5i32.to_le_bytes());
                meta.extend(vec![0xab; 2 * node + 5]);
                if version >= 21 {
                    meta.extend(1i32.to_le_bytes());
                    meta.extend([0xcd; 4]);
                }
            }
        }
        meta.extend((objects.len() as i32).to_le_bytes());
        let mut offset = 0u64;
        for (type_index, object) in objects {
            meta.resize(meta.len().div_ceil(4) * 4, 0);
            meta.extend(1u64.to_le_bytes());
            match version >= 22 {
                true => meta.extend(offset.to_le_bytes()),
                false => meta.extend((offset as u32).to_le_bytes()),
            }
            meta.extend((object.len() as u32).to_le_bytes());
            meta.extend(type_index.to_le_bytes());
            if version < 17 {
                meta.extend(0u16.to_le_bytes());
                meta.push(0);
            }
            offset += object.len() as u64;
        }
        let header = if version >= 22 { 48 } else { 20 };
        let data_offset = align(header + meta.len() as u64, 16);
        let len = data_offset + offset;
        let mut out = Vec::new();
        if version >= 22 {
            for value in [0, 0, version, 0] {
                out.extend(value.to_be_bytes());
            }
            out.extend([0u8; 4]);
            out.extend((meta.len() as u32).to_be_bytes());
            out.extend(len.to_be_bytes());
            out.extend(data_offset.to_be_bytes());
            out.extend(0u64.to_be_bytes());
        } else {
            for value in [meta.len() as u32, len as u32, version, data_offset as u32] {
                out.extend(value.to_be_bytes());
            }
            out.extend([0u8; 4]);
        }
        out.extend(meta);
        out.resize(data_offset as usize, 0);
        for (_, object) in objects {
            out.extend(object);
        }
        out
    }

    fn serialized(objects: &[Vec<u8>]) -> Vec<u8> {
        let objects: Vec<(i32, Vec<u8>)> = objects.iter().map(|object| (0, object.clone())).collect();
        serialized_as(17, &[CLASS_SHADER], &objects)
    }

    pub(in crate::backend) fn shader_file(seed: u8) -> Vec<u8> {
        let mut shader = dxbc();
        shader[4] = seed;
        serialized(&[shader])
    }

    fn bundle_as(format: u32, nodes: &[(String, Vec<u8>)], info_kind: u32) -> Vec<u8> {
        let stream: Vec<u8> = nodes.iter().flat_map(|(_, node)| node.iter().copied()).collect();
        let mut info = vec![0u8; 16];
        info.extend(1i32.to_be_bytes());
        info.extend((stream.len() as u32).to_be_bytes());
        info.extend((stream.len() as u32).to_be_bytes());
        info.extend(0u16.to_be_bytes());
        info.extend((nodes.len() as i32).to_be_bytes());
        let mut at = 0u64;
        for (name, node) in nodes {
            info.extend(at.to_be_bytes());
            info.extend((node.len() as u64).to_be_bytes());
            info.extend(4u32.to_be_bytes());
            info.extend(name.as_bytes());
            info.push(0);
            at += node.len() as u64;
        }
        let packed = if info_kind == 0 { info.clone() } else { lz4_literals(&info) };
        let mut out = b"UnityFS\0".to_vec();
        out.extend(format.to_be_bytes());
        out.extend(b"5.x.x\x002019.4.0f1\0");
        let head_len = out.len() as u64 + 20;
        let header_end = if format >= 7 { align(head_len, 16) } else { head_len } as usize;
        let total = header_end + packed.len() + stream.len();
        out.extend((total as u64).to_be_bytes());
        for value in [packed.len() as u32, info.len() as u32, info_kind] {
            out.extend(value.to_be_bytes());
        }
        out.resize(header_end, 0);
        out.extend(packed);
        out.extend(stream);
        out
    }

    fn unityfs(
        format: u32,
        blocks: &[(&[u8], u16)],
        nodes: &[(&str, u64, u64)],
        info_kind: u32,
        flags: u32,
    ) -> Vec<u8> {
        let packed: Vec<Vec<u8>> = blocks
            .iter()
            .map(|(data, kind)| match kind {
                0 => data.to_vec(),
                2 | 3 => lz4_literals(data),
                _ => vec![0x5d; 13],
            })
            .collect();
        let mut info = vec![0u8; 16];
        info.extend((blocks.len() as i32).to_be_bytes());
        for ((data, kind), raw) in blocks.iter().zip(&packed) {
            info.extend((data.len() as u32).to_be_bytes());
            info.extend((raw.len() as u32).to_be_bytes());
            info.extend(kind.to_be_bytes());
        }
        info.extend((nodes.len() as i32).to_be_bytes());
        for (name, offset, size) in nodes {
            info.extend(offset.to_be_bytes());
            info.extend(size.to_be_bytes());
            info.extend(4u32.to_be_bytes());
            info.extend(name.as_bytes());
            info.push(0);
        }
        let info_packed = match info_kind {
            0 => info.clone(),
            1 => vec![0x5d; 32],
            _ => lz4_literals(&info),
        };
        let mut out = b"UnityFS\0".to_vec();
        out.extend(format.to_be_bytes());
        out.extend(b"5.x.x\x002019.4.0f1\0");
        let head_len = out.len() as u64 + 20;
        let header_end = if format >= 7 { align(head_len, 16) } else { head_len } as usize;
        let at_end = flags & 0x80 != 0;
        let mut data_at = if at_end { header_end } else { header_end + info_packed.len() };
        if flags & 0x200 != 0 {
            data_at = align(data_at as u64, 16) as usize;
        }
        let data = packed.concat();
        let total = data_at + data.len() + if at_end { info_packed.len() } else { 0 };
        out.extend((total as u64).to_be_bytes());
        for value in [info_packed.len() as u32, info.len() as u32, info_kind | flags] {
            out.extend(value.to_be_bytes());
        }
        out.resize(header_end, 0);
        if !at_end {
            out.extend(&info_packed);
        }
        out.resize(data_at, 0);
        out.extend(data);
        if at_end {
            out.extend(info_packed);
        }
        out
    }

    fn bundle(nodes: &[Vec<u8>]) -> Vec<u8> {
        let named: Vec<(String, Vec<u8>)> =
            nodes.iter().enumerate().map(|(index, node)| (format!("CAB-{index}"), node.clone())).collect();
        bundle_as(6, &named, 0)
    }

    struct Stopping<'a> {
        bytes: Vec<u8>,
        reads: usize,
        stop_at: usize,
        stop: &'a AtomicBool,
    }

    impl Source for Stopping<'_> {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn read_at(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
            self.reads += 1;
            if self.reads == self.stop_at {
                self.stop.store(true, Ordering::Relaxed);
            }
            self.bytes.get(at as usize..at as usize + len).map(<[u8]>::to_vec)
        }
    }

    #[test]
    fn a_stop_inside_a_bundle_or_a_serialized_file_reads_as_stopped() {
        let dir = temp("stop");
        let (plain, packed) = (dir.join("level0"), dir.join("data.unity3d"));
        std::fs::write(&plain, serialized(&[dxbc(), dxbc()])).unwrap();
        std::fs::write(&packed, bundle(&[serialized(&[dxbc()]), serialized(&[dxbc(), dxbc()])])).unwrap();
        let (go, stop) = (AtomicBool::new(false), AtomicBool::new(true));
        assert!(matches!(scan_file(&plain, &go), FileShaders::Shaders(groups) if groups.len() == 2));
        assert!(matches!(scan_file(&packed, &go), FileShaders::Shaders(groups) if groups.len() == 3));
        assert!(matches!(scan_file(&plain, &stop), FileShaders::Stopped), "a file cut short isn't noted as read");
        assert!(matches!(scan_file(&packed, &stop), FileShaders::Stopped));
        let _ = std::fs::remove_dir_all(&dir);

        let midway = AtomicBool::new(false);
        let mut source = Stopping { bytes: serialized(&[dxbc(), dxbc(), dxbc()]), reads: 0, stop_at: 3, stop: &midway };
        let groups = read_serialized(&mut source, &midway).unwrap();
        assert_eq!((groups.len(), source.reads), (1, 3), "the stop is seen before the next object is read");
    }

    #[test]
    fn serialized_formats_16_17_and_22_are_read_and_a_bad_type_index_skips_only_its_object() {
        let dir = temp("formats");
        let go = AtomicBool::new(false);
        let classes = [CLASS_SHADER, CLASS_COMPUTE_SHADER, CLASS_BUILD_SETTINGS];
        for version in [16, 17, 22] {
            let file = serialized_as(version, &classes, &[(0, dxbc()), (1, dxbc()), (2, vec![0; 16])]);
            let path = dir.join(format!("level{version}"));
            std::fs::write(&path, &file).unwrap();
            assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2), "{version}");
            std::fs::write(&path, &file[..file.len() - 1]).unwrap();
            assert!(matches!(scan_file(&path, &go), FileShaders::NotUnity), "{version} one byte short");
        }
        let path = dir.join("level9");
        std::fs::write(&path, serialized_as(17, &classes, &[(0, dxbc()), (7, dxbc()), (-1, dxbc()), (1, dxbc())]))
            .unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unityfs_7_and_8_with_lz4hc_info_are_read_and_a_block_that_expands_too_far_is_refused() {
        let dir = temp("bundles");
        let go = AtomicBool::new(false);
        let path = dir.join("shaders.bundle");
        for format in [7, 8] {
            let file = bundle_as(format, &[("CAB-0".into(), serialized(&[dxbc()]))], 3);
            std::fs::write(&path, &file).unwrap();
            assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 1), "{format}");
            std::fs::write(&path, &file[..file.len() - 1]).unwrap();
            assert!(matches!(scan_file(&path, &go), FileShaders::Unreadable(_)), "{format} one byte short");
        }
        let file = bundle(&[serialized(&[dxbc()])]);
        let info = file.windows(20).position(|w| w[..16] == [0; 16] && w[16..] == [0, 0, 0, 1]).unwrap() + 20;
        let packed = u32::from_be_bytes(file[info + 4..info + 8].try_into().unwrap());
        for (extra, opens) in [(64, true), (65, false)] {
            let mut claimed = file.clone();
            claimed[info..info + 4].copy_from_slice(&(packed * 256 + extra).to_be_bytes());
            claimed[info + 8..info + 10].copy_from_slice(&2u16.to_be_bytes());
            std::fs::write(&path, &claimed).unwrap();
            let found = scan_file(&path, &go);
            assert_eq!(matches!(found, FileShaders::NoShaders), opens, "{extra}");
            assert_eq!(matches!(found, FileShaders::Unreadable(_)), !opens, "{extra}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serialized_formats_with_type_trees_are_read_by_each_formats_node_size_and_dependencies() {
        let dir = temp("trees");
        let go = AtomicBool::new(false);
        let classes = [114, CLASS_SHADER, CLASS_COMPUTE_SHADER];
        for version in [16, 17, 19, 21, 22] {
            let file = serialized_with(version, &classes, &[(1, dxbc()), (0, vec![0; 24]), (2, dxbc())], true);
            let path = dir.join(format!("level{version}"));
            std::fs::write(&path, &file).unwrap();
            assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(groups) if groups.len() == 2), "{version}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stored_and_an_lz4_block_read_as_one_stream_with_the_block_info_at_either_end_and_the_data_aligned() {
        let dir = temp("blocks");
        let go = AtomicBool::new(false);
        let path = dir.join("shaders.bundle");
        let (first, second) = (serialized(&[dxbc()]), serialized(&[dxbc(), dxbc()]));
        let stream = [first.clone(), second.clone()].concat();
        let split = first.len() / 2;
        let nodes = [("CAB-0", 0, first.len() as u64), ("CAB-1", first.len() as u64, second.len() as u64)];
        for format in [7, 8] {
            for flags in [0, 0x80, 0x200, 0x280] {
                for info_kind in [0, 3] {
                    let blocks = [(&stream[..split], 0), (&stream[split..], 3)];
                    std::fs::write(&path, unityfs(format, &blocks, &nodes, info_kind, flags)).unwrap();
                    let found = scan_file(&path, &go);
                    let read = matches!(found, FileShaders::Shaders(groups) if groups.len() == 3);
                    assert!(read, "format {format}, flags {flags:#x}, block info kind {info_kind}");
                }
            }
        }
        let plain = unityfs(7, &[(&stream[..], 0)], &nodes, 0, 0);
        assert!(unityfs(7, &[(&stream[..], 0)], &nodes, 0, 0x200).len() > plain.len(), "the data start moves to 16");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bundle_past_its_limits_or_packed_with_lzma_reads_as_far_as_it_can() {
        let dir = temp("limits");
        let go = AtomicBool::new(false);
        let path = dir.join("shaders.bundle");
        let node = serialized(&[dxbc()]);
        let whole = [("CAB-0", 0, node.len() as u64)];
        let read = |file: Vec<u8>| {
            std::fs::write(&path, file).unwrap();
            scan_file(&path, &go)
        };
        let mut huge = unityfs(7, &[(&node[..], 2)], &whole, 0, 0);
        let info = huge.windows(20).position(|w| w[..16] == [0; 16] && w[16..] == [0, 0, 0, 1]).unwrap() + 20;
        huge[info..info + 4].copy_from_slice(&(MAX_BLOCK + 1).to_be_bytes());
        assert!(matches!(read(huge), FileShaders::Unreadable(_)), "a packed block over 256 MB");
        let lzma_info = unityfs(7, &[(&node[..], 0)], &whole, 1, 0);
        assert!(matches!(read(lzma_info), FileShaders::Unreadable(_)), "LZMA block info");
        let lzma_block = unityfs(7, &[(&node[..], 1)], &whole, 3, 0);
        assert!(matches!(read(lzma_block), FileShaders::NoShaders), "an LZMA data block under LZ4 block info");
        let past = [("CAB-0", 0, node.len() as u64), ("CAB-1", node.len() as u64, 1)];
        let skipped = read(unityfs(7, &[(&node[..], 0)], &past, 0, 0));
        assert!(
            matches!(skipped, FileShaders::Shaders(groups) if groups.len() == 1),
            "a node past the stream is skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_locked_file_reads_as_failed_and_a_bundle_it_cant_parse_as_unreadable() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("locked");
        let go = AtomicBool::new(false);
        let path = dir.join("level0");
        std::fs::write(&path, serialized(&[dxbc()])).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        assert!(matches!(scan_file(&path, &go), FileShaders::Failed(why) if !why.is_empty()));
        drop(held);
        assert!(matches!(scan_file(&path, &go), FileShaders::Shaders(_)));
        let garbage = dir.join("garbage.bundle");
        std::fs::write(&garbage, [&b"UnityFS\0"[..], &[0xee; 120]].concat()).unwrap();
        assert!(matches!(scan_file(&garbage, &go), FileShaders::Unreadable(why) if why == NOT_A_BUNDLE));
        let node = serialized(&[dxbc()]);
        let whole = bundle(&[node.clone()]);
        std::fs::write(&garbage, &whole[..whole.len() - node.len() - 1]).unwrap();
        assert!(matches!(scan_file(&garbage, &go), FileShaders::Unreadable(_)), "cut short inside its block info");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_files_follow_a_junction_and_name_a_folder_that_cant_be_listed() {
        let dir = temp("junction");
        let (data, elsewhere) = (dir.join("Game_Data"), dir.join("elsewhere"));
        std::fs::create_dir_all(data.join("aa")).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(data.join("aa").join("one.bundle"), [1u8; 8]).unwrap();
        std::fs::write(data.join("aa").join("skipped.txt"), [1u8; 8]).unwrap();
        std::fs::write(elsewhere.join("two.bundle"), [1u8; 8]).unwrap();
        let link = data.join("linked");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&elsewhere).output();
        assert!(made.is_ok_and(|out| out.status.success()));
        let (files, unlisted) = candidate_files(&data);
        assert_eq!(files, vec![data.join("aa").join("one.bundle"), link.join("two.bundle")]);
        assert!(unlisted.is_empty());
        let gone = dir.join("gone");
        let (none, missing) = candidate_files(&gone);
        assert!(none.is_empty());
        assert!(matches!(missing.as_slice(), [(folder, why)] if *folder == gone && !why.is_empty()));
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_and_system_folders_and_files_are_still_read() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
        };
        let mark = |path: &Path, attributes: u32| {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) }, 0);
        };
        let dir = temp("hidden");
        let data = dir.join("Game_Data");
        std::fs::create_dir_all(&data).unwrap();
        let (hidden, system) = (data.join("level0"), data.join("level1"));
        std::fs::write(&hidden, serialized(&[dxbc()])).unwrap();
        std::fs::write(&system, serialized(&[dxbc()])).unwrap();
        mark(&data, FILE_ATTRIBUTE_HIDDEN);
        mark(&hidden, FILE_ATTRIBUTE_HIDDEN);
        mark(&system, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        let go = AtomicBool::new(false);
        let (files, _) = candidate_files(&data);
        assert_eq!(files, vec![hidden.clone(), system.clone()]);
        assert!(files.iter().all(|file| matches!(scan_file(file, &go), FileShaders::Shaders(_))));
        for path in [&hidden, &system, &data] {
            mark(path, FILE_ATTRIBUTE_NORMAL);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn settings(apis: &[u32]) -> Vec<u8> {
        let mut object = vec![0u8; 24];
        object.extend((apis.len() as u32).to_le_bytes());
        for api in apis {
            object.extend(api.to_le_bytes());
        }
        object
    }

    #[test]
    fn the_build_lists_its_renderers_in_the_order_the_player_tries_them() {
        assert_eq!(graphics_apis(&settings(&[18, 2]), false), Some(vec!["dx12", "dx11"]));
        assert_eq!(graphics_apis(&settings(&[2, 21]), false), Some(vec!["dx11", "vulkan"]));
        assert_eq!(graphics_apis(&settings(&[7]), false), None);
        let dir = temp("build");
        let managers =
            serialized_as(17, &[CLASS_SHADER, CLASS_BUILD_SETTINGS], &[(0, dxbc()), (1, settings(&[2, 18]))]);
        std::fs::write(dir.join(MANAGERS), &managers).unwrap();
        assert_eq!(build_apis(&dir), vec!["dx11", "dx12"]);
        std::fs::remove_file(dir.join(MANAGERS)).unwrap();
        std::fs::write(dir.join("data.unity3d"), bundle_as(7, &[(MANAGERS.into(), managers)], 3)).unwrap();
        assert_eq!(build_apis(&dir), vec!["dx11", "dx12"], "inside data.unity3d");
        std::fs::remove_file(dir.join("data.unity3d")).unwrap();
        assert!(build_apis(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_runs_api_is_its_logs_first_version_line_under_the_app_info_names() {
        assert_eq!(app_info("Company\r\nProduct Name"), Some(("Company".into(), "Product Name".into())));
        assert_eq!(app_info("  Studio  \nGame\n"), Some(("Studio".into(), "Game".into())));
        assert_eq!(app_info("Only one line"), None);
        assert_eq!(app_info("..\r\nGame"), None);
        assert_eq!(app_info("a\\b\r\nGame"), None);
        let log = "Initialize engine version: 2021.3.8f1\r\nDirect3D:\r\n    Version:  Direct3D 11.0 [level 11.1]\r\n";
        assert_eq!(log_api(log), Some("dx11"));
        assert_eq!(log_api("Version: Direct3D 12 [level 12.1]\r\n"), Some("dx12"));
        assert_eq!(log_api("  Version:  Vulkan API version 1.3"), Some("vulkan"));
        assert_eq!(log_api("HGSetupCustomVulkan\r\nVersion: 1.2.3\r\n"), None, "a log without either names none");
        let endfield = "HGSetupCustomVulkan\r\n[Error] Vulkan PSO: Invalid or outdated unity cache header\r\n";
        assert_eq!(log_api(endfield), Some("vulkan"), "a line only Vulkan prints names it");
        assert_eq!(log_api("supported format: 44 (colorspace: 0)\r\n"), Some("vulkan"));
        assert_eq!(log_api("Vulkan PSO: x\r\nVersion: Direct3D 11.0\r\n"), Some("dx11"), "a Version line comes first");
    }

    #[test]
    fn a_pso_cache_header_is_read_without_its_data_length() {
        let dir = std::env::temp_dir().join(format!("peebify-pso-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, short) = (dir.join("a.bin"), dir.join("b.bin"), dir.join("short.bin"));
        let mut head: Vec<u8> = (0..32).collect();
        std::fs::write(&a, &head).unwrap();
        head[24] = 0xff;
        head.extend(b"data");
        std::fs::write(&b, &head).unwrap();
        std::fs::write(&short, [1, 2, 3]).unwrap();
        let read = pso_header(&a).expect("a whole header");
        assert_eq!(read.len(), 56, "28 bytes as hex");
        assert!(read.starts_with("0001") && read.ends_with("1c1d1e1f"));
        assert_eq!(pso_header(&b), Some(read), "the data length is left out");
        assert_eq!(pso_header(&short), None);
        assert!(file_stamp(&a).is_some_and(|stamp| stamp.starts_with("32:")));
        assert!(file_stamp(&dir.join("none")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_vulkan_run_logged_after_the_handover_says_whether_the_game_took_the_cache_file() {
        let refused = "[Error] Vulkan PSO: Invalid or outdated unity cache header\nsupported format: 44";
        let took = "Version: Vulkan 1.3.0 [NVIDIA]\nsome other line";
        assert_eq!(took_pso(refused, 20, 10), Some(false));
        assert_eq!(took_pso(took, 20, 10), Some(true));
        assert_eq!(took_pso(took, 10, 10), None, "a log from before the handover says nothing");
        assert_eq!(took_pso("Version: Direct3D 11.0 [level 11.1]", 20, 10), None, "a Direct3D run waits for Vulkan");
    }

    #[test]
    fn rejects_non_serialized_headers() {
        assert!(!looks_serialized(b"UnityFS\0aaaaaaaaaaaaaaaa", 100));
        let mut head = vec![0u8; 48];
        head[0..4].copy_from_slice(&100u32.to_be_bytes());
        head[4..8].copy_from_slice(&1000u32.to_be_bytes());
        head[8..12].copy_from_slice(&17u32.to_be_bytes());
        head[12..16].copy_from_slice(&200u32.to_be_bytes());
        assert!(looks_serialized(&head, 1000));
        assert!(!looks_serialized(&head, 999));
        let mut newer = vec![0u8; 48];
        newer[20..24].copy_from_slice(&100u32.to_be_bytes());
        newer[24..32].copy_from_slice(&1000u64.to_be_bytes());
        newer[32..40].copy_from_slice(&200u64.to_be_bytes());
        for (version, read) in [(22u32, true), (64, true), (65, false)] {
            newer[8..12].copy_from_slice(&version.to_be_bytes());
            assert_eq!(looks_serialized(&newer, 1000), read, "{version}");
        }
    }

    #[test]
    fn only_a_bundle_or_a_serialized_file_may_hold_shaders_and_one_that_cant_be_opened_is_not_judged() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("sniff");
        let go = AtomicBool::new(false);
        let (cache, level, bundled) = (dir.join("data_0"), dir.join("level0"), dir.join("shaders.bundle"));
        std::fs::write(&cache, [7u8; 300]).unwrap();
        std::fs::write(&level, serialized(&[dxbc()])).unwrap();
        std::fs::write(&bundled, [&BUNDLE_MAGIC[..], &[0xee; 60]].concat()).unwrap();
        assert_eq!(may_hold_shaders(&cache), Some(false));
        assert!(matches!(scan_file(&cache, &go), FileShaders::NotUnity));
        assert_eq!((may_hold_shaders(&level), may_hold_shaders(&bundled)), (Some(true), Some(true)));
        std::fs::write(&cache, b"tiny").unwrap();
        assert_eq!(may_hold_shaders(&cache), Some(false));
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&level).unwrap();
        assert_eq!(may_hold_shaders(&level), None);
        drop(held);
        assert_eq!(may_hold_shaders(&dir.join("gone")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_object_offset_that_overflows_skips_the_object_instead_of_panicking() {
        let dir = temp("overflow");
        let entry = [1u64.to_le_bytes(), 0u64.to_le_bytes()].concat();
        let past = |mut file: Vec<u8>| {
            let at = file.windows(16).position(|w| w == entry).unwrap() + 8;
            file[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
            file
        };
        let path = dir.join("level0");
        std::fs::write(&path, past(serialized_as(22, &[CLASS_SHADER], &[(0, dxbc())]))).unwrap();
        assert!(matches!(scan_file(&path, &AtomicBool::new(false)), FileShaders::NoShaders));
        std::fs::write(dir.join(MANAGERS), past(serialized_as(22, &[CLASS_BUILD_SETTINGS], &[(0, settings(&[2]))])))
            .unwrap();
        assert!(build_apis(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
