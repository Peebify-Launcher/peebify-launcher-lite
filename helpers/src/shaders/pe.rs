// ------------ PE Reader ------------
// A small, read-only PE32+ reader: the D3D12SDKVersion and D3D12SDKPath data exports of a D3D12 Agility game, and
// where a loaded DLL's import table holds a function. Every offset is bounds-checked, so a malformed image is nothing.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const PE32_PLUS: u16 = 0x20B;
const EXPORT_DIRECTORY: usize = 112;
const EXPORT_DIRECTORY_LEN: usize = 40;
const IMPORT_DIRECTORY: usize = 120;
const IMAGE_SIZE: usize = 56;
const DOS_HEADER: usize = 0x40;
const NT_HEADERS: usize = 24;
const SECTION_LEN: usize = 40;
const DESCRIPTOR_LEN: usize = 20;
const BY_ORDINAL: u64 = 1 << 63;
const MAX_NAMES: u32 = u16::MAX as u32;
const TEXT_CAP: usize = 4 << 10;
const READ_CAP: u64 = 16 << 20;

// Reads a little-endian 16-bit number at an offset, or none past the end.
fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

// Reads a little-endian 32-bit number at an offset, or none past the end.
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

// Reads a little-endian 64-bit number at an offset, or none past the end.
fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_pointer: u32,
    raw_size: u32,
}

struct Layout {
    image_base: u64,
    export_rva: u32,
    sections: Vec<Section>,
}

// Reads a PE32+ image base, export directory and section table, or none without exports.
fn layout(nt: &[u8]) -> Option<Layout> {
    if nt.get(0..4)? != b"PE\0\0" {
        return None;
    }
    let sections = u16_at(nt, 6)? as usize;
    let optional = NT_HEADERS;
    let optional_size = u16_at(nt, 20)? as usize;
    if u16_at(nt, optional)? != PE32_PLUS {
        return None;
    }
    let image_base = u64_at(nt, optional + 24)?;
    let (export_rva, export_size) =
        (u32_at(nt, optional + EXPORT_DIRECTORY)?, u32_at(nt, optional + EXPORT_DIRECTORY + 4)?);
    if export_rva == 0 || export_size == 0 {
        return None;
    }
    let mut table = Vec::with_capacity(sections);
    let mut at = optional + optional_size;
    for _ in 0..sections {
        table.push(Section {
            virtual_address: u32_at(nt, at + 12)?,
            virtual_size: u32_at(nt, at + 8)?,
            raw_pointer: u32_at(nt, at + 20)?,
            raw_size: u32_at(nt, at + 16)?,
        });
        at += SECTION_LEN;
    }
    Some(Layout { image_base, export_rva, sections: table })
}

enum Image<'a> {
    Bytes(&'a [u8]),
    File(RefCell<File>),
}

pub struct Exports<'a> {
    image: Image<'a>,
    len: u64,
    budget: Cell<u64>,
    image_base: u64,
    sections: Vec<Section>,
    functions: u32,
    names: u32,
    address_of_functions: u32,
    address_of_names: u32,
    address_of_ordinals: u32,
}

impl<'a> Exports<'a> {
    // Opens the export table of an image held in memory, or none when it is not a PE32+ with exports.
    pub fn open(data: &'a [u8]) -> Option<Exports<'a>> {
        Exports::with(Image::Bytes(data), data.len() as u64, u64::MAX)
    }

    // Opens an executable's export table from disk, reading at most 16 MiB of it in all.
    pub fn read(path: &Path) -> Option<Exports<'static>> {
        Exports::read_within(path, READ_CAP)
    }

    // Opens an executable's export table from disk, reading no more bytes than the cap allows.
    fn read_within(path: &Path, cap: u64) -> Option<Exports<'static>> {
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        Exports::with(Image::File(RefCell::new(file)), len, cap)
    }

    // Reads the headers and export directory of an image, spending from its read budget.
    fn with(image: Image<'a>, len: u64, cap: u64) -> Option<Exports<'a>> {
        let mut exports = Exports {
            image,
            len,
            budget: Cell::new(cap),
            image_base: 0,
            sections: Vec::new(),
            functions: 0,
            names: 0,
            address_of_functions: 0,
            address_of_names: 0,
            address_of_ordinals: 0,
        };
        let pe = u32_at(&exports.upto(0, DOS_HEADER)?, 0x3C)? as u64;
        let head = exports.upto(pe, NT_HEADERS)?;
        let (sections, optional_size) = (u16_at(&head, 6)? as usize, u16_at(&head, 20)? as usize);
        let needed = (NT_HEADERS + optional_size + sections * SECTION_LEN).max(NT_HEADERS + EXPORT_DIRECTORY + 8);
        let layout = layout(&exports.upto(pe, needed)?)?;
        (exports.image_base, exports.sections) = (layout.image_base, layout.sections);
        let directory = exports.fetch(exports.offset(layout.export_rva)?, EXPORT_DIRECTORY_LEN)?;
        exports.functions = u32_at(&directory, 20)?;
        exports.names = u32_at(&directory, 24)?;
        exports.address_of_functions = u32_at(&directory, 28)?;
        exports.address_of_names = u32_at(&directory, 32)?;
        exports.address_of_ordinals = u32_at(&directory, 36)?;
        Some(exports)
    }

    // Turns an RVA into a file offset through the sections, or none when it has no bytes in the file.
    fn offset(&self, rva: u32) -> Option<u64> {
        for section in &self.sections {
            let span = section.virtual_size.max(section.raw_size);
            if rva >= section.virtual_address && (rva - section.virtual_address) < span {
                let within = rva - section.virtual_address;
                if within < section.raw_size {
                    let at = section.raw_pointer.checked_add(within)? as u64;
                    return (at < self.len).then_some(at);
                }
            }
        }
        None
    }

    // Reads up to a number of bytes at an offset, failing once the read budget would run out.
    fn upto(&self, at: u64, max: usize) -> Option<Vec<u8>> {
        let left = self.budget.get();
        let max = (max as u64).min(self.len.saturating_sub(at));
        if max > left {
            return None;
        }
        let mut bytes = Vec::new();
        match &self.image {
            Image::Bytes(data) => {
                let start = usize::try_from(at).ok()?;
                bytes.extend_from_slice(data.get(start..start.checked_add(max as usize)?)?);
            }
            Image::File(file) => {
                let mut file = file.borrow_mut();
                file.seek(SeekFrom::Start(at)).ok()?;
                Read::take(&mut *file, max).read_to_end(&mut bytes).ok()?;
            }
        }
        self.budget.set(left - bytes.len() as u64);
        Some(bytes)
    }

    // Reads exactly a number of bytes at an offset, or none when fewer are there.
    fn fetch(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        self.upto(at, len).filter(|bytes| bytes.len() == len)
    }

    // Reads one entry of an export table by its index and width.
    fn table(&self, base: u32, index: u32, width: u32) -> Option<Vec<u8>> {
        let at = self.offset(base.checked_add(index.checked_mul(width)?)?)?;
        self.fetch(at, width as usize)
    }

    // Tells whether the name at an RVA is the one wanted, or none when it runs off the end.
    fn named(&self, rva: u32, wanted: &[u8]) -> Option<bool> {
        let bytes = self.upto(self.offset(rva)?, wanted.len() + 1)?;
        match bytes.iter().position(|b| *b == 0) {
            Some(end) => Some(&bytes[..end] == wanted),
            None if bytes.len() > wanted.len() => Some(false),
            None => None,
        }
    }

    // Finds an export's RVA by name, refusing a table that claims an absurd number of names.
    fn function_rva(&self, wanted: &str) -> Option<u32> {
        if self.names > MAX_NAMES {
            return None;
        }
        for index in 0..self.names {
            let name_rva = u32_at(&self.table(self.address_of_names, index, 4)?, 0)?;
            if !self.named(name_rva, wanted.as_bytes())? {
                continue;
            }
            let ordinal = u16_at(&self.table(self.address_of_ordinals, index, 2)?, 0)? as u32;
            if ordinal >= self.functions {
                return None;
            }
            return u32_at(&self.table(self.address_of_functions, ordinal, 4)?, 0);
        }
        None
    }

    // Reads a 32-bit data export by name, such as D3D12SDKVersion.
    pub fn u32(&self, name: &str) -> Option<u32> {
        u32_at(&self.fetch(self.offset(self.function_rva(name)?)?, 4)?, 0)
    }

    // Reads a data export that points to text, such as D3D12SDKPath, or none when empty.
    pub fn string(&self, name: &str) -> Option<String> {
        let pointer = u64_at(&self.fetch(self.offset(self.function_rva(name)?)?, 8)?, 0)?;
        let rva = u32::try_from(pointer.checked_sub(self.image_base)?).ok()?;
        let mut bytes = self.upto(self.offset(rva)?, TEXT_CAP)?;
        bytes.truncate(bytes.iter().position(|b| *b == 0)?);
        (!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned())
    }
}

// ------------ Import Slots ------------
// In an image as the loader mapped it, where RVAs are offsets: its size from the headers, and the offset of the import
// address table slot that holds a function imported by name, read from the import descriptors.

// Finds where a mapped image's PE32+ optional header starts.
fn optional_header(image: &[u8]) -> Option<usize> {
    let pe = u32_at(image, 0x3C)? as usize;
    if image.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    (u16_at(image, pe + 24)? == PE32_PLUS).then_some(pe + 24)
}

// Reads a mapped image's size from its headers.
pub fn image_len(headers: &[u8]) -> Option<usize> {
    Some(u32_at(headers, optional_header(headers)? + IMAGE_SIZE)? as usize)
}

// Gives the zero-ended text at an offset, or none when it has no end.
fn text(image: &[u8], at: usize) -> Option<&[u8]> {
    let tail = image.get(at..)?;
    Some(&tail[..tail.iter().position(|b| *b == 0)?])
}

// Finds the offset of the import address table slot for a function imported by name.
pub fn import_slot(image: &[u8], function: &str) -> Option<usize> {
    let optional = optional_header(image)?;
    let start = u32_at(image, optional + IMPORT_DIRECTORY)? as usize;
    let end = start.checked_add(u32_at(image, optional + IMPORT_DIRECTORY + 4)? as usize)?;
    let mut at = start;
    while start > 0 && at + DESCRIPTOR_LEN <= end && u32_at(image, at + 12)? != 0 {
        let (names, slots) = (u32_at(image, at)? as usize, u32_at(image, at + 16)? as usize);
        for index in (0..).take_while(|_| names != 0) {
            let thunk = u64_at(image, names.checked_add(index * 8)?)?;
            if thunk == 0 {
                break;
            }
            if thunk & BY_ORDINAL == 0 && text(image, (thunk as u32 as usize).checked_add(2)?)? == function.as_bytes() {
                let slot = slots.checked_add(index * 8)?;
                return (slot + 8 <= image.len()).then_some(slot);
            }
        }
        at += DESCRIPTOR_LEN;
    }
    None
}

// ------------ PE Reader Tests ------------
// Exports read from bytes and from a file, junk and cut-short images, sections past the end or overlapping, the
// caps, and absurd or out-of-bounds tables.
#[cfg(test)]
mod tests {
    use super::*;

    const SECTION_RVA: u32 = 0x1000;
    const SECTION_RAW: u32 = 0x400;
    const IMAGE_BASE: u64 = 0x1_4000_0000;
    const MEM_EXECUTE: u32 = 0x2000_0000;
    const HEADERS_SIZE: usize = 60;

    struct Builder {
        start: u32,
        blob: Vec<u8>,
        names: Vec<(String, u32)>,
    }

    impl Builder {
        fn new() -> Builder {
            Builder::at(0)
        }

        fn at(start: u32) -> Builder {
            Builder { start, blob: Vec::new(), names: Vec::new() }
        }

        fn rva(&self) -> u32 {
            SECTION_RVA + self.start + self.blob.len() as u32
        }

        fn put(&mut self, bytes: &[u8]) -> u32 {
            let rva = self.rva();
            self.blob.extend_from_slice(bytes);
            rva
        }

        fn export_u32(&mut self, name: &str, value: u32) {
            let rva = self.put(&value.to_le_bytes());
            self.names.push((name.into(), rva));
        }

        fn export_string(&mut self, name: &str, text: &str) {
            let mut bytes = text.as_bytes().to_vec();
            bytes.push(0);
            let string_rva = self.put(&bytes);
            let pointer = IMAGE_BASE + string_rva as u64;
            let rva = self.put(&pointer.to_le_bytes());
            self.names.push((name.into(), rva));
        }

        fn parts(mut self) -> (Vec<u8>, Vec<u8>) {
            self.names.sort_by(|a, b| a.0.cmp(&b.0));
            let entries: Vec<(String, u32)> = self.names.clone();
            let count = entries.len() as u32;
            let mut name_rvas = Vec::new();
            for (name, _) in &entries {
                let mut bytes = name.as_bytes().to_vec();
                bytes.push(0);
                name_rvas.push(self.put(&bytes));
            }
            let functions_rva = self.rva();
            for (_, rva) in &entries {
                self.blob.extend_from_slice(&rva.to_le_bytes());
            }
            let names_rva = self.rva();
            for rva in &name_rvas {
                self.blob.extend_from_slice(&rva.to_le_bytes());
            }
            let ordinals_rva = self.rva();
            for ordinal in 0..count as u16 {
                self.blob.extend_from_slice(&ordinal.to_le_bytes());
            }
            let directory_rva = self.rva();
            let mut directory = vec![0u8; 40];
            directory[16..20].copy_from_slice(&1u32.to_le_bytes());
            directory[20..24].copy_from_slice(&count.to_le_bytes());
            directory[24..28].copy_from_slice(&count.to_le_bytes());
            directory[28..32].copy_from_slice(&functions_rva.to_le_bytes());
            directory[32..36].copy_from_slice(&names_rva.to_le_bytes());
            directory[36..40].copy_from_slice(&ordinals_rva.to_le_bytes());
            self.blob.extend_from_slice(&directory);

            let pe = 0x80usize;
            let optional_size = 240usize;
            let sections_at = pe + 24 + optional_size;
            let size = self.start + self.blob.len() as u32;
            let mut data = vec![0u8; SECTION_RAW as usize];
            data[0x3C..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
            data[pe..pe + 4].copy_from_slice(b"PE\0\0");
            data[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
            data[pe + 20..pe + 22].copy_from_slice(&(optional_size as u16).to_le_bytes());
            let optional = pe + 24;
            data[optional..optional + 2].copy_from_slice(&PE32_PLUS.to_le_bytes());
            data[optional + 24..optional + 32].copy_from_slice(&IMAGE_BASE.to_le_bytes());
            data[optional + HEADERS_SIZE..optional + HEADERS_SIZE + 4].copy_from_slice(&SECTION_RAW.to_le_bytes());
            data[optional + EXPORT_DIRECTORY..optional + EXPORT_DIRECTORY + 4]
                .copy_from_slice(&directory_rva.to_le_bytes());
            data[optional + EXPORT_DIRECTORY + 4..optional + EXPORT_DIRECTORY + 8]
                .copy_from_slice(&(self.blob.len() as u32).to_le_bytes());
            data[sections_at + 8..sections_at + 12].copy_from_slice(&size.to_le_bytes());
            data[sections_at + 12..sections_at + 16].copy_from_slice(&SECTION_RVA.to_le_bytes());
            data[sections_at + 16..sections_at + 20].copy_from_slice(&size.to_le_bytes());
            data[sections_at + 20..sections_at + 24].copy_from_slice(&SECTION_RAW.to_le_bytes());
            (data, self.blob)
        }

        fn build(self) -> Vec<u8> {
            let start = self.start as usize;
            let (mut data, blob) = self.parts();
            data.resize(data.len() + start, 0);
            data.extend(blob);
            data
        }
    }

    #[test]
    fn a_u32_export_and_a_pointer_export_both_read() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        builder.export_u32("Another", 7);
        let data = builder.build();
        let exports = Exports::open(&data).unwrap();
        assert_eq!(exports.u32("D3D12SDKVersion"), Some(616));
        assert_eq!(exports.string("D3D12SDKPath").as_deref(), Some(".\\D3D12\\"));
        assert_eq!(exports.u32("Another"), Some(7));
        assert_eq!(exports.u32("Missing"), None);
        assert_eq!(exports.string("D3D12SDKVersion"), None, "a u32 export read as a pointer stays inside the image");
    }

    #[test]
    fn junk_and_a_non_pe32_plus_file_read_as_nothing() {
        assert!(Exports::open(b"").is_none());
        assert!(Exports::open(&[0u8; 64]).is_none());
        let empty = Builder::new().build();
        let exports = Exports::open(&empty).unwrap();
        assert_eq!(exports.u32("D3D12SDKVersion"), None, "an empty export table names nothing");
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 1);
        let mut data = builder.build();
        let pe = u32_at(&data, 0x3C).unwrap() as usize;
        data[pe + 25] = 0x01;
        assert!(Exports::open(&data).is_none(), "a 32-bit optional header is refused");
    }

    #[test]
    fn a_section_that_runs_past_the_end_of_a_cut_short_file_reads_as_nothing() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        let mut data = builder.build();
        let sections_at = 0x80 + 24 + 240;
        let file = |rva: u32| (SECTION_RAW + rva - SECTION_RVA) as usize;
        let (names, path) = {
            let exports = Exports::open(&data).unwrap();
            (file(exports.address_of_names), file(exports.function_rva("D3D12SDKPath").unwrap()))
        };
        data[sections_at + 8..sections_at + 12].copy_from_slice(&0x10000u32.to_le_bytes());
        data[sections_at + 16..sections_at + 20].copy_from_slice(&0x10000u32.to_le_bytes());
        let beyond = SECTION_RVA + 0x8000;
        data[path..path + 8].copy_from_slice(&(IMAGE_BASE + beyond as u64).to_le_bytes());
        let exports = Exports::open(&data).unwrap();
        assert_eq!(exports.string("D3D12SDKPath"), None, "a path pointer into the missing tail");
        let mut cut = data.clone();
        cut[names..names + 4].copy_from_slice(&beyond.to_le_bytes());
        assert_eq!(Exports::open(&cut).unwrap().u32("D3D12SDKVersion"), None, "a name in the missing tail");
        data[sections_at + 20..sections_at + 24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Exports::open(&data).is_none(), "raw data that starts past the end of the file");
    }

    fn answers(exports: Option<Exports>) -> Option<[Option<String>; 4]> {
        let exports = exports?;
        Some([
            exports.u32("D3D12SDKVersion").map(|v| v.to_string()),
            exports.string("D3D12SDKPath"),
            exports.u32("Another").map(|v| v.to_string()),
            exports.u32("Missing").map(|v| v.to_string()),
        ])
    }

    #[test]
    fn reading_a_file_gives_the_same_exports_as_opening_its_bytes() {
        let dir = std::env::temp_dir().join(format!("peebify-pe-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut full = Builder::new();
        full.export_u32("D3D12SDKVersion", 616);
        full.export_string("D3D12SDKPath", ".\\D3D12\\");
        full.export_u32("Another", 7);
        let full = full.build();
        let mut narrow = full.clone();
        let pe = u32_at(&narrow, 0x3C).unwrap() as usize;
        narrow[pe + 25] = 0x01;
        let blobs = [full, Builder::new().build(), narrow, vec![0u8; 64], Vec::new()];
        for (index, data) in blobs.iter().enumerate() {
            let path = dir.join(format!("{index}.exe"));
            std::fs::write(&path, data).unwrap();
            assert_eq!(answers(Exports::read(&path)), answers(Exports::open(data)), "blob {index}");
        }
        assert!(answers(Exports::read(&dir.join("0.exe"))).unwrap()[0].is_some());
        assert!(Exports::read(&dir.join("missing.exe")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_code_section_past_the_end_of_the_file_still_leaves_the_exports_readable() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        let mut data = builder.build();
        let pe = u32_at(&data, 0x3C).unwrap() as usize;
        data[pe + 6..pe + 8].copy_from_slice(&2u16.to_le_bytes());
        let code = pe + 24 + 240 + SECTION_LEN;
        data[code + 8..code + 12].copy_from_slice(&0x4000_0000u32.to_le_bytes());
        data[code + 12..code + 16].copy_from_slice(&0x10_0000u32.to_le_bytes());
        data[code + 16..code + 20].copy_from_slice(&0x4000_0000u32.to_le_bytes());
        data[code + 20..code + 24].copy_from_slice(&0x7000_0000u32.to_le_bytes());
        data[code + 36..code + 40].copy_from_slice(&(MEM_EXECUTE | 0x20).to_le_bytes());
        let dir = std::env::temp_dir().join(format!("peebify-pe-code-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("game.exe");
        std::fs::write(&path, &data).unwrap();
        let exports = Exports::read(&path).unwrap();
        assert_eq!(exports.u32("D3D12SDKVersion"), Some(616));
        assert_eq!(exports.string("D3D12SDKPath").as_deref(), Some(".\\D3D12\\"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn written(name: &str, data: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-pe-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("game.exe");
        std::fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn exports_in_an_executable_section_read_the_same_as_opening_the_whole_file() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        builder.export_u32("Another", 7);
        let mut data = builder.build();
        let sections_at = 0x80 + 24 + 240;
        data[sections_at + 36..sections_at + 40].copy_from_slice(&(MEM_EXECUTE | 0x4000_0000).to_le_bytes());
        let path = written("rwx", &data);
        assert_eq!(answers(Exports::read(&path)), answers(Exports::open(&data)));
        assert_eq!(Exports::read(&path).unwrap().u32("D3D12SDKVersion"), Some(616), "a packer's merged RWX section");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_export_value_in_another_executable_section_is_read_from_there() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        let mut data = builder.build();
        let pe = u32_at(&data, 0x3C).unwrap() as usize;
        let slot = {
            let exports = Exports::open(&data).unwrap();
            (SECTION_RAW + exports.address_of_functions - SECTION_RVA) as usize
        };
        let value_rva = 0x10_0000u32;
        data[slot..slot + 4].copy_from_slice(&value_rva.to_le_bytes());
        data[pe + 6..pe + 8].copy_from_slice(&2u16.to_le_bytes());
        let code = pe + 24 + 240 + SECTION_LEN;
        let raw = data.len() as u32;
        data[code + 8..code + 12].copy_from_slice(&4u32.to_le_bytes());
        data[code + 12..code + 16].copy_from_slice(&value_rva.to_le_bytes());
        data[code + 16..code + 20].copy_from_slice(&4u32.to_le_bytes());
        data[code + 20..code + 24].copy_from_slice(&raw.to_le_bytes());
        data[code + 36..code + 40].copy_from_slice(&(MEM_EXECUTE | 0x20).to_le_bytes());
        data.extend(777u32.to_le_bytes());
        let path = written("split", &data);
        assert_eq!(Exports::open(&data).unwrap().u32("D3D12SDKVersion"), Some(777));
        assert_eq!(Exports::read(&path).unwrap().u32("D3D12SDKVersion"), Some(777));
        assert_eq!(answers(Exports::read(&path)), answers(Exports::open(&data)));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn overlapping_sections_read_only_what_a_lookup_needs_and_stop_at_the_cap() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        let mut data = builder.build();
        let pe = u32_at(&data, 0x3C).unwrap() as usize;
        let sections_at = pe + 24 + 240;
        let first: [u8; SECTION_LEN] = data[sections_at..sections_at + SECTION_LEN].try_into().unwrap();
        let count = 8;
        data[pe + 6..pe + 8].copy_from_slice(&(count as u16).to_le_bytes());
        for k in 1..count {
            let at = sections_at + k * SECTION_LEN;
            data[at..at + SECTION_LEN].copy_from_slice(&first);
            data[at + 12..at + 16].copy_from_slice(&(0x10_0000 * k as u32).to_le_bytes());
        }
        let path = written("overlap", &data);
        let exports = Exports::read(&path).unwrap();
        let opened = READ_CAP - exports.budget.get();
        assert_eq!(
            opened,
            0x40 + 24 + (24 + 240 + 8 * 40) as u64 + 40,
            "the DOS header, the NT headers, the directory"
        );
        assert_eq!(exports.u32("D3D12SDKVersion"), Some(616));
        let spent = READ_CAP - opened - exports.budget.get();
        assert_eq!(spent, 4 + 16 + 2 + 4 + 4, "one entry of each table, the name and the value");
        assert_eq!(answers(Exports::read(&path)), answers(Exports::open(&data)));
        assert!(Exports::read_within(&path, opened - 1).is_none(), "too little for the directory");
        let tight = Exports::read_within(&path, opened + 4).unwrap();
        assert_eq!(tight.u32("D3D12SDKVersion"), None, "a spent cap reads nothing more");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn exports_far_into_a_section_larger_than_any_cap_resolve_through_read() {
        let start = 80 << 20;
        let mut builder = Builder::at(start);
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        let (mut headers, blob) = builder.parts();
        let sections_at = 0x80 + 24 + 240;
        headers[sections_at + 8..sections_at + 12].copy_from_slice(&0x2000_0000u32.to_le_bytes());
        headers[sections_at + 16..sections_at + 20].copy_from_slice(&0x2000_0000u32.to_le_bytes());
        let path = written("huge", &headers);
        let mut file = File::options().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start((SECTION_RAW + start) as u64)).unwrap();
        std::io::Write::write_all(&mut file, &blob).unwrap();
        drop(file);
        let exports = Exports::read(&path).unwrap();
        assert_eq!(exports.u32("D3D12SDKVersion"), Some(616));
        assert_eq!(exports.string("D3D12SDKPath").as_deref(), Some(".\\D3D12\\"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_directory_that_claims_an_absurd_number_of_names_is_refused() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        let mut data = builder.build();
        let directory = {
            let exports = Exports::open(&data).unwrap();
            (SECTION_RAW + exports.address_of_names - SECTION_RVA) as usize + 4 + 2
        };
        data[directory + 24..directory + 28].copy_from_slice(&u32::MAX.to_le_bytes());
        let path = written("names", &data);
        assert_eq!(Exports::read(&path).and_then(|exports| exports.u32("D3D12SDKVersion")), None);
        assert_eq!(Exports::open(&data).and_then(|exports| exports.u32("D3D12SDKVersion")), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_table_that_points_past_the_end_of_the_file_is_not_found() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        let mut data = builder.build();
        let sections_at = 0x80 + 24 + 240;
        data[sections_at + 8..sections_at + 12].copy_from_slice(&0x10_0000u32.to_le_bytes());
        data[sections_at + 16..sections_at + 20].copy_from_slice(&0x10_0000u32.to_le_bytes());
        let directory = {
            let exports = Exports::open(&data).unwrap();
            (SECTION_RAW + exports.address_of_names - SECTION_RVA) as usize + 4 + 2
        };
        for field in [28, 32, 36] {
            let mut cut = data.clone();
            cut[directory + field..directory + field + 4].copy_from_slice(&(SECTION_RVA + 0x8_0000).to_le_bytes());
            let path = written(&format!("past-{field}"), &cut);
            assert_eq!(Exports::read(&path).and_then(|exports| exports.u32("D3D12SDKVersion")), None, "field {field}");
            assert_eq!(Exports::open(&cut).and_then(|exports| exports.u32("D3D12SDKVersion")), None, "field {field}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    fn full_exports(start: u32) -> Vec<u8> {
        let mut builder = Builder::at(start);
        builder.export_u32("D3D12SDKVersion", 616);
        builder.export_string("D3D12SDKPath", ".\\D3D12\\");
        builder.export_u32("Another", 7);
        builder.build()
    }

    fn same_through_read(name: &str, data: &[u8]) -> Exports<'static> {
        let path = written(name, data);
        let opened = answers(Exports::open(data));
        assert_eq!(opened.as_ref().map(|a| a[0].clone()), Some(Some("616".to_string())), "{name}: open finds it");
        let exports = Exports::read(&path).unwrap_or_else(|| panic!("{name}: read finds nothing"));
        assert_eq!(answers(Exports::read(&path)), opened, "{name}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        exports
    }

    #[test]
    fn a_hundred_sections_with_the_exports_in_the_last_read_as_open_does() {
        let mut data = full_exports(0x2000);
        let pe = u32_at(&data, 0x3C).unwrap() as usize;
        let sections_at = pe + 24 + 240;
        let real: [u8; SECTION_LEN] = data[sections_at..sections_at + SECTION_LEN].try_into().unwrap();
        data[pe + 6..pe + 8].copy_from_slice(&100u16.to_le_bytes());
        for k in 0..99 {
            let at = sections_at + k * SECTION_LEN;
            data[at..at + SECTION_LEN].fill(0);
            data[at + 8..at + 12].copy_from_slice(&0x10u32.to_le_bytes());
            data[at + 12..at + 16].copy_from_slice(&(0x100_0000 + k as u32 * 0x1000).to_le_bytes());
        }
        let last = sections_at + 99 * SECTION_LEN;
        data[last..last + SECTION_LEN].copy_from_slice(&real);
        assert!(last + SECTION_LEN > 4096, "the table ends past a 4 KiB window and past SizeOfHeaders");
        same_through_read("hundred", &data);
    }

    #[test]
    fn headers_far_into_the_file_are_found_without_reading_up_to_them() {
        let far = 0x10_0000;
        let mut data = full_exports(0x20_0000);
        let headers = 24 + 240 + SECTION_LEN;
        let moved = data[0x80..0x80 + headers].to_vec();
        data[0x80..0x80 + headers].fill(0);
        data[far..far + headers].copy_from_slice(&moved);
        data[0x3C..0x40].copy_from_slice(&(far as u32).to_le_bytes());
        let exports = same_through_read("far", &data);
        let spent = READ_CAP - exports.budget.get();
        assert!(spent < 4096, "the DOS header, the NT headers and the lookups only: {spent} bytes");
    }

    #[test]
    fn a_size_of_headers_of_zero_still_reads_as_open_does() {
        let mut data = full_exports(0);
        let optional = 0x80 + 24;
        data[optional + HEADERS_SIZE..optional + HEADERS_SIZE + 4].fill(0);
        same_through_read("no-size", &data);
    }

    #[test]
    fn a_name_or_a_table_entry_that_runs_off_the_end_of_the_file_is_not_found() {
        let mut builder = Builder::new();
        builder.export_u32("D3D12SDKVersion", 616);
        let mut data = builder.build();
        let sections_at = 0x80 + 24 + 240;
        data.extend(b"D3D");
        let size = (data.len() - SECTION_RAW as usize) as u32;
        data[sections_at + 8..sections_at + 12].copy_from_slice(&size.to_le_bytes());
        data[sections_at + 16..sections_at + 20].copy_from_slice(&size.to_le_bytes());
        let file = |rva: u32| (SECTION_RAW + rva - SECTION_RVA) as usize;
        let (names, directory) = {
            let exports = Exports::open(&data).unwrap();
            (file(exports.address_of_names), file(exports.address_of_names) + 4 + 2)
        };
        let tail = SECTION_RVA + size - 3;
        let mut cut_name = data.clone();
        cut_name[names..names + 4].copy_from_slice(&tail.to_le_bytes());
        let mut cut_table = data.clone();
        cut_table[directory + 36..directory + 40].copy_from_slice(&(SECTION_RVA + size - 1).to_le_bytes());
        for (name, image) in [("cut-name", &cut_name), ("cut-table", &cut_table)] {
            let path = written(name, image);
            let exports = Exports::read(&path).unwrap();
            assert!(exports.offset(tail).is_some(), "{name}: it starts inside the file");
            assert_eq!(exports.u32("D3D12SDKVersion"), None, "{name}");
            assert_eq!(Exports::open(image).unwrap().u32("D3D12SDKVersion"), None, "{name}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
        let path = written("whole", &data);
        assert_eq!(Exports::read(&path).unwrap().u32("D3D12SDKVersion"), Some(616), "untouched, it reads");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    fn mapped_image(names: &[&str]) -> Vec<u8> {
        let mut image = vec![0u8; 0x1000];
        image[..2].copy_from_slice(b"MZ");
        image[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        image[0x40..0x44].copy_from_slice(b"PE\0\0");
        let optional = 0x58;
        image[optional..optional + 2].copy_from_slice(&PE32_PLUS.to_le_bytes());
        image[optional + IMAGE_SIZE..optional + IMAGE_SIZE + 4].copy_from_slice(&0x1000u32.to_le_bytes());
        image[optional + IMPORT_DIRECTORY..optional + IMPORT_DIRECTORY + 8]
            .copy_from_slice(&[0x200u32.to_le_bytes(), 60u32.to_le_bytes()].concat());
        let descriptor = |image: &mut Vec<u8>, at: usize, names: u32, dll: u32, slots: u32| {
            image[at..at + 4].copy_from_slice(&names.to_le_bytes());
            image[at + 12..at + 16].copy_from_slice(&dll.to_le_bytes());
            image[at + 16..at + 20].copy_from_slice(&slots.to_le_bytes());
        };
        descriptor(&mut image, 0x200, 0, 0x700, 0x400);
        descriptor(&mut image, 0x214, 0x300, 0x700, 0x500);
        image[0x700..0x70D].copy_from_slice(b"kernel32.dll\0");
        let mut thunks = vec![BY_ORDINAL | 7];
        let mut name_at = 0x800;
        for name in names {
            thunks.push(name_at as u64);
            image[name_at + 2..name_at + 2 + name.len()].copy_from_slice(name.as_bytes());
            name_at += 2 + name.len() + 1;
        }
        for (index, thunk) in thunks.iter().enumerate() {
            image[0x300 + index * 8..0x308 + index * 8].copy_from_slice(&thunk.to_le_bytes());
        }
        image
    }

    #[test]
    fn a_function_imported_by_name_is_found_in_the_import_address_table() {
        let image = mapped_image(&["CloseHandle", "FlushFileBuffers"]);
        assert_eq!(image_len(&image[..0x200]), Some(0x1000));
        assert_eq!(import_slot(&image, "FlushFileBuffers"), Some(0x500 + 2 * 8), "after an ordinal and another name");
        assert_eq!(import_slot(&image, "CloseHandle"), Some(0x508));
        assert_eq!(import_slot(&image, "FlushFileBuffersEx"), None);
        assert_eq!(import_slot(&mapped_image(&["CloseHandle"]), "FlushFileBuffers"), None, "not imported");
        assert_eq!(import_slot(&image[..0x600], "FlushFileBuffers"), None, "names past the end of a cut-short image");
        assert_eq!(import_slot(&[0u8; 64], "FlushFileBuffers"), None);
    }
}
