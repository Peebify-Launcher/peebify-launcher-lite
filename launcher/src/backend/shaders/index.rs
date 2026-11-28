// ------------ Shared Shader Index ------------
// The server's per-game list of shared entries as pages arrive, and the copy of it kept in shared-index.bin.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use peebify_helpers::shaders::pack::Key;

use super::cloud::{key_at, raw_sizes, u32_at, HEAD, KIND_BLOB, MAX_BODY_BYTES};

pub(super) const INDEX_FILE: &str = "shared-index.bin";
pub(super) const INDEX_ENTRY: usize = 44;
pub(super) const PACK_OVERHEAD: u64 = 25;
pub(super) const FLAG_FILE_REFS: u8 = 1;
pub(super) const FLAG_STATE_OBJECTS: u8 = 2;
pub(super) const FLAG_LAYOUTS: u8 = 4;
const INDEX_MAGIC: &[u8; 4] = b"PBSI";

// ------------ Index Pages ------------
// Every shared entry of a game with its key, kind, version and segment place; a format 2 page adds the epoch and flags
// for what the server takes. The request says this build reads input layouts, so they are listed to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Listed {
    pub(super) n: u32,
    pub(super) key: Key,
    pub(super) kind: u8,
    pub(super) version: u16,
    pub(super) segment: u32,
    pub(super) at: u32,
    pub(super) bytes: u32,
    pub(super) raw: u32,
}

impl Listed {
    // Reads one 44-byte entry of the shared index.
    pub(super) fn parse(b: &[u8]) -> Listed {
        Listed {
            n: u32_at(b, 0),
            key: key_at(b, 4),
            kind: b[24],
            version: u16::from_le_bytes([b[26], b[27]]),
            segment: u32_at(b, 28),
            at: u32_at(b, 32),
            bytes: u32_at(b, 36),
            raw: u32_at(b, 40),
        }
    }

    // Returns the byte offset just past this entry in its segment.
    pub(super) fn end(&self) -> u64 {
        self.at as u64 + self.bytes as u64
    }

    // Returns the bytes this entry takes on disk once kept, counting a blob's pack header.
    pub(super) fn cost(&self) -> u64 {
        disk_cost(self.kind != KIND_BLOB, self.raw as u64)
    }

    // Tells whether the entry's kind, sizes and segment make sense.
    fn sound(&self) -> bool {
        let raw = raw_sizes(self.kind).is_some_and(|sizes| sizes.contains(&(self.raw as usize)));
        raw && (HEAD..=MAX_BODY_BYTES).contains(&(self.bytes as usize)) && self.segment >= 1
    }
}

// Returns the bytes an entry takes on disk, adding the pack header when it is a blob.
pub(super) fn disk_cost(item: bool, raw: u64) -> u64 {
    if item {
        raw
    } else {
        raw + PACK_OVERHEAD
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Page {
    pub(super) revision: u32,
    pub(super) epoch: u32,
    pub(super) flags: u8,
    pub(super) versions: Vec<(u16, String)>,
    pub(super) entries: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Paged {
    Done,
    More(u32),
    Stuck,
    Restarted,
}

// Tells whether a page ends the list, asks for more after its last entry, or is stuck by not rising.
pub(super) fn paging(page: &Page, cursor: u32) -> Paged {
    let mut last = None;
    for n in page.entries.chunks_exact(INDEX_ENTRY).map(|e| u32_at(e, 0)) {
        if n <= last.unwrap_or(cursor) {
            return Paged::Stuck;
        }
        last = Some(n);
    }
    last.map_or(Paged::Done, Paged::More)
}

// Reads an index page in format 1 or 2, or gives nothing when it is cut short or unknown.
pub(super) fn parse_page(bytes: &[u8]) -> Option<Page> {
    if bytes.get(..4)? != INDEX_MAGIC {
        return None;
    }
    let revision = u32_at(bytes.get(5..9)?, 0);
    let (epoch, flags, versions_at) = match *bytes.get(4)? {
        1 => (0, 0, 9),
        2 => (u32_at(bytes.get(9..13)?, 0), *bytes.get(13)?, 14),
        _ => return None,
    };
    let listed = bytes.get(versions_at..versions_at + 2)?;
    let mut at = versions_at + 2;
    let mut versions = Vec::new();
    for _ in 0..u16::from_le_bytes([listed[0], listed[1]]) {
        let head = bytes.get(at..at + 3)?;
        let (id, len) = (u16::from_le_bytes([head[0], head[1]]), head[2] as usize);
        let label = std::str::from_utf8(bytes.get(at + 3..at + 3 + len)?).ok()?;
        versions.push((id, label.to_string()));
        at += 3 + len;
    }
    let count = u32_at(bytes.get(at..at + 4)?, 0) as usize;
    let entries = bytes.get(at + 4..)?;
    (entries.len() == count * INDEX_ENTRY).then(|| Page { revision, epoch, flags, versions, entries: entries.to_vec() })
}

// ------------ The Saved Copy ------------
// Only what is new since the last check is asked for; a copy whose entries don't rise or make sense, or from before the
// server rebuilt the game's entries, is read again from the start.

// Reads the saved index, empty when missing and nothing when its entries do not rise or make sense.
pub(super) fn load_index(dir: &Path) -> std::io::Result<Option<Vec<Listed>>> {
    let bytes = match std::fs::read(dir.join(INDEX_FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    let index: Vec<Listed> = bytes.chunks_exact(INDEX_ENTRY).map(Listed::parse).collect();
    let rising = index.windows(2).all(|pair| pair[0].n < pair[1].n);
    Ok((rising && index.iter().all(Listed::sound)).then_some(index))
}

// Returns the number of the last whole entry in the saved index, or 0 when there is none.
pub(super) fn last_listed(dir: &Path) -> u32 {
    let path = dir.join(INDEX_FILE);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let whole = len - len % INDEX_ENTRY as u64;
    if whole == 0 {
        return 0;
    }
    let mut last = [0u8; INDEX_ENTRY];
    File::open(&path)
        .and_then(|mut f| f.seek(SeekFrom::Start(whole - INDEX_ENTRY as u64)).and_then(|_| f.read_exact(&mut last)))
        .map_or(0, |()| Listed::parse(&last).n)
}

// Adds entries to the saved index, first dropping any half-written entry at its end.
pub(super) fn append_index(dir: &Path, entries: &[u8]) -> std::io::Result<()> {
    let path = dir.join(INDEX_FILE);
    let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut file = OpenOptions::new().create(true).write(true).truncate(false).open(&path)?;
    file.set_len(len - len % INDEX_ENTRY as u64)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(entries)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(crate) fn listed(n: u32, key: Key, version: u16, segment: u32, at: u32, bytes: u32, raw: u32) -> Listed {
        Listed { n, key, kind: KIND_BLOB, version, segment, at, bytes, raw }
    }

    pub(crate) fn entry_bytes(e: &Listed) -> Vec<u8> {
        let mut out = e.n.to_le_bytes().to_vec();
        out.extend(e.key);
        out.extend([e.kind, 0]);
        out.extend(e.version.to_le_bytes());
        for v in [e.segment, e.at, e.bytes, e.raw] {
            out.extend(v.to_le_bytes());
        }
        out
    }

    pub(crate) fn page_in(format: u8, revision: u32, epoch: u32, versions: &[(u16, &str)], entries: &[Listed]) -> Vec<u8> {
        let mut out = INDEX_MAGIC.to_vec();
        out.push(format);
        out.extend(revision.to_le_bytes());
        if format == 2 {
            out.extend(epoch.to_le_bytes());
            out.push(FLAG_FILE_REFS | FLAG_STATE_OBJECTS);
        }
        out.extend((versions.len() as u16).to_le_bytes());
        for (id, label) in versions {
            out.extend(id.to_le_bytes());
            out.push(label.len() as u8);
            out.extend(label.as_bytes());
        }
        out.extend((entries.len() as u32).to_le_bytes());
        for e in entries {
            out.extend(entry_bytes(e));
        }
        out
    }

    pub(crate) fn page_bytes(revision: u32, versions: &[(u16, &str)], entries: &[Listed]) -> Vec<u8> {
        page_in(1, revision, 0, versions, entries)
    }

    #[test]
    fn a_saved_copy_listing_input_layouts_checks_out_and_a_layout_costs_its_record() {
        use crate::backend::shaders::cloud::KIND_LAYOUT;
        let dir = crate::backend::shaders::cloud::tests::temp("index-layouts");
        let layout = Listed { kind: KIND_LAYOUT, ..listed(2, [2; 20], 1, 1, 40, 60, 58) };
        append_index(&dir, &[entry_bytes(&listed(1, [1; 20], 1, 1, 0, 40, 30)), entry_bytes(&layout)].concat()).unwrap();
        assert_eq!(load_index(&dir).unwrap().map(|index| index.len()), Some(2), "a kind this build reads");
        assert_eq!(layout.cost(), 58, "no blob header in shared.pack");
        let oversized = Listed { n: 3, raw: peebify_helpers::shaders::pack::MAX_LAYOUT_BYTES as u32 + 1, ..layout };
        append_index(&dir, &entry_bytes(&oversized)).unwrap();
        assert_eq!(load_index(&dir).unwrap(), None, "a layout larger than any can be");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_index_page_reads_back_as_the_server_wrote_it_in_either_format() {
        let entries = [listed(1, [1; 20], 1, 1, 0, 40, 30), listed(2, [2; 20], 2, 1, 40, 50, 60)];
        let versions = [(1, "5.0.0"), (2, "5.1.0")];
        for (format, epoch, flags) in [(1, 0, 0), (2, 77, FLAG_FILE_REFS | FLAG_STATE_OBJECTS)] {
            let bytes = page_in(format, 7, 77, &versions, &entries);
            let page = parse_page(&bytes).unwrap();
            assert_eq!((page.revision, page.epoch, page.flags, page.entries.len() / INDEX_ENTRY), (7, epoch, flags, 2));
            assert_eq!(page.versions, vec![(1, "5.0.0".to_string()), (2, "5.1.0".to_string())]);
            let read: Vec<Listed> = page.entries.chunks_exact(INDEX_ENTRY).map(Listed::parse).collect();
            assert_eq!(read, entries);
            assert!(parse_page(&bytes[..bytes.len() - 1]).is_none(), "a cut page");
            for cut in 0..bytes.len() - INDEX_ENTRY * 2 - 4 {
                assert!(parse_page(&bytes[..cut]).is_none(), "a page cut in its header at {cut}");
            }
        }
        let empty = parse_page(&page_in(2, 3, 9, &[], &[])).unwrap();
        assert_eq!((empty.revision, empty.epoch, empty.versions.len(), empty.entries.len()), (3, 9, 0, 0));
        assert_eq!(parse_page(&page_bytes(3, &[], &[])).unwrap().epoch, 0, "format 1 is the first epoch");

        let mut other = page_bytes(7, &versions, &entries);
        other[4] = 3;
        assert!(parse_page(&other).is_none(), "a format this build doesn't know");
        assert!(parse_page(b"{\"revision\":1}").is_none());
    }
}
