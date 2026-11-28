// ------------ Zip Index Parsing ------------
// Reads the zip central directory (including zip64) to list every file in the packs, with its size and checksum.

use std::io::{self, Read, Seek, SeekFrom};

#[derive(Debug, Clone)]
pub(super) struct CdEntry {
    pub(super) path: String,
    pub(super) size: u64,
    pub(super) csize: u64,
    pub(super) crc32: u32,
    pub(super) method: u16,
    pub(super) flags: u16,
    pub(super) header_start: u64,
}

pub(super) const EOCD_SIG: u32 = 0x0605_4b50;
pub(super) const EOCD64_LOCATOR_SIG: u32 = 0x0706_4b50;
pub(super) const EOCD64_SIG: u32 = 0x0606_4b50;
pub(super) const CD_ENTRY_SIG: u32 = 0x0201_4b50;
pub(super) const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;

const MAX_CENTRAL_DIRECTORY: u64 = 256 * 1024 * 1024;

pub(super) const METHOD_STORED: u16 = 0;
pub(super) const METHOD_DEFLATE: u16 = 8;
pub(super) const METHOD_DEFLATE64: u16 = 9;

// Reads a little-endian 16-bit number, or nothing when the buffer is too short.
pub(super) fn rd_u16(buf: &[u8], off: usize) -> Option<u64> {
    Some(u16::from_le_bytes(buf.get(off..off + 2)?.try_into().ok()?) as u64)
}
// Reads a little-endian 32-bit number, or nothing when the buffer is too short.
pub(super) fn rd_u32(buf: &[u8], off: usize) -> Option<u64> {
    Some(u32::from_le_bytes(buf.get(off..off + 4)?.try_into().ok()?) as u64)
}
// Reads a little-endian 64-bit number, or nothing when the buffer is too short.
fn rd_u64(buf: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(buf.get(off..off + 8)?.try_into().ok()?))
}

// Lists every file in a zip from its central directory, zip64 included, refusing a damaged index.
pub(super) fn read_central_directory<R: Read + Seek>(reader: &mut R) -> Result<Vec<CdEntry>, String> {
    let err = |what: &str| format!("central directory parse failed: {what}");
    let total = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| err(&format!("seek to end: {e}")))?;

    let window = total.min(22 + 65_535);
    reader
        .seek(SeekFrom::Start(total - window))
        .map_err(|e| err(&format!("seek to tail: {e}")))?;
    let mut tail = vec![0u8; window as usize];
    reader
        .read_exact(&mut tail)
        .map_err(|e| err(&format!("read tail: {e}")))?;

    let mut eocd = None;
    for i in (0..tail.len().saturating_sub(21)).rev() {
        if rd_u32(&tail, i) != Some(EOCD_SIG as u64) {
            continue;
        }
        let comment_len = rd_u16(&tail, i + 20).unwrap_or(0) as usize;
        if i + 22 + comment_len == tail.len() {
            eocd = Some(i);
            break;
        }
        eocd.get_or_insert(i);
    }
    let eocd = eocd.ok_or_else(|| err("no end-of-central-directory signature"))?;

    let mut cd_count = rd_u16(&tail, eocd + 10).ok_or_else(|| err("truncated EOCD"))?;
    let mut cd_size = rd_u32(&tail, eocd + 12).ok_or_else(|| err("truncated EOCD"))?;
    let mut cd_offset = rd_u32(&tail, eocd + 16).ok_or_else(|| err("truncated EOCD"))?;

    if cd_count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        let loc = eocd
            .checked_sub(20)
            .ok_or_else(|| err("zip64 locator out of range"))?;
        if rd_u32(&tail, loc) != Some(EOCD64_LOCATOR_SIG as u64) {
            return Err(err("zip64 locator signature missing"));
        }
        let eocd64_pos = rd_u64(&tail, loc + 8).ok_or_else(|| err("truncated zip64 locator"))?;
        reader
            .seek(SeekFrom::Start(eocd64_pos))
            .map_err(|e| err(&format!("seek to zip64 EOCD: {e}")))?;
        let mut rec = [0u8; 56];
        reader
            .read_exact(&mut rec)
            .map_err(|e| err(&format!("read zip64 EOCD: {e}")))?;
        if rd_u32(&rec, 0) != Some(EOCD64_SIG as u64) {
            return Err(err("bad zip64 EOCD signature"));
        }
        cd_count = rd_u64(&rec, 32).ok_or_else(|| err("truncated zip64 EOCD"))?;
        cd_size = rd_u64(&rec, 40).ok_or_else(|| err("truncated zip64 EOCD"))?;
        cd_offset = rd_u64(&rec, 48).ok_or_else(|| err("truncated zip64 EOCD"))?;
    }

    if cd_size > MAX_CENTRAL_DIRECTORY {
        return Err(err(&format!(
            "central directory declares {cd_size} bytes, over the {MAX_CENTRAL_DIRECTORY}-byte limit"
        )));
    }
    if cd_offset.checked_add(cd_size).map(|end| end > total) != Some(false) {
        return Err(err("central directory extends past the archive"));
    }
    reader
        .seek(SeekFrom::Start(cd_offset))
        .map_err(|e| err(&format!("seek to CD: {e}")))?;
    let mut cd = vec![0u8; cd_size as usize];
    reader
        .read_exact(&mut cd)
        .map_err(|e| err(&format!("read CD: {e}")))?;

    let mut entries = Vec::with_capacity(cd_count.min(cd.len() as u64 / 46) as usize);
    let mut records = 0u64;
    let mut pos = 0usize;
    while records < cd_count && pos + 46 <= cd.len() {
        if rd_u32(&cd, pos) != Some(CD_ENTRY_SIG as u64) {
            break;
        }
        records += 1;
        let flags = rd_u16(&cd, pos + 8).ok_or_else(|| err("truncated entry"))? as u16;
        let method = rd_u16(&cd, pos + 10).ok_or_else(|| err("truncated entry"))? as u16;
        let crc32 = rd_u32(&cd, pos + 16).ok_or_else(|| err("truncated entry"))? as u32;
        let mut csize = rd_u32(&cd, pos + 20).ok_or_else(|| err("truncated entry"))?;
        let mut size = rd_u32(&cd, pos + 24).ok_or_else(|| err("truncated entry"))?;
        let name_len = rd_u16(&cd, pos + 28).ok_or_else(|| err("truncated entry"))? as usize;
        let extra_len = rd_u16(&cd, pos + 30).ok_or_else(|| err("truncated entry"))? as usize;
        let comment_len = rd_u16(&cd, pos + 32).ok_or_else(|| err("truncated entry"))? as usize;
        let mut header_start = rd_u32(&cd, pos + 42).ok_or_else(|| err("truncated entry"))?;

        let name_start = pos + 46;
        let record_end = name_start + name_len + extra_len + comment_len;
        if record_end > cd.len() {
            return Err(err("entry record extends past the CD"));
        }
        let path =
            String::from_utf8_lossy(&cd[name_start..name_start + name_len]).replace('\\', "/");

        if size == 0xFFFF_FFFF || csize == 0xFFFF_FFFF || header_start == 0xFFFF_FFFF {
            let mut ep = name_start + name_len;
            let extra_end = ep + extra_len;
            while ep + 4 <= extra_end {
                let id = rd_u16(&cd, ep).ok_or_else(|| err("truncated extra"))?;
                let len = rd_u16(&cd, ep + 2).ok_or_else(|| err("truncated extra"))? as usize;
                if id == 0x0001 {
                    let mut fp = ep + 4;
                    if size == 0xFFFF_FFFF {
                        size = rd_u64(&cd, fp).ok_or_else(|| err("truncated zip64 extra"))?;
                        fp += 8;
                    }
                    if csize == 0xFFFF_FFFF {
                        csize = rd_u64(&cd, fp).ok_or_else(|| err("truncated zip64 extra"))?;
                        fp += 8;
                    }
                    if header_start == 0xFFFF_FFFF {
                        header_start =
                            rd_u64(&cd, fp).ok_or_else(|| err("truncated zip64 extra"))?;
                    }
                    break;
                }
                ep += 4 + len;
            }
        }

        pos = record_end;
        if path.ends_with('/') {
            continue;
        }
        entries.push(CdEntry {
            path,
            size,
            csize,
            crc32,
            method,
            flags,
            header_start,
        });
    }
    if records != cd_count {
        return Err(err(&format!(
            "truncated, parsed {records} of {cd_count} records"
        )));
    }
    if entries.is_empty() {
        return Err(err("no file entries found"));
    }
    Ok(entries)
}

pub(super) struct CountingReader<R> {
    pub(super) inner: R,
    pub(super) count: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: Read> Read for CountingReader<R> {
    // Reads from the inner reader and counts the bytes read.
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(out)?;
        self.count.set(self.count.get() + n as u64);
        Ok(n)
    }
}
