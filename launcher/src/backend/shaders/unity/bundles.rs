// ------------ UnityFS Bundles ------------
// The header, then the block and directory info (often LZ4 itself), then data blocks decompressed on demand. An LZ4
// block may claim at most 256 times its packed size, checked before anything is read for it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    looks_serialized, read_serialized, BlockInfo, Bundle, Cursor, Disk, Group, Node, NodeSource, BLOCK_CACHE, MAX_BLOCK,
    MAX_EXPANSION, MAX_METADATA,
};

impl Bundle {
    // Reads a UnityFS bundle's header, blocks and nodes, or nothing when they are damaged or oversized.
    pub(super) fn open(disk: &mut Disk, file_len: u64) -> Option<Bundle> {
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
    pub(super) fn read_stream(&mut self, disk: &mut Disk, at: u64, len: usize) -> Option<Vec<u8>> {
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
    pub(super) fn shaders(&mut self, disk: &mut Disk, stop: &AtomicBool) -> Vec<Group> {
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
pub(super) fn align(value: u64, to: u64) -> u64 {
    value.div_ceil(to) * to
}

// Returns a zeroed buffer of this length, or nothing when the memory cannot be had.
pub(super) fn zeroed(len: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).ok()?;
    buf.resize(len, 0);
    Some(buf)
}

// Tells whether an LZ4 block's claimed size stays within the allowed expansion of its packed size.
pub(super) fn expands_within(kind: u16, packed: u64, unpacked: u64) -> bool {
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
pub(super) fn lz4_block(src: &[u8], out_len: usize) -> Option<Vec<u8>> {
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
