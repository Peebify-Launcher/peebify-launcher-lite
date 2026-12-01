// ------------ Kuro Directory Patches ------------
// Applies Kuro's krpdiff (an HDIFF19 directory head joined to an HDIFF13 zstd body) to old files, streaming the new ones with their MD5.
// The format is read as Twintail's MIT hdiffpatch-rs reads it; that licence ships as resources/hdiffpatch-rs-LICENSE.txt.

use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};

use crate::control::{FileEvent, FileHooks};
use crate::fsx::read_exact_at;

const STEP: usize = 1 << 20;
const READ_BUF: usize = 256 << 10;
const MAX_HEAD: u64 = 64 << 20;
const MAX_RLE: u64 = 16 << 20;
const MAX_PATH: usize = 4096;
const ZSTD_WINDOW_LOG_MAX: u32 = 31;

// ------------ What a Patch Declares ------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KrFile {
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Info {
    pub old: Vec<KrFile>,
    pub new: Vec<KrFile>,
    pub new_dirs: Vec<String>,
    pub old_size: u64,
    pub new_size: u64,
    pub covers: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub size: u64,
    pub md5: String,
}

#[derive(Debug, Clone)]
pub struct Applied {
    pub outputs: Vec<Output>,
    pub bytes: u64,
}

#[derive(Debug)]
pub enum KrDiffError {
    BadMagic(String),
    Unsupported(String),
    Corrupt(String),
    FileCount { side: &'static str, declared: usize, given: usize },
    OutputIsBase(PathBuf),
    BaseSize { index: usize, path: PathBuf, expected: u64, actual: u64 },
    Checksum { index: usize, path: PathBuf },
    Cancelled,
    Io { path: PathBuf, error: io::Error },
}

impl fmt::Display for KrDiffError {
    // Formats a patch failure as the message the user sees.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(found) => write!(f, "Not a Kuro patch (it starts with {found:?})"),
            Self::Unsupported(what) => write!(f, "This Kuro patch uses {what}, which Peebify cannot apply"),
            Self::Corrupt(why) => write!(f, "The Kuro patch is damaged: {why}"),
            Self::FileCount { side, declared, given } => {
                write!(f, "The patch has {declared} {side} files but {given} were given")
            }
            Self::OutputIsBase(path) => write!(f, "{} is both a base and an output of the patch", path.display()),
            Self::BaseSize { path, expected, actual, .. } => write!(
                f,
                "{} is {actual} bytes but the patch expects {expected}",
                path.display()
            ),
            Self::Checksum { path, .. } => write!(f, "{} does not match the patch's checksum", path.display()),
            Self::Cancelled => write!(f, "Patching was cancelled"),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for KrDiffError {}

// Returns a mapper that turns an IO error into a patch error naming the given path.
fn io_at(path: &Path) -> impl Fn(io::Error) -> KrDiffError + '_ {
    move |error| KrDiffError::Io { path: path.to_path_buf(), error }
}

// Turns a read error in a patch section into a disk error, or a damaged patch when the data is bad.
fn read_err(patch: &Path, what: &str, error: io::Error) -> KrDiffError {
    if error.raw_os_error().is_some() {
        return KrDiffError::Io { path: patch.to_path_buf(), error };
    }
    if error.kind() == io::ErrorKind::UnexpectedEof {
        return KrDiffError::Corrupt(format!("the {what} ends early"));
    }
    KrDiffError::Corrupt(format!("the {what} cannot be read ({error})"))
}

// Returns a damaged patch error with the given reason.
fn corrupt(why: &str) -> KrDiffError {
    KrDiffError::Corrupt(why.to_string())
}

// ------------ Public Calls ------------

// Reads a patch's head and returns the old and new files it declares, without applying it.
pub fn inspect(patch: &Path) -> Result<Info, KrDiffError> {
    parse(patch).map(|layout| layout.info)
}

// Applies a patch to the base files, writing the outputs and removing them again if it fails.
pub fn apply(
    patch: &Path,
    bases: &[PathBuf],
    outputs: &[PathBuf],
    hooks: &dyn FileHooks,
) -> Result<Applied, KrDiffError> {
    let layout = parse(patch)?;
    if bases.len() != layout.info.old.len() {
        return Err(KrDiffError::FileCount { side: "old", declared: layout.info.old.len(), given: bases.len() });
    }
    if outputs.len() != layout.info.new.len() {
        return Err(KrDiffError::FileCount { side: "new", declared: layout.info.new.len(), given: outputs.len() });
    }
    if let Some(path) = outputs.iter().find(|out| bases.contains(out) || patch == out.as_path()) {
        return Err(KrDiffError::OutputIsBase(path.clone()));
    }
    check_rle(patch, &layout.rle)?;
    let old = OldSet::open(&layout.info.old, bases)?;
    checkpoint(hooks)?;
    let mut created = 0;
    let result = run(patch, &layout, &old, outputs, hooks, &mut created);
    if result.is_err() {
        for path in &outputs[..created] {
            let _ = std::fs::remove_file(path);
        }
    }
    result
}

// Waits through a pause and returns a cancelled error when the job is cancelled.
fn checkpoint(hooks: &dyn FileHooks) -> Result<(), KrDiffError> {
    if hooks.is_cancelled() {
        return Err(KrDiffError::Cancelled);
    }
    hooks.wait_if_paused();
    if hooks.is_cancelled() {
        return Err(KrDiffError::Cancelled);
    }
    Ok(())
}

// ------------ Reading the Head ------------

#[derive(Debug, Clone, Copy)]
struct Section {
    at: u64,
    raw: u64,
    packed: u64,
}

impl Section {
    // Returns how many bytes the section takes in the patch file, compressed or not.
    fn stored(&self) -> u64 {
        if self.packed > 0 {
            self.packed
        } else {
            self.raw
        }
    }
}

struct Layout {
    info: Info,
    checksums: Vec<u64>,
    covers: Section,
    rle: Section,
    data: Section,
}

// Reads a single byte.
fn byte(r: &mut impl Read) -> io::Result<u8> {
    let mut one = [0u8; 1];
    r.read_exact(&mut one)?;
    Ok(one[0])
}

// Finishes reading a variable-length number whose first byte, with its tag bits, is already read.
fn varint_after(r: &mut impl Read, first: u8, tag_bits: u32) -> io::Result<u64> {
    let flag = 1u8 << (7 - tag_bits);
    let mut value = u64::from(first & (flag - 1));
    let mut more = first & flag != 0;
    while more {
        if value >> 57 != 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a number is too large"));
        }
        let next = byte(r)?;
        value = (value << 7) | u64::from(next & 0x7f);
        more = next & 0x80 != 0;
    }
    Ok(value)
}

// Reads a variable-length number with no tag bits.
fn varint(r: &mut impl Read) -> io::Result<u64> {
    let first = byte(r)?;
    varint_after(r, first, 0)
}

// Reads bytes up to a delimiter or the limit and tells whether the delimiter was found.
fn until(r: &mut impl Read, delim: u8, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    while out.len() < limit {
        let next = byte(r)?;
        if next == delim {
            return Ok((out, true));
        }
        out.push(next);
    }
    Ok((out, false))
}

// Reads a short text field ending at the delimiter.
fn tag(r: &mut impl Read, delim: u8) -> io::Result<String> {
    let (bytes, _) = until(r, delim, 16)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// Opens a reader over one section of the patch, decompressing it when it is zstd packed.
fn section(patch: &Path, part: &Section, what: &str) -> Result<Box<dyn Read>, KrDiffError> {
    let mut file = File::open(patch).map_err(io_at(patch))?;
    file.seek(SeekFrom::Start(part.at)).map_err(io_at(patch))?;
    if part.packed == 0 {
        return Ok(Box::new(BufReader::with_capacity(READ_BUF, file.take(part.raw))));
    }
    let source = BufReader::with_capacity(READ_BUF, file.take(part.packed));
    let mut decoder =
        zstd::stream::read::Decoder::with_buffer(source).map_err(|e| read_err(patch, what, e))?;
    decoder.window_log_max(ZSTD_WINDOW_LOG_MAX).map_err(|e| read_err(patch, what, e))?;
    Ok(Box::new(decoder.take(part.raw)))
}

// Reads and checks the whole patch layout, refusing unsupported features and truncated files.
fn parse(patch: &Path) -> Result<Layout, KrDiffError> {
    let file = File::open(patch).map_err(io_at(patch))?;
    let length = file.metadata().map_err(io_at(patch))?.len();
    let mut r = BufReader::with_capacity(64 << 10, file);
    let header = |e| read_err(patch, "header", e);

    let (magic, _) = until(&mut r, b'&', 16).map_err(header)?;
    if magic != b"HDIFF19" {
        return Err(KrDiffError::BadMagic(String::from_utf8_lossy(&magic).into_owned()));
    }
    let head_codec = tag(&mut r, b'&').map_err(header)?;
    let checksum = tag(&mut r, 0).map_err(header)?;
    if checksum != "fadler64" {
        return Err(KrDiffError::Unsupported(format!("the {checksum:?} checksum")));
    }
    let head_zstd = codec(&head_codec)?;
    let old_dir = byte(&mut r).map_err(header)? != 0;
    let new_dir = byte(&mut r).map_err(header)? != 0;
    if !old_dir || !new_dir {
        return Err(KrDiffError::Unsupported("a single-file layout".into()));
    }
    let mut fields = [0u64; 17];
    for field in &mut fields {
        *field = varint(&mut r).map_err(header)?;
    }
    let [old_paths, _, new_paths, _, old_count, old_size, new_count, new_size, same_pairs, _, executes, reserved, private_extern, extern_size, head_raw, head_packed, checksum_bytes] =
        fields;
    if same_pairs != 0 {
        return Err(KrDiffError::Unsupported("unchanged-file pairs".into()));
    }
    if executes != 0 {
        return Err(KrDiffError::Unsupported("executable file marks".into()));
    }
    if reserved != 0 {
        return Err(KrDiffError::Unsupported("reserved private data".into()));
    }
    if head_raw > MAX_HEAD {
        return Err(corrupt("the file list is too large"));
    }
    if head_packed > 0 && !head_zstd {
        return Err(corrupt("a compressed file list in an uncompressed patch"));
    }
    let skip = checksum_bytes.checked_mul(4).ok_or_else(|| corrupt("the checksum size is too large"))?;
    let after_checksums = r
        .stream_position()
        .map_err(header)?
        .checked_add(skip)
        .ok_or_else(|| corrupt("the header is too large"))?;
    let head = Section { at: after_checksums, raw: head_raw, packed: head_packed };
    let mut head_bytes = Vec::new();
    section(patch, &head, "file list")?
        .read_to_end(&mut head_bytes)
        .map_err(|e| read_err(patch, "file list", e))?;
    if head_bytes.len() as u64 != head_raw {
        return Err(corrupt("the file list ends early"));
    }
    let counts = Counts { old_paths, new_paths, old_count, new_count };
    let (old, new, new_dirs, checksums) = read_head(&head_bytes, counts).map_err(|e| match e {
        HeadError::Io(e) => read_err(patch, "file list", e),
        HeadError::Bad(why) => KrDiffError::Corrupt(why),
    })?;
    if old.iter().map(|f| f.size).sum::<u64>() != old_size {
        return Err(corrupt("the old file sizes do not add up"));
    }
    if new.iter().map(|f| f.size).sum::<u64>() != new_size {
        return Err(corrupt("the new file sizes do not add up"));
    }

    let body_at = [head.stored(), private_extern, extern_size]
        .iter()
        .try_fold(after_checksums, |at, n| at.checked_add(*n))
        .ok_or_else(|| corrupt("the header is too large"))?;
    if body_at > length {
        return Err(KrDiffError::Corrupt(format!("the file is truncated ({length} bytes)")));
    }
    r.seek(SeekFrom::Start(body_at)).map_err(header)?;
    let body = |e| read_err(patch, "body header", e);
    let (body_magic, _) = until(&mut r, b'&', 16).map_err(body)?;
    if body_magic != b"HDIFF13" {
        return Err(KrDiffError::BadMagic(String::from_utf8_lossy(&body_magic).into_owned()));
    }
    let body_zstd = codec(&tag(&mut r, 0).map_err(body)?)?;
    let mut parts = [0u64; 11];
    for part in &mut parts {
        *part = varint(&mut r).map_err(body)?;
    }
    let [data_size, old_data_size, covers, cover_raw, cover_packed, rle_raw, rle_packed, code_raw, code_packed, diff_raw, diff_packed] =
        parts;
    if data_size != new_size || old_data_size != old_size {
        return Err(corrupt("the body and the file list disagree on sizes"));
    }
    if code_raw != 0 || code_packed != 0 {
        return Err(KrDiffError::Unsupported("byte-level diff data".into()));
    }
    if !body_zstd && (cover_packed > 0 || rle_packed > 0 || diff_packed > 0) {
        return Err(corrupt("a compressed section in an uncompressed patch"));
    }
    let start = r.stream_position().map_err(body)?;
    let cover = Section { at: start, raw: cover_raw, packed: cover_packed };
    let rle = Section { at: cover.at.saturating_add(cover.stored()), raw: rle_raw, packed: rle_packed };
    let data = Section { at: rle.at.saturating_add(rle.stored()), raw: diff_raw, packed: diff_packed };
    let end = data.at.saturating_add(data.stored());
    if end > length {
        return Err(KrDiffError::Corrupt(format!("the file is truncated ({length} of {end} bytes)")));
    }

    let info = Info { old, new, new_dirs, old_size, new_size, covers };
    Ok(Layout { info, checksums, covers: cover, rle, data })
}

// Tells whether a section codec is zstd, refusing any compression other than zstd or none.
fn codec(name: &str) -> Result<bool, KrDiffError> {
    match name {
        "zstd" => Ok(true),
        "" => Ok(false),
        other => Err(KrDiffError::Unsupported(format!("{other:?} compression"))),
    }
}

// ------------ The File List ------------

struct Counts {
    old_paths: u64,
    new_paths: u64,
    old_count: u64,
    new_count: u64,
}

enum HeadError {
    Io(io::Error),
    Bad(String),
}

impl From<io::Error> for HeadError {
    // Wraps a read error from the file list.
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

type Head = (Vec<KrFile>, Vec<KrFile>, Vec<String>, Vec<u64>);

// Reads the file list into the old files, the new files, the new folders and the new checksums.
fn read_head(bytes: &[u8], counts: Counts) -> Result<Head, HeadError> {
    let mut r = bytes;
    let old_paths = paths(&mut r, counts.old_paths)?;
    let new_paths = paths(&mut r, counts.new_paths)?;
    let old_steps = numbers(&mut r, counts.old_count)?;
    let new_steps = numbers(&mut r, counts.new_count)?;
    let old_sizes = numbers(&mut r, counts.old_count)?;
    let new_sizes = numbers(&mut r, counts.new_count)?;
    let checksums = numbers(&mut r, counts.new_count)?;
    let (old, _) = split(old_paths, &old_steps, &old_sizes)?;
    let (new, new_dirs) = split(new_paths, &new_steps, &new_sizes)?;
    Ok((old, new, new_dirs, checksums))
}

// Reads a number of zero-ended UTF-8 paths, refusing ones that are too long.
fn paths(r: &mut &[u8], count: u64) -> Result<Vec<String>, HeadError> {
    let mut out = Vec::new();
    for _ in 0..count {
        let (bytes, ended) = until(r, 0, MAX_PATH)?;
        if !ended {
            return Err(HeadError::Bad("a path is too long".into()));
        }
        let path = String::from_utf8(bytes).map_err(|_| HeadError::Bad("a path is not UTF-8".into()))?;
        out.push(path);
    }
    Ok(out)
}

// Reads a number of variable-length numbers.
fn numbers(r: &mut &[u8], count: u64) -> Result<Vec<u64>, HeadError> {
    let mut out = Vec::new();
    for _ in 0..count {
        out.push(varint(r)?);
    }
    Ok(out)
}

// Splits the paths into files with their sizes and folders, using the step-coded file indexes.
fn split(paths: Vec<String>, steps: &[u64], sizes: &[u64]) -> Result<(Vec<KrFile>, Vec<String>), HeadError> {
    let mut is_file = vec![false; paths.len()];
    let mut last: Option<u64> = None;
    for &step in steps {
        let at = match last {
            None => Some(step),
            Some(prev) => prev.checked_add(step).and_then(|n| n.checked_add(1)),
        };
        let slot = at
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| is_file.get_mut(n))
            .ok_or_else(|| HeadError::Bad("a file index is out of range".into()))?;
        *slot = true;
        last = at;
    }
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut sizes = sizes.iter();
    for (path, file) in paths.into_iter().zip(is_file) {
        if file {
            let size = *sizes.next().ok_or_else(|| HeadError::Bad("a file has no size".into()))?;
            files.push(KrFile { path, size });
        } else {
            dirs.push(path);
        }
    }
    Ok((files, dirs))
}

// Checks the diff controls only copy bytes, refusing patches with byte-level diff data.
fn check_rle(patch: &Path, part: &Section) -> Result<(), KrDiffError> {
    if part.raw > MAX_RLE {
        return Err(KrDiffError::Unsupported("byte-level diff data".into()));
    }
    let mut bytes = Vec::new();
    section(patch, part, "diff controls")?
        .read_to_end(&mut bytes)
        .map_err(|e| read_err(patch, "diff controls", e))?;
    if bytes.len() as u64 != part.raw {
        return Err(corrupt("the diff controls end early"));
    }
    let mut r = bytes.as_slice();
    while !r.is_empty() {
        let first = byte(&mut r).map_err(|e| read_err(patch, "diff controls", e))?;
        varint_after(&mut r, first, 2).map_err(|e| read_err(patch, "diff controls", e))?;
        if first >> 6 != 0 {
            return Err(KrDiffError::Unsupported("byte-level diff data".into()));
        }
    }
    Ok(())
}

// ------------ Old Files ------------

struct OldPart {
    file: File,
    path: PathBuf,
    start: u64,
    len: u64,
}

struct OldSet {
    parts: Vec<OldPart>,
}

impl OldSet {
    // Opens every base file and checks each has the size the patch expects.
    fn open(declared: &[KrFile], bases: &[PathBuf]) -> Result<Self, KrDiffError> {
        let mut parts = Vec::with_capacity(bases.len());
        let mut start = 0u64;
        for (index, (want, path)) in declared.iter().zip(bases).enumerate() {
            let file = File::open(path).map_err(io_at(path))?;
            let actual = file.metadata().map_err(io_at(path))?.len();
            if actual != want.size {
                return Err(KrDiffError::BaseSize { index, path: path.clone(), expected: want.size, actual });
            }
            parts.push(OldPart { file, path: path.clone(), start, len: actual });
            start += actual;
        }
        Ok(Self { parts })
    }

    // Reads bytes at a position across the old files as if they were joined end to end.
    fn read(&self, mut pos: u64, mut buf: &mut [u8]) -> Result<(), KrDiffError> {
        let mut index = self.parts.partition_point(|p| p.start + p.len <= pos);
        while !buf.is_empty() {
            let part = self.parts.get(index).ok_or_else(|| corrupt("a copy runs past the old files"))?;
            let offset = pos - part.start;
            let take = (part.len - offset).min(buf.len() as u64) as usize;
            let (now, rest) = buf.split_at_mut(take);
            read_exact_at(&part.file, now, offset).map_err(io_at(&part.path))?;
            buf = rest;
            pos += take as u64;
            index += 1;
        }
        Ok(())
    }
}

// ------------ Covers ------------

struct Cover {
    delta: i128,
    gap: u64,
    len: u64,
}

// Reads the next copy entry: how far to move in the old data, the new bytes before it and its length.
fn next_cover(r: &mut dyn Read) -> io::Result<Cover> {
    let mut r = r;
    let first = byte(&mut r)?;
    let magnitude = i128::from(varint_after(&mut r, first, 1)?);
    let delta = if first >> 7 != 0 { -magnitude } else { magnitude };
    let gap = varint(&mut r)?;
    let len = varint(&mut r)?;
    Ok(Cover { delta, gap, len })
}

// Builds the new files by alternating new data from the patch with copies from the old files.
fn run(
    patch: &Path,
    layout: &Layout,
    old: &OldSet,
    outputs: &[PathBuf],
    hooks: &dyn FileHooks,
    created: &mut usize,
) -> Result<Applied, KrDiffError> {
    let mut covers = section(patch, &layout.covers, "copy list")?;
    let mut diff = section(patch, &layout.data, "new data")?;
    let sink = Sink::new(&layout.info.new, &layout.checksums, outputs, created)?;
    let mut pump = Pump { sink, hooks, buf: vec![0u8; STEP] };
    let old_size = i128::from(layout.info.old_size);
    let new_size = layout.info.new_size;
    let mut read_pos: i128 = 0;
    let mut written: u64 = 0;
    for _ in 0..layout.info.covers {
        let cover = next_cover(&mut covers).map_err(|e| read_err(patch, "copy list", e))?;
        read_pos += cover.delta;
        if old_size > 0 {
            read_pos = read_pos.rem_euclid(old_size);
        }
        let end = written
            .checked_add(cover.gap)
            .and_then(|n| n.checked_add(cover.len))
            .filter(|n| *n <= new_size)
            .ok_or_else(|| corrupt("a copy runs past the new files"))?;
        pump.from_diff(&mut diff, cover.gap, patch)?;
        if cover.len > 0 {
            if read_pos + i128::from(cover.len) > old_size {
                return Err(corrupt("a copy runs past the old files"));
            }
            pump.from_old(old, read_pos as u64, cover.len)?;
        }
        read_pos += i128::from(cover.len);
        written = end;
    }
    pump.from_diff(&mut diff, new_size - written, patch)?;
    let outputs = pump.sink.finish()?;
    Ok(Applied { outputs, bytes: new_size })
}

// ------------ Writing New Files ------------

struct Pump<'a> {
    sink: Sink<'a>,
    hooks: &'a dyn FileHooks,
    buf: Vec<u8>,
}

impl Pump<'_> {
    // Copies the given number of new bytes from the patch's data section into the new files.
    fn from_diff(&mut self, diff: &mut dyn Read, mut left: u64, patch: &Path) -> Result<(), KrDiffError> {
        while left > 0 {
            let take = left.min(STEP as u64) as usize;
            diff.read_exact(&mut self.buf[..take]).map_err(|e| read_err(patch, "new data", e))?;
            self.push(take)?;
            left -= take as u64;
        }
        Ok(())
    }

    // Copies the given number of bytes from the old files into the new files.
    fn from_old(&mut self, old: &OldSet, mut pos: u64, mut left: u64) -> Result<(), KrDiffError> {
        while left > 0 {
            let take = left.min(STEP as u64) as usize;
            old.read(pos, &mut self.buf[..take])?;
            self.push(take)?;
            pos += take as u64;
            left -= take as u64;
        }
        Ok(())
    }

    // Writes the buffered bytes to the new files, reports them and checks for pause or cancel.
    fn push(&mut self, len: usize) -> Result<(), KrDiffError> {
        self.sink.write(&self.buf[..len])?;
        self.hooks.event(FileEvent::Written { delta: len as u64 });
        checkpoint(self.hooks)
    }
}

struct Current {
    writer: BufWriter<File>,
    left: u64,
    md5: Md5,
    fadler: Fadler,
}

struct Sink<'a> {
    declared: &'a [KrFile],
    checksums: &'a [u64],
    paths: &'a [PathBuf],
    created: &'a mut usize,
    index: usize,
    current: Option<Current>,
    done: Vec<Output>,
}

impl<'a> Sink<'a> {
    // Prepares to write the new files in order and creates the first one.
    fn new(
        declared: &'a [KrFile],
        checksums: &'a [u64],
        paths: &'a [PathBuf],
        created: &'a mut usize,
    ) -> Result<Self, KrDiffError> {
        let mut sink = Self { declared, checksums, paths, created, index: 0, current: None, done: Vec::new() };
        sink.advance()?;
        Ok(sink)
    }

    // Creates the next output file, closing empty ones straight away.
    fn advance(&mut self) -> Result<(), KrDiffError> {
        while self.current.is_none() && self.index < self.paths.len() {
            let path = &self.paths[self.index];
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(io_at(parent))?;
            }
            let file = File::create(path).map_err(io_at(path))?;
            *self.created = self.index + 1;
            self.current = Some(Current {
                writer: BufWriter::with_capacity(STEP, file),
                left: self.declared[self.index].size,
                md5: Md5::new(),
                fadler: Fadler::new(),
            });
            if self.declared[self.index].size == 0 {
                self.close()?;
            }
        }
        Ok(())
    }

    // Writes bytes across the new files in order, closing each as it fills and opening the next.
    fn write(&mut self, mut data: &[u8]) -> Result<(), KrDiffError> {
        let paths = self.paths;
        while !data.is_empty() {
            let path = paths.get(self.index).map(PathBuf::as_path).unwrap_or(Path::new(""));
            let current = self.current.as_mut().ok_or_else(|| corrupt("the patch writes past the new files"))?;
            let take = current.left.min(data.len() as u64) as usize;
            let (now, rest) = data.split_at(take);
            current.writer.write_all(now).map_err(io_at(path))?;
            current.md5.update(now);
            current.fadler.update(now);
            current.left -= take as u64;
            data = rest;
            if current.left == 0 {
                self.close()?;
                self.advance()?;
            }
        }
        Ok(())
    }

    // Flushes and syncs the current output and checks it against the patch's checksum.
    fn close(&mut self) -> Result<(), KrDiffError> {
        let Some(current) = self.current.take() else {
            return Ok(());
        };
        let index = self.index;
        let paths = self.paths;
        let path = &paths[index];
        let file = current.writer.into_inner().map_err(|e| KrDiffError::Io { path: path.clone(), error: e.into_error() })?;
        file.sync_data().map_err(io_at(path))?;
        drop(file);
        if self.checksums.get(index) != Some(&current.fadler.value()) {
            return Err(KrDiffError::Checksum { index, path: path.clone() });
        }
        self.done.push(Output { size: self.declared[index].size, md5: hex::encode(current.md5.finalize()) });
        self.index += 1;
        Ok(())
    }

    // Returns each new file's size and MD5, failing when the patch ended before every file was written.
    fn finish(self) -> Result<Vec<Output>, KrDiffError> {
        if self.current.is_some() || self.index < self.paths.len() {
            return Err(corrupt("the new files end early"));
        }
        Ok(self.done)
    }
}

// ------------ Fast Adler-64 ------------

struct Fadler {
    a: u32,
    b: u32,
}

impl Fadler {
    // Starts a fast Adler-64 checksum.
    fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    // Adds bytes to the fast Adler-64 checksum.
    fn update(&mut self, data: &[u8]) {
        let (mut a, mut b) = (self.a, self.b);
        for &byte in data {
            a = a.wrapping_add(FADLER64[byte as usize]);
            b = b.wrapping_add(a);
        }
        self.a = a;
        self.b = b;
    }

    // Returns the fast Adler-64 checksum as one number.
    fn value(&self) -> u64 {
        u64::from(self.a) | (u64::from(self.b) << 32)
    }
}

const FADLER64: [u32; 256] = [
    0xb5e6a199, 0xe9834671, 0x8c715a7f, 0x0914fc22, 0x62abb5af, 0x9d31fb39, 0x69f00344, 0xa3d3c035,
    0x64db3b1c, 0x399a5b72, 0x959bb01e, 0x0c036c4f, 0x344fbc39, 0x4dc75b77, 0x25be7198, 0x0ab026b3,
    0xbab2d5e6, 0xe6a1281e, 0x0eb13df7, 0x53346d23, 0x43437647, 0xb363ede9, 0x5783a9eb, 0xdea89be5,
    0x4a2e1c06, 0x7b58e553, 0xd3979639, 0xc1fafc95, 0xb5ec388c, 0xb0db4075, 0xc573fb3d, 0x4cde0617,
    0x4b86ee95, 0xd77edb52, 0x100140c5, 0x6527c8e8, 0x8b8e01cb, 0x3bb6faa9, 0x9f77583e, 0xd11925ac,
    0x8ae986f0, 0x59380e03, 0x3a9b560b, 0xad9eb601, 0x0f16648e, 0x36b3f894, 0xfe25d3b7, 0x14a50768,
    0xaaed25fd, 0x06cd0894, 0x667abac1, 0x5833a3c9, 0x92bfd5cf, 0xd9674e5e, 0x00b7f263, 0xa36fa10b,
    0x12338782, 0xcb11edb6, 0xca15bc13, 0xd10e177f, 0x4c60b16c, 0x762153c1, 0x059207f3, 0x6f8d3213,
    0xef298d69, 0xdba6f8b4, 0x15056856, 0x409f8150, 0x3b7609d6, 0xf15a0a04, 0x53b2fcc9, 0x8ad571be,
    0xa40dcc34, 0xe127ab04, 0xdd1a7d81, 0xfe33ae6b, 0x10e26f52, 0x45791ae1, 0x9208538c, 0xc5281840,
    0x444fee94, 0xa7b050a1, 0x0e053633, 0xaa159ddd, 0xc3c99a7b, 0x70e88e7a, 0x40f5c699, 0x5627f1ae,
    0x7c216685, 0x90550ccc, 0x5b565b88, 0x22ca3af3, 0x3f5c8372, 0x856d11ad, 0xd749378c, 0x70e5fc79,
    0x0ad88005, 0x5fbea93e, 0x9119cf5e, 0xb2108f9f, 0xd069b0e6, 0xd01b096b, 0x3bbbef86, 0x9d2e92ef,
    0x8b0b3b0b, 0xd853a1a8, 0x7773f1f2, 0x31450766, 0x96cefd47, 0x935a1c07, 0xb6f5245a, 0x4d75b877,
    0xc4e0ae38, 0xf291709d, 0x5d4a7395, 0xeaf6717b, 0x353013a2, 0x14ab729d, 0x20560099, 0x8d2f2776,
    0x7ce6ccb9, 0x4832d5cd, 0xd4519fa3, 0x0cac0dd3, 0x008ba27d, 0x0360ed98, 0x6fb2f7c0, 0x12f6b6ad,
    0x694823dd, 0x82441585, 0x2317f193, 0x09aa5ce1, 0x92dffce9, 0x4a06eddb, 0x80095313, 0x95613181,
    0x3a4b5d4b, 0x2dd5ab17, 0xb4ad20be, 0xd4297df4, 0x881cb3c5, 0x61036b5e, 0x0d271952, 0x5ca6be40,
    0x1c13ed9a, 0xd1a39288, 0x85d5c7ff, 0x76bd0c57, 0x900595da, 0x8ee9e2bc, 0xadeaeb12, 0x77b940bf,
    0x6589001c, 0x1e1a09de, 0x4c31dc7f, 0x3bd372be, 0x86af13eb, 0x37279e1b, 0x9329fcc0, 0xb9e4d0d0,
    0xd0d7f7b6, 0x00800dd5, 0xa9cd017f, 0xd9b49a97, 0xc6b9318c, 0x107a9974, 0x0e3d65c5, 0x1e030a54,
    0x71a2ae9a, 0x298db8ca, 0xdd7e2ea6, 0x7c7e43c4, 0x41d5b0d5, 0x5f35be61, 0xbc4a4198, 0x33b43e0c,
    0xa0e21f24, 0xd2cfb061, 0x60963539, 0x8c917984, 0xc86fc710, 0x08f07c80, 0x044d34fb, 0x1287cd98,
    0xbebea104, 0xa0aeab0b, 0xb775e218, 0xd75dc20e, 0xc79211cb, 0x88cab942, 0x19caa6e3, 0x69a032d1,
    0x3d9db18b, 0x3658c36c, 0x8deb277c, 0xaa2bd1e8, 0xa6ea28e4, 0xebd02f0c, 0x9de0ccd9, 0x0d6e8665,
    0xca028b95, 0x68189e89, 0x5b18e944, 0xf4c654ee, 0x03824598, 0x26d7a9ea, 0xbbb5de59, 0xc6b26613,
    0x88152a10, 0x5abd6d33, 0x8fb51b5c, 0x33a9fe83, 0x8b82720e, 0x4cc28094, 0x6687f674, 0x5442aac8,
    0x1369f26f, 0x99f94f7d, 0x49dd656e, 0xe3b5bb25, 0xe9d7524a, 0xceab6332, 0xa8d417d5, 0x5e730186,
    0x3ff82ff0, 0x38cda2e2, 0x9da9e9f2, 0xb1eb6f6f, 0xe2643584, 0xc3fe12ad, 0x6a6621ce, 0x18054b2e,
    0x880c75bb, 0x55c725b1, 0xd6e226a9, 0x04747a86, 0x3ba442af, 0xde31e4b6, 0x56b265b8, 0x90be6f06,
    0xd491b721, 0xe6004b58, 0x7e737445, 0xb1353152, 0x689bee09, 0xd9ae2437, 0x1e4160bc, 0x761828fc,
    0x9e290dc5, 0xdae6bc72, 0xb64afb06, 0x5198300d, 0x42d6d3f1, 0x08007323, 0x8cf682e4, 0xa1606c21,
];

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use crate::control::Control;
    use crate::fsx::md5_hex;
    use crate::testing::scratch_dir;

    use super::*;

    // ------------ Kuro Patch Tests ------------
    // A tiny krpdiff writer for synthetic cases, and the patches it writes applied, refused and cancelled.

    // ------------ Hooks ------------

    #[derive(Default)]
    struct Hooks {
        written: AtomicU64,
        events: AtomicU64,
        cancel_after: Option<u64>,
        cancelled: AtomicBool,
    }

    impl Control for Hooks {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::SeqCst)
        }
    }

    impl FileHooks for Hooks {
        fn event(&self, event: FileEvent) {
            if let FileEvent::Written { delta } = event {
                let total = self.written.fetch_add(delta, Ordering::SeqCst) + delta;
                self.events.fetch_add(1, Ordering::SeqCst);
                if self.cancel_after.is_some_and(|limit| total >= limit) {
                    self.cancelled.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    // ------------ Writing Patches ------------

    enum Piece {
        Old(u64, u64),
        Fresh(Vec<u8>),
    }

    struct Spec {
        old: Vec<(&'static str, Vec<u8>)>,
        new: Vec<(&'static str, u64)>,
        pieces: Vec<Piece>,
        wrap: bool,
        packed: bool,
        bad_checksum: Option<usize>,
    }

    fn pack(out: &mut Vec<u8>, value: u64, high: u8, tag_bits: u32) {
        let mut rest = Vec::new();
        let mut v = value;
        while v >> (7 - tag_bits) != 0 {
            rest.push((v & 0x7f) as u8);
            v >>= 7;
        }
        let high = if tag_bits == 0 { 0 } else { high << (8 - tag_bits) };
        let more = if rest.is_empty() { 0 } else { 1u8 << (7 - tag_bits) };
        out.push(high | v as u8 | more);
        for (i, group) in rest.iter().rev().enumerate() {
            out.push(group | if i + 1 < rest.len() { 0x80 } else { 0 });
        }
    }

    fn put(out: &mut Vec<u8>, value: u64) {
        pack(out, value, 0, 0);
    }

    fn compress(bytes: &[u8], packed: bool) -> (Vec<u8>, u64) {
        if !packed {
            return (bytes.to_vec(), 0);
        }
        let out = zstd::stream::encode_all(bytes, 3).unwrap();
        let len = out.len() as u64;
        (out, len)
    }

    fn fadler(bytes: &[u8]) -> u64 {
        let mut sum = Fadler::new();
        sum.update(bytes);
        sum.value()
    }

    fn path_list(files: &[&str]) -> (Vec<u8>, Vec<u64>, u64) {
        let mut names = vec![String::new()];
        let mut steps = Vec::new();
        let mut last: Option<u64> = None;
        for file in files {
            if let Some((dir, _)) = file.rsplit_once('/') {
                let dir = format!("{dir}/");
                if !names.contains(&dir) {
                    names.push(dir);
                }
            }
            names.push(file.to_string());
            let at = names.len() as u64 - 1;
            steps.push(match last {
                None => at,
                Some(prev) => at - prev - 1,
            });
            last = Some(at);
        }
        let mut bytes = Vec::new();
        for name in &names {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
        }
        (bytes, steps, names.len() as u64)
    }

    fn build(spec: &Spec) -> (Vec<u8>, Vec<Vec<u8>>) {
        let old_all: Vec<u8> = spec.old.iter().flat_map(|(_, bytes)| bytes.clone()).collect();
        let old_size = old_all.len() as u64;
        let mut new_all = Vec::new();
        let mut fresh = Vec::new();
        let mut covers = Vec::new();
        let mut gap = 0u64;
        let mut read_end = 0i64;
        for piece in &spec.pieces {
            match piece {
                Piece::Fresh(bytes) => {
                    new_all.extend_from_slice(bytes);
                    fresh.extend_from_slice(bytes);
                    gap += bytes.len() as u64;
                }
                Piece::Old(pos, len) => {
                    new_all.extend_from_slice(&old_all[*pos as usize..(*pos + *len) as usize]);
                    let mut delta = *pos as i64 - read_end;
                    if spec.wrap {
                        delta += if delta < 0 { old_size as i64 } else { -(old_size as i64) };
                    }
                    pack(&mut covers, delta.unsigned_abs(), u8::from(delta < 0), 1);
                    put(&mut covers, gap);
                    put(&mut covers, *len);
                    gap = 0;
                    read_end = (*pos + *len) as i64;
                }
            }
        }
        let new_size: u64 = spec.new.iter().map(|(_, size)| size).sum();
        assert_eq!(new_all.len() as u64, new_size);
        let mut new_files = Vec::new();
        let mut at = 0usize;
        for (_, size) in &spec.new {
            new_files.push(new_all[at..at + *size as usize].to_vec());
            at += *size as usize;
        }

        let old_names: Vec<&str> = spec.old.iter().map(|(name, _)| *name).collect();
        let new_names: Vec<&str> = spec.new.iter().map(|(name, _)| *name).collect();
        let (old_paths, old_steps, old_path_count) = path_list(&old_names);
        let (new_paths, new_steps, new_path_count) = path_list(&new_names);
        let mut head = Vec::new();
        head.extend_from_slice(&old_paths);
        head.extend_from_slice(&new_paths);
        old_steps.iter().for_each(|v| put(&mut head, *v));
        new_steps.iter().for_each(|v| put(&mut head, *v));
        spec.old.iter().for_each(|(_, bytes)| put(&mut head, bytes.len() as u64));
        spec.new.iter().for_each(|(_, size)| put(&mut head, *size));
        for (i, bytes) in new_files.iter().enumerate() {
            let sum = fadler(bytes);
            put(&mut head, if spec.bad_checksum == Some(i) { sum ^ 1 } else { sum });
        }

        let (head_stored, head_packed) = compress(&head, spec.packed);
        let mut out = b"HDIFF19&zstd&fadler64\0".to_vec();
        out.extend_from_slice(&[1, 1]);
        let fields = [
            old_path_count,
            old_paths.len() as u64,
            new_path_count,
            new_paths.len() as u64,
            spec.old.len() as u64,
            old_size,
            spec.new.len() as u64,
            new_size,
            0,
            0,
            0,
            0,
            0,
            0,
            head.len() as u64,
            head_packed,
            8,
        ];
        fields.iter().for_each(|v| put(&mut out, *v));
        out.extend_from_slice(&[0u8; 32]);
        out.extend_from_slice(&head_stored);

        let cover_count = spec.pieces.iter().filter(|p| matches!(p, Piece::Old(..))).count() as u64;
        let (cover_stored, cover_packed) = compress(&covers, spec.packed);
        let mut rle = Vec::new();
        pack(&mut rle, new_size.saturating_sub(1), 0, 2);
        let (data_stored, data_packed) = compress(&fresh, spec.packed);
        out.extend_from_slice(b"HDIFF13&zstd\0");
        let parts = [
            new_size,
            old_size,
            cover_count,
            covers.len() as u64,
            cover_packed,
            rle.len() as u64,
            0,
            0,
            0,
            fresh.len() as u64,
            data_packed,
        ];
        parts.iter().for_each(|v| put(&mut out, *v));
        out.extend_from_slice(&cover_stored);
        out.extend_from_slice(&rle);
        out.extend_from_slice(&data_stored);
        (out, new_files)
    }

    fn noise(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    fn sample_spec() -> Spec {
        Spec {
            old: vec![
                ("Client/Content/a.pak", noise(1, 5000)),
                ("Client/b.sig", noise(2, 700)),
                ("c.bin", noise(3, 1300)),
            ],
            new: vec![("Client/Content/a.pak", 4100), ("Client/b.sig", 0), ("Client/Saved/d.pak", 3200)],
            pieces: vec![
                Piece::Old(4200, 1500),
                Piece::Fresh(noise(9, 300)),
                Piece::Old(100, 2000),
                Piece::Old(6900, 100),
                Piece::Fresh(noise(10, 500)),
                Piece::Old(5500, 1200),
                Piece::Old(0, 1600),
                Piece::Fresh(noise(11, 100)),
            ],
            wrap: false,
            packed: true,
            bad_checksum: None,
        }
    }

    struct Case {
        dir: PathBuf,
        patch: PathBuf,
        bases: Vec<PathBuf>,
        outputs: Vec<PathBuf>,
        expected: Vec<Vec<u8>>,
    }

    fn setup(tag: &str, spec: &Spec) -> Case {
        let dir = scratch_dir(tag);
        let (bytes, expected) = build(spec);
        let patch = dir.join("group.krpdiff");
        std::fs::write(&patch, bytes).unwrap();
        let mut bases = Vec::new();
        for (name, bytes) in &spec.old {
            let path = dir.join("old").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            bases.push(path);
        }
        let outputs = spec.new.iter().map(|(name, _)| dir.join("new").join(format!("{name}.peebify-new"))).collect();
        Case { dir, patch, bases, outputs, expected }
    }

    fn assert_no_outputs(case: &Case) {
        for path in &case.outputs {
            assert!(!path.exists(), "{} was left behind", path.display());
        }
    }

    // ------------ Synthetic Patches ------------

    #[test]
    fn applies_a_multi_file_patch() {
        let spec = sample_spec();
        let case = setup("krdiff-multi", &spec);
        let info = inspect(&case.patch).unwrap();
        let old: Vec<_> = info.old.iter().map(|f| (f.path.as_str(), f.size)).collect();
        let new: Vec<_> = info.new.iter().map(|f| (f.path.as_str(), f.size)).collect();
        assert_eq!(old, vec![("Client/Content/a.pak", 5000), ("Client/b.sig", 700), ("c.bin", 1300)]);
        assert_eq!(new, vec![("Client/Content/a.pak", 4100), ("Client/b.sig", 0), ("Client/Saved/d.pak", 3200)]);
        assert!(info.new_dirs.contains(&"Client/Saved/".to_string()));
        assert_eq!((info.old_size, info.new_size, info.covers), (7000, 7300, 5));

        let hooks = Hooks::default();
        let applied = apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap();
        assert_eq!(applied.bytes, 7300);
        assert_eq!(hooks.written.load(Ordering::SeqCst), 7300);
        for ((path, want), got) in case.outputs.iter().zip(&case.expected).zip(&applied.outputs) {
            assert_eq!(&std::fs::read(path).unwrap(), want);
            assert_eq!(got.md5, md5_hex(want));
            assert_eq!(got.size, want.len() as u64);
        }
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn applies_stored_sections_and_wrapping_copies() {
        for (wrap, packed) in [(true, true), (true, false), (false, false)] {
            let spec = Spec { wrap, packed, ..sample_spec() };
            let case = setup("krdiff-wrap", &spec);
            let applied = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap();
            for (path, want) in case.outputs.iter().zip(&case.expected) {
                assert_eq!(&std::fs::read(path).unwrap(), want, "wrap {wrap} packed {packed}");
            }
            assert_eq!(applied.outputs.len(), 3);
            let _ = std::fs::remove_dir_all(&case.dir);
        }
    }

    #[test]
    fn refuses_a_base_of_the_wrong_size() {
        let case = setup("krdiff-base", &sample_spec());
        std::fs::write(&case.bases[1], noise(2, 701)).unwrap();
        let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::BaseSize { index: 1, expected: 700, actual: 701, .. }), "{err}");
        assert_no_outputs(&case);
        let err = apply(&case.patch, &case.bases[..2], &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::FileCount { side: "old", declared: 3, given: 2 }), "{err}");
        let mut outputs = case.outputs.clone();
        outputs[2] = case.bases[0].clone();
        let err = apply(&case.patch, &case.bases, &outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::OutputIsBase(_)), "{err}");
        assert_eq!(std::fs::read(&case.bases[0]).unwrap(), noise(1, 5000));
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn a_wrong_checksum_fails_and_cleans_up() {
        let spec = Spec { bad_checksum: Some(2), ..sample_spec() };
        let case = setup("krdiff-sum", &spec);
        let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::Checksum { index: 2, .. }), "{err}");
        assert_no_outputs(&case);
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn damaged_new_data_is_caught() {
        let spec = Spec { packed: false, ..sample_spec() };
        let case = setup("krdiff-flip", &spec);
        let mut bytes = std::fs::read(&case.patch).unwrap();
        let last = bytes.len() - 50;
        bytes[last] ^= 0x40;
        std::fs::write(&case.patch, bytes).unwrap();
        let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::Checksum { index: 2, .. }), "{err}");
        assert_no_outputs(&case);
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn a_truncated_patch_is_refused() {
        let case = setup("krdiff-cut", &sample_spec());
        let bytes = std::fs::read(&case.patch).unwrap();
        std::fs::write(&case.patch, &bytes[..bytes.len() - 20]).unwrap();
        let err = inspect(&case.patch).unwrap_err();
        assert!(matches!(err, KrDiffError::Corrupt(_)), "{err}");
        std::fs::write(&case.patch, &bytes[..40]).unwrap();
        assert!(matches!(inspect(&case.patch).unwrap_err(), KrDiffError::Corrupt(_)));
        let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::Corrupt(_)), "{err}");
        assert_no_outputs(&case);
        std::fs::write(&case.patch, b"PK\x03\x04 not a patch at all").unwrap();
        assert!(matches!(inspect(&case.patch).unwrap_err(), KrDiffError::BadMagic(_)));
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn cancelling_stops_and_cleans_up() {
        let old = noise(5, 3 << 20);
        let spec = Spec {
            old: vec![("big.pak", old)],
            new: vec![("big.pak", (3 << 20) + 1000), ("big.sig", 24)],
            pieces: vec![Piece::Old(0, 3 << 20), Piece::Fresh(noise(6, 1024))],
            wrap: false,
            packed: true,
            bad_checksum: None,
        };
        let case = setup("krdiff-cancel", &spec);
        let hooks = Hooks { cancel_after: Some(1 << 20), ..Hooks::default() };
        let err = apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap_err();
        assert!(matches!(err, KrDiffError::Cancelled), "{err}");
        assert_eq!(hooks.written.load(Ordering::SeqCst), 1 << 20);
        assert_no_outputs(&case);
        let hooks = Hooks::default();
        apply(&case.patch, &case.bases, &case.outputs, &hooks).unwrap();
        assert!(hooks.events.load(Ordering::SeqCst) >= 4);
        let _ = std::fs::remove_dir_all(&case.dir);
    }

    #[test]
    fn byte_level_diffs_are_unsupported() {
        let case = setup("krdiff-rle", &sample_spec());
        let mut bytes = std::fs::read(&case.patch).unwrap();
        let body = bytes.windows(13).position(|w| w == b"HDIFF13&zstd\0").unwrap();
        let mut fields = &bytes[body + 13..];
        let values: Vec<u64> = (0..11).map(|_| varint(&mut fields).unwrap()).collect();
        let rle_at = bytes.len() - fields.len() + values[4] as usize;
        bytes[rle_at] |= 0x80;
        std::fs::write(&case.patch, bytes).unwrap();
        let err = apply(&case.patch, &case.bases, &case.outputs, &Hooks::default()).unwrap_err();
        assert!(matches!(err, KrDiffError::Unsupported(_)), "{err}");
        assert_no_outputs(&case);
        let _ = std::fs::remove_dir_all(&case.dir);
    }
}
