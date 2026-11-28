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

#[cfg(test)]
mod tests;
