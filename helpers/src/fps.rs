// ------------ FPS Unlocker Module ------------
// Wires the FPS unlocker together and exposes its shared section. The stub, scanner and PE reader only compile with
// the `stub` feature, because they end up inside the DLL that runs in the game.

// ------------ FPS Shared Layout ------------
// The FPS unlocker shared memory: the launcher writes the target and background FPS, the helper and stub report
// status and errors, and the stub leaves a hint of where it found the value so the next launch can skip the scan.
pub mod shared {
    use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};

    use crate::common::errbuf;

    pub const SECTION_NAME: &str = "Local\\Peebify.FpsUnlock.v1";
    pub const SIGNAL_EVENT_NAME: &str = "Local\\Peebify.FpsUnlock.v1.Signal";

    pub const STUB_NAME: &str = "peebify_helpers.dll";

    pub const SECTION_SIZE: usize = 4096;
    pub const MAGIC: u32 = u32::from_le_bytes(*b"PFPS");
    pub const LAYOUT_VERSION: u32 = 2;
    pub const ERROR_CAPACITY: usize = 256;

    pub const MIN_FPS: i32 = 10;
    pub const MAX_FPS: i32 = 1000;

    pub const STATUS_IDLE: u32 = 0;
    pub const STATUS_LAUNCHING: u32 = 1;
    pub const STATUS_INJECTING: u32 = 2;
    pub const STATUS_ATTACHED: u32 = 3;
    pub const STATUS_READY: u32 = 4;
    pub const STATUS_FAILED: u32 = 5;

    pub const STOP_NONE: u32 = 0;
    pub const STOP_PAUSED: u32 = 1;
    pub const STOP_ENDED: u32 = 2;

    #[repr(C, align(8))]
    pub struct Shared {
        pub magic: AtomicU32,
        pub layout_version: AtomicU32,

        pub target_fps: AtomicI32,
        pub background_fps: AtomicI32,
        pub stop: AtomicU32,
        pub _reserved_generation: AtomicU32,
        pub hint_rva: AtomicU64,
        pub hint_fingerprint: AtomicU64,

        pub game_pid: AtomicU32,

        pub status: AtomicU32,
        pub scan_micros: AtomicU32,
        pub resets: AtomicU32,
        pub found_rva: AtomicU64,
        pub found_fingerprint: AtomicU64,
        pub error: [AtomicU8; ERROR_CAPACITY],
    }

    const _: () = assert!(core::mem::size_of::<Shared>() <= SECTION_SIZE);

    const _: () = {
        assert!(core::mem::offset_of!(Shared, stop) == 16);
        assert!(core::mem::offset_of!(Shared, _reserved_generation) == 20);
        assert!(core::mem::offset_of!(Shared, hint_rva) == 24);
        assert!(core::mem::offset_of!(Shared, game_pid) == 40);
        assert!(core::mem::offset_of!(Shared, found_rva) == 56);
        assert!(core::mem::offset_of!(Shared, error) == 72);
    };

    impl Shared {
        // Resets the run state and error, then stamps the magic last so readers see a whole section.
        pub fn initialize(&self) {
            self.game_pid.store(0, Ordering::Relaxed);
            self.stop.store(STOP_NONE, Ordering::Release);
            self.status.store(STATUS_IDLE, Ordering::Relaxed);
            self.scan_micros.store(0, Ordering::Relaxed);
            self.resets.store(0, Ordering::Relaxed);
            self.found_rva.store(0, Ordering::Relaxed);
            self.found_fingerprint.store(0, Ordering::Relaxed);
            self.clear_error();
            self.layout_version.store(LAYOUT_VERSION, Ordering::Relaxed);
            self.magic.store(MAGIC, Ordering::Release);
        }

        // Tells whether the section was set up by a helper of this same layout version.
        pub fn is_valid(&self) -> bool {
            self.magic.load(Ordering::Acquire) == MAGIC
                && self.layout_version.load(Ordering::Relaxed) == LAYOUT_VERSION
        }

        // Tells whether the section is valid and the launcher has published a usable target FPS.
        pub fn is_configured(&self) -> bool {
            self.is_valid() && self.target_fps.load(Ordering::Relaxed) >= MIN_FPS
        }

        // Empties the error message.
        pub fn clear_error(&self) {
            errbuf::clear(&self.error);
        }

        // Writes an error message and marks the session failed.
        pub fn fail(&self, message: &str) {
            errbuf::write(&self.error, message);
            self.status.store(STATUS_FAILED, Ordering::Release);
        }

        // Reads the error message the other side wrote.
        pub fn error_message(&self) -> String {
            errbuf::read(&self.error)
        }

        // Returns the FPS to hold now, using the background value when unfocused and one is set.
        pub fn effective_fps(&self, foreground: bool) -> i32 {
            let background = self.background_fps.load(Ordering::Relaxed);
            let target = if foreground || background <= 0 {
                self.target_fps.load(Ordering::Relaxed)
            } else {
                background
            };
            target.clamp(MIN_FPS, MAX_FPS)
        }
    }

    // Hashes the game exe's PE header values into a nonzero key for the saved scan hint.
    pub fn fingerprint(time_date_stamp: u32, check_sum: u32, size_of_image: u32) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for value in [time_date_stamp, check_sum, size_of_image] {
            hash ^= value as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash | 1
    }

    #[cfg(windows)]
    impl crate::common::section::Layout for Shared {
        const NAME: &'static str = SECTION_NAME;
        const SIZE: usize = SECTION_SIZE;
        // Prepares a freshly mapped section the same way as Shared's own initialize.
        fn initialize(&self) {
            Shared::initialize(self);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn blank() -> Box<Shared> {
            Box::new(unsafe { core::mem::zeroed() })
        }

        #[test]
        fn only_a_section_with_a_published_target_is_configured() {
            let shared = blank();
            assert!(!shared.is_configured());
            shared.initialize();
            assert!(shared.is_valid());
            assert!(!shared.is_configured());
            shared.target_fps.store(MIN_FPS - 1, Ordering::Relaxed);
            assert!(!shared.is_configured());
            shared.target_fps.store(120, Ordering::Relaxed);
            assert!(shared.is_configured());
            assert_eq!(shared.effective_fps(true), 120);
            shared.magic.store(0, Ordering::Relaxed);
            assert!(!shared.is_configured());
        }
    }
}

// ------------ Game Image Reader ------------
// Reads the game's PE headers once it is loaded: image size, a fingerprint of this build and where the il2cpp code
// section is. The fingerprint lets the stub remember where it found the frame-rate value last time.
#[cfg(all(windows, feature = "stub"))]
mod pe {
    use core::ops::Range;

    const DOS_MAGIC: u16 = 0x5A4D;
    const NT_SIGNATURE: u32 = 0x0000_4550;
    const PE32PLUS_MAGIC: u16 = 0x020B;
    const SECTION_HEADER_SIZE: usize = 40;
    const HEADER_SPAN: usize = 4096;

    const CODE_SECTION: &[u8; 6] = b"il2cpp";

    pub struct MappedImage {
        pub size_of_image: usize,
        pub fingerprint: u64,
        pub code_section: Range<usize>,
    }

    // Reads a little-endian 16-bit value at the offset, or nothing when it runs past the end.
    fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
        let slice = bytes.get(at..at + 2)?;
        Some(u16::from_le_bytes([slice[0], slice[1]]))
    }

    // Reads a little-endian 32-bit value at the offset, or nothing when it runs past the end.
    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
        let slice = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    // Reads the loaded game's headers into its size, build fingerprint and il2cpp section, or nothing.
    pub unsafe fn parse(base: *const u8) -> Option<MappedImage> {
        let headers = core::slice::from_raw_parts(base, HEADER_SPAN);

        if u16_at(headers, 0)? != DOS_MAGIC {
            return None;
        }
        let nt = u32_at(headers, 0x3C)? as usize;
        if u32_at(headers, nt)? != NT_SIGNATURE {
            return None;
        }

        let coff = nt + 4;
        let section_count = u16_at(headers, coff + 2)? as usize;
        let time_date_stamp = u32_at(headers, coff + 4)?;
        let optional_size = u16_at(headers, coff + 16)? as usize;

        let optional = coff + 20;
        if u16_at(headers, optional)? != PE32PLUS_MAGIC {
            return None;
        }
        let size_of_image = u32_at(headers, optional + 56)?;
        let check_sum = u32_at(headers, optional + 64)?;

        let mut code_section = None;
        let sections = optional + optional_size;
        for index in 0..section_count {
            let header = sections + index * SECTION_HEADER_SIZE;
            let name = headers.get(header..header + 8)?;
            if &name[..6] != CODE_SECTION || name[6] != 0 {
                continue;
            }
            let virtual_size = u32_at(headers, header + 8)? as usize;
            let virtual_address = u32_at(headers, header + 12)? as usize;
            code_section = Some(virtual_address..virtual_address.saturating_add(virtual_size));
            break;
        }

        Some(MappedImage {
            size_of_image: size_of_image as usize,
            fingerprint: crate::fps::shared::fingerprint(time_date_stamp, check_sum, size_of_image),
            code_section: code_section?,
        })
    }
}

// ------------ Frame Rate Scanner ------------
// Finds where the game keeps its frame-rate value by looking for a known call pattern in its il2cpp code and
// following the jumps to the field it writes. Works on a small Image trait so tests can run on plain byte buffers.
#[cfg(all(windows, feature = "stub"))]
mod scan {
    use core::ops::Range;

    const PATTERN: [u8; 6] = [0xB9, 0x3C, 0x00, 0x00, 0x00, 0xE8];

    pub const SITE_LEN: usize = PATTERN.len();

    const MAX_HOPS: usize = 16;

    #[derive(Debug, PartialEq, Eq)]
    pub enum ScanError {
        PatternMissing,
        Unresolved { candidates: u32 },
    }

    impl ScanError {
        // Returns the message the launcher shows when the frame-rate scan fails this way.
        pub fn message(&self) -> String {
            match self {
                ScanError::PatternMissing => {
                    "Couldn't find the frame-rate code in this version of the game. The latest \
                 update probably changed it, so the unlocker needs a new pattern."
                        .to_string()
                }
                ScanError::Unresolved { .. } => "Found the frame-rate code but couldn't work out \
                 which value it writes. The latest update probably changed it."
                    .to_string(),
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub struct Resolution {
        pub rva: u32,
        pub site: u32,
        pub resolved: u32,
        pub agreeing: u32,
    }

    pub trait Image {
        // Returns how many bytes the image spans, readable or not.
        fn len(&self) -> usize;
        // Copies bytes at an offset into the buffer, telling whether the whole read succeeded.
        fn read(&self, at: usize, out: &mut [u8]) -> bool;
        // Returns the next readable stretch at or after an offset, cut at the end, or none.
        fn readable_run(&self, at: usize, end: usize) -> Option<Range<usize>>;
    }

    impl Image for [u8] {
        // Returns the length of the byte buffer.
        fn len(&self) -> usize {
            <[u8]>::len(self)
        }

        // Copies bytes from the buffer, returning false when the read runs past its end.
        fn read(&self, at: usize, out: &mut [u8]) -> bool {
            match at.checked_add(out.len()).and_then(|end| self.get(at..end)) {
                Some(bytes) => {
                    out.copy_from_slice(bytes);
                    true
                }
                None => false,
            }
        }

        // Returns the stretch from the offset to the end, since a byte buffer is readable throughout.
        fn readable_run(&self, at: usize, end: usize) -> Option<Range<usize>> {
            let end = end.min(<[u8]>::len(self));
            (at < end).then_some(at..end)
        }
    }

    const CHUNK: usize = 1 << 20;

    // Reads a fixed number of bytes at an offset, or none when they cannot be read.
    fn read_array<const N: usize, I: Image + ?Sized>(image: &I, at: usize) -> Option<[u8; N]> {
        let mut out = [0u8; N];
        image.read(at, &mut out).then_some(out)
    }

    // Reads one byte at an offset, or none when it cannot be read.
    fn read_u8<I: Image + ?Sized>(image: &I, at: usize) -> Option<u8> {
        read_array::<1, I>(image, at).map(|[byte]| byte)
    }

    // Reads a little-endian signed 32-bit value at an offset.
    fn read_i32<I: Image + ?Sized>(image: &I, at: usize) -> Option<i32> {
        read_array::<4, I>(image, at).map(i32::from_le_bytes)
    }

    // Returns where a relative call or jump lands, or none when it points outside the image.
    fn branch_target<I: Image + ?Sized>(image: &I, at: usize) -> Option<usize> {
        let displacement = read_i32(image, at.checked_add(1)?)?;
        let end = at.checked_add(5)?;
        let target = (end as i64).checked_add(displacement as i64)?;
        let target = usize::try_from(target).ok()?;
        (target < image.len()).then_some(target)
    }

    // Follows chains of calls and jumps to the first real instruction, giving up on loops.
    fn follow_thunks<I: Image + ?Sized>(image: &I, mut at: usize) -> Option<usize> {
        for _ in 0..MAX_HOPS {
            match read_u8(image, at)? {
                0xE8 | 0xE9 => {
                    let next = branch_target(image, at)?;
                    if next == at {
                        return None;
                    }
                    at = next;
                }
                _ => return Some(at),
            }
        }
        None
    }

    // Returns the global a RIP-relative mov reads or writes, or none for any other instruction.
    fn rip_relative_target<I: Image + ?Sized>(image: &I, at: usize) -> Option<usize> {
        let mut at = at;
        if matches!(read_u8(image, at)?, 0x40..=0x4F) {
            at += 1;
        }
        if !matches!(read_u8(image, at)?, 0x89 | 0x8B) {
            return None;
        }
        if read_u8(image, at + 1)? & 0xC7 != 0x05 {
            return None;
        }
        let displacement = read_i32(image, at + 2)?;
        let end = at.checked_add(6)?;
        let target = (end as i64).checked_add(displacement as i64)?;
        let target = usize::try_from(target).ok()?;
        (target.checked_add(4)? <= image.len()).then_some(target)
    }

    // Resolves one pattern match to the frame-rate field it writes, or none when it does not fit.
    fn resolve_one<I: Image + ?Sized>(image: &I, call_site: usize) -> Option<usize> {
        let call = call_site + PATTERN.len() - 1;
        if read_u8(image, branch_target(image, call)?)? != 0xE9 {
            return None;
        }
        rip_relative_target(image, follow_thunks(image, call)?)
    }

    // Reports every pattern match in the range, skipping unreadable runs and chunk overlaps once.
    fn for_each_match<I: Image + ?Sized>(image: &I, range: Range<usize>, mut found: impl FnMut(usize)) {
        let finder = memchr::memmem::Finder::new(&PATTERN);
        let overlap = PATTERN.len() - 1;
        let mut buffer = Vec::new();
        let mut at = range.start;
        while let Some(run) = image.readable_run(at, range.end) {
            let mut chunk = run.start;
            while run.end - chunk >= PATTERN.len() {
                let count = (run.end - chunk).min(CHUNK);
                buffer.resize(count, 0);
                if image.read(chunk, &mut buffer) {
                    for offset in finder.find_iter(&buffer) {
                        found(chunk + offset);
                    }
                }
                if chunk + count == run.end {
                    break;
                }
                chunk += count - overlap;
            }
            if run.end <= at {
                break;
            }
            at = run.end;
        }
    }

    // Finds the frame-rate field by majority vote over all matching call sites, refusing ties.
    pub fn resolve_framerate_rva<I: Image + ?Sized>(
        image: &I,
        range: Range<usize>,
    ) -> Result<Resolution, ScanError> {
        let range = range.start.min(image.len())..range.end.min(image.len());

        let mut votes: Vec<(usize, u32, usize)> = Vec::new();
        let mut matched = false;
        let mut resolved = 0u32;

        for_each_match(image, range, |site| {
            matched = true;
            let Some(target) = resolve_one(image, site) else {
                return;
            };
            resolved += 1;
            match votes.iter_mut().find(|(rva, _, _)| *rva == target) {
                Some((_, count, _)) => *count += 1,
                None => votes.push((target, 1, site)),
            }
        });

        if !matched {
            return Err(ScanError::PatternMissing);
        }
        votes.sort_by_key(|&(_, count, _)| core::cmp::Reverse(count));
        let Some(&(rva, agreeing, site)) = votes.first() else {
            return Err(ScanError::Unresolved { candidates: 0 });
        };
        if votes
            .get(1)
            .is_some_and(|&(_, runner_up, _)| runner_up == agreeing)
        {
            return Err(ScanError::Unresolved {
                candidates: resolved,
            });
        }
        let unresolved = |_| ScanError::Unresolved {
            candidates: resolved,
        };
        let rva = u32::try_from(rva).map_err(unresolved)?;
        let site = u32::try_from(site).map_err(unresolved)?;
        Ok(Resolution {
            rva,
            site,
            resolved,
            agreeing,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const LEN: usize = 0x400;

        fn put_branch(image: &mut [u8], at: usize, opcode: u8, target: usize) {
            image[at] = opcode;
            let rel = target as i64 - (at as i64 + 5);
            image[at + 1..at + 5].copy_from_slice(&(rel as i32).to_le_bytes());
        }

        fn put_site(image: &mut [u8], at: usize, callee: usize) {
            image[at..at + 5].copy_from_slice(&PATTERN[..5]);
            put_branch(image, at + 5, 0xE8, callee);
        }

        fn put_mov(image: &mut [u8], at: usize, opcode: u8, global: i64) {
            image[at] = 0x48;
            image[at + 1] = opcode;
            image[at + 2] = 0x05;
            let rel = global - (at as i64 + 7);
            image[at + 3..at + 7].copy_from_slice(&(rel as i32).to_le_bytes());
        }

        fn resolving_site(image: &mut [u8], site: usize, thunk: usize, mov: usize, global: usize) {
            put_site(image, site, thunk);
            put_branch(image, thunk, 0xE9, mov);
            put_mov(image, mov, 0x89, global as i64);
        }

        #[test]
        fn missing_pattern_is_reported() {
            let image = vec![0u8; LEN];
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::PatternMissing)
            );
        }

        #[test]
        fn call_to_a_non_thunk_is_unresolved() {
            let mut image = vec![0u8; LEN];
            put_site(&mut image, 0x10, 0x200);
            put_mov(&mut image, 0x200, 0x89, 0x300);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::Unresolved { candidates: 0 })
            );
        }

        #[test]
        fn thunk_to_a_rex_mov_resolves() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x300);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Ok(Resolution {
                    rva: 0x300,
                    site: 0x10,
                    resolved: 1,
                    agreeing: 1,
                })
            );
        }

        #[test]
        fn load_form_is_accepted() {
            let mut image = vec![0u8; LEN];
            put_site(&mut image, 0x10, 0x100);
            put_branch(&mut image, 0x100, 0xE9, 0x200);
            put_mov(&mut image, 0x200, 0x8B, 0x300);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN).map(|r| r.rva),
                Ok(0x300)
            );
        }

        #[test]
        fn self_looping_thunk_is_rejected() {
            let mut image = vec![0u8; LEN];
            put_branch(&mut image, 0x100, 0xE9, 0x100);
            assert_eq!(follow_thunks(&image[..], 0x100), None);
            put_site(&mut image, 0x10, 0x100);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::Unresolved { candidates: 0 })
            );
        }

        #[test]
        fn displacement_past_the_image_is_rejected() {
            let mut image = vec![0u8; LEN];
            put_site(&mut image, 0x10, 0x100);
            put_branch(&mut image, 0x100, 0xE9, 0x200);
            put_mov(&mut image, 0x200, 0x89, LEN as i64 - 2);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::Unresolved { candidates: 0 })
            );
        }

        #[test]
        fn pattern_at_the_image_end_is_unresolved() {
            let mut image = vec![0u8; LEN];
            image[LEN - PATTERN.len()..].copy_from_slice(&PATTERN);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::Unresolved { candidates: 0 })
            );
        }

        #[test]
        fn pattern_outside_the_range_is_ignored() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x300);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0x80..LEN),
                Err(ScanError::PatternMissing)
            );
        }

        #[test]
        fn majority_wins_over_a_lone_site() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x310);
            resolving_site(&mut image, 0x30, 0x110, 0x210, 0x300);
            put_site(&mut image, 0x50, 0x110);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Ok(Resolution {
                    rva: 0x300,
                    site: 0x30,
                    resolved: 3,
                    agreeing: 2,
                })
            );
        }

        #[test]
        fn scanning_the_winning_site_alone_finds_the_same_field() {
            let mut image = vec![0u8; LEN];
            put_site(&mut image, 0x08, 0x100);
            resolving_site(&mut image, 0x20, 0x110, 0x200, 0x300);
            put_site(&mut image, 0x40, 0x110);
            let found = resolve_framerate_rva(&image[..], 0..LEN).expect("resolve the RVA");
            assert_eq!(found.site, 0x20);
            let site = found.site as usize;
            assert_eq!(
                resolve_framerate_rva(&image[..], site..site + SITE_LEN).map(|r| (r.rva, r.site)),
                Ok((found.rva, found.site))
            );
        }

        #[test]
        fn tied_sites_are_rejected() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x300);
            resolving_site(&mut image, 0x30, 0x110, 0x210, 0x310);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..LEN),
                Err(ScanError::Unresolved { candidates: 2 })
            );
        }

        struct Holey<'a> {
            bytes: &'a [u8],
            hole: Range<usize>,
        }

        impl Image for Holey<'_> {
            fn len(&self) -> usize {
                self.bytes.len()
            }

            fn read(&self, at: usize, out: &mut [u8]) -> bool {
                let end = at + out.len();
                (end <= self.hole.start || at >= self.hole.end) && self.bytes.read(at, out)
            }

            fn readable_run(&self, at: usize, end: usize) -> Option<Range<usize>> {
                let end = end.min(self.bytes.len());
                let at = if self.hole.contains(&at) {
                    self.hole.end
                } else {
                    at
                };
                let end = if at < self.hole.start {
                    end.min(self.hole.start)
                } else {
                    end
                };
                (at < end).then_some(at..end)
            }
        }

        #[test]
        fn thunk_into_an_unreadable_page_is_unresolved() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x300);
            let holey = Holey {
                bytes: &image,
                hole: 0x100..0x180,
            };
            assert_eq!(
                resolve_framerate_rva(&holey, 0..LEN),
                Err(ScanError::Unresolved { candidates: 0 })
            );
        }

        #[test]
        fn sites_in_an_unreadable_run_are_skipped() {
            let mut image = vec![0u8; LEN];
            resolving_site(&mut image, 0x10, 0x100, 0x200, 0x300);
            resolving_site(&mut image, 0x50, 0x110, 0x210, 0x310);
            put_site(&mut image, 0x60, 0x110);
            let holey = Holey {
                bytes: &image,
                hole: 0x40..0x80,
            };
            assert_eq!(
                resolve_framerate_rva(&holey, 0..LEN),
                Ok(Resolution {
                    rva: 0x300,
                    site: 0x10,
                    resolved: 1,
                    agreeing: 1,
                })
            );
        }

        #[test]
        fn site_across_a_chunk_boundary_is_found_once() {
            let mut image = vec![0u8; CHUNK * 2];
            resolving_site(&mut image, CHUNK - 3, 0x100, 0x200, 0x300);
            assert_eq!(
                resolve_framerate_rva(&image[..], 0..image.len()),
                Ok(Resolution {
                    rva: 0x300,
                    site: (CHUNK - 3) as u32,
                    resolved: 1,
                    agreeing: 1,
                })
            );
        }
    }
}

// ------------ FPS Stub ------------
// The DLL (peebify_helpers.dll) that runs inside the game once the helper hooks it in. It finds the frame-rate field,
// then keeps writing the chosen FPS, a lower one in the background and the game own value back when paused.
#[cfg(all(windows, feature = "stub"))]
mod stub {
    use core::ffi::c_void;
    use core::ops::Range;
    use core::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleHandleW};
    use windows_sys::Win32::System::Memory::{
        VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY,
    };
    use windows_sys::Win32::System::Threading::{CreateThread, GetCurrentProcessId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    };

    use crate::fps::pe;
    use crate::fps::scan;
    use crate::fps::section::{SectionView, Signal};
    use crate::fps::shared::{
        Shared, SIGNAL_EVENT_NAME, STATUS_ATTACHED, STATUS_IDLE, STATUS_READY, STOP_NONE, STOP_PAUSED,
    };
    use crate::overlay::shared::DRAWER_TITLE as COMPANION_TITLE;

    const POLL_ACTIVE_MS: u32 = 16;
    const POLL_BURST_MS: u32 = 4;
    const POLL_BACKGROUND_MS: u32 = 100;
    const POLL_PAUSED_MS: u32 = 250;
    const BURST_WINDOW: Duration = Duration::from_secs(2);
    const BACKGROUND_DELAY: Duration = Duration::from_secs(1);

    const PAGE_ACCESS_MASK: u32 = 0xFF;

    const DLL_PROCESS_ATTACH: u32 = 1;
    const LDR_ADDREF_DLL_PIN: u32 = 1;

    #[link(name = "ntdll")]
    extern "system" {
        // Pins a loaded module so it stays in the process until it exits.
        fn LdrAddRefDll(flags: u32, base: *mut c_void) -> i32;
    }

    // Passes every hook message on untouched, since the hook exists only to load the stub.
    #[no_mangle]
    pub unsafe extern "system" fn WndProc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        CallNextHookEx(core::ptr::null_mut(), code, wparam, lparam)
    }

    // Starts the stub's worker thread when the DLL is first attached to the game.
    #[no_mangle]
    pub unsafe extern "system" fn DllMain(
        instance: *mut c_void,
        reason: u32,
        _reserved: *mut c_void,
    ) -> BOOL {
        if reason != DLL_PROCESS_ATTACH {
            return 1;
        }
        DisableThreadLibraryCalls(instance);
        let thread = CreateThread(
            core::ptr::null(),
            0,
            Some(worker),
            instance,
            0,
            core::ptr::null_mut(),
        );
        if !thread.is_null() {
            CloseHandle(thread);
        }
        1
    }

    // Runs the stub's whole session in the game, from finding the field to holding the FPS.
    unsafe extern "system" fn worker(instance: *mut c_void) -> u32 {
        let Ok(section) = SectionView::open() else {
            return 0;
        };
        let shared = section.shared();
        if !shared.is_configured() || shared.game_pid.load(Ordering::Acquire) != GetCurrentProcessId()
        {
            return 0;
        }

        LdrAddRefDll(LDR_ADDREF_DLL_PIN, instance);

        shared.status.store(STATUS_ATTACHED, Ordering::Release);

        let framerate = match locate(shared) {
            Ok(pointer) => pointer,
            Err(message) => {
                shared.fail(&message);
                return 0;
            }
        };

        let signal = Signal::open_or_create(SIGNAL_EVENT_NAME).ok();
        shared.status.store(STATUS_READY, Ordering::Release);
        if hold(shared, framerate, signal.as_ref()) {
            shared.status.store(STATUS_IDLE, Ordering::Release);
        }
        0
    }

    // Finds a writable frame-rate field, trying the saved hint before a full scan.
    unsafe fn locate(shared: &Shared) -> Result<*mut i32, String> {
        let base = GetModuleHandleW(core::ptr::null()) as *const u8;
        if base.is_null() {
            return Err("Could not read the game's module base.".to_string());
        }
        let Some(image) = pe::parse(base) else {
            return Err(
                "The game's executable is not in a layout the unlocker understands.".to_string(),
            );
        };

        let live = LiveImage {
            base,
            size: image.size_of_image,
        };

        let site = shared.hint_rva.load(Ordering::Relaxed);
        if shared.hint_fingerprint.load(Ordering::Relaxed) == image.fingerprint {
            if let Some(rva) = hinted_field(&live, image.code_section.clone(), site) {
                let pointer = base.add(rva) as *mut i32;
                if is_writable(pointer) {
                    shared.scan_micros.store(0, Ordering::Relaxed);
                    publish(shared, site, image.fingerprint);
                    return Ok(pointer);
                }
            }
        }

        let started = std::time::Instant::now();
        let found = scan::resolve_framerate_rva(&live, image.code_section.clone())
            .map_err(|error| error.message())?;
        let elapsed = started.elapsed().as_micros().clamp(1, u32::MAX as u128) as u32;

        let pointer = base.add(found.rva as usize) as *mut i32;
        if !is_writable(pointer) {
            return Err(
                "The frame-rate value was found in memory the unlocker is not allowed to write to."
                    .to_string(),
            );
        }

        shared.scan_micros.store(elapsed, Ordering::Relaxed);
        publish(shared, found.site as u64, image.fingerprint);
        Ok(pointer)
    }

    // Resolves the saved call site alone, or none when it is not a matching site in code.
    fn hinted_field<I: scan::Image + ?Sized>(
        image: &I,
        code: Range<usize>,
        site: u64,
    ) -> Option<usize> {
        let site = usize::try_from(site).ok().filter(|&site| site != 0)?;
        let end = site.checked_add(scan::SITE_LEN)?;
        if site < code.start || end > code.end {
            return None;
        }
        let found = scan::resolve_framerate_rva(image, site..end).ok()?;
        usize::try_from(found.rva).ok()
    }

    // Publishes the call site and exe fingerprint for the launcher to save as the next hint.
    fn publish(shared: &Shared, site: u64, fingerprint: u64) {
        shared.found_rva.store(site, Ordering::Relaxed);
        shared
            .found_fingerprint
            .store(fingerprint, Ordering::Release);
    }

    struct LiveImage {
        base: *const u8,
        size: usize,
    }

    impl LiveImage {
        // Returns where the memory region at an offset ends and whether it is readable.
        fn region(&self, at: usize) -> Option<(usize, bool)> {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
            let size = core::mem::size_of::<MEMORY_BASIC_INFORMATION>();
            let address = self.base.wrapping_add(at) as *const c_void;
            if unsafe { VirtualQuery(address, &mut info, size) } != size {
                return None;
            }
            let end = (info.BaseAddress as usize)
                .checked_add(info.RegionSize)?
                .checked_sub(self.base as usize)?
                .min(self.size);
            (end > at).then_some((end, is_readable(&info)))
        }
    }

    impl scan::Image for LiveImage {
        // Returns the size of the game's loaded image.
        fn len(&self) -> usize {
            self.size
        }

        // Copies live game memory, refusing any read that touches an unreadable page.
        fn read(&self, at: usize, out: &mut [u8]) -> bool {
            let Some(end) = at.checked_add(out.len()) else {
                return false;
            };
            if end > self.size {
                return false;
            }
            let mut cursor = at;
            while cursor < end {
                match self.region(cursor) {
                    Some((region_end, true)) => cursor = region_end,
                    _ => return false,
                }
            }
            unsafe { copy_volatile(self.base.add(at), out) };
            true
        }

        // Returns the next stretch of readable pages in the game's image, skipping unreadable ones.
        fn readable_run(&self, at: usize, end: usize) -> Option<Range<usize>> {
            let end = end.min(self.size);
            let mut start = at;
            loop {
                if start >= end {
                    return None;
                }
                let (region_end, readable) = self.region(start)?;
                if readable {
                    break;
                }
                start = region_end;
            }
            let mut stop = start;
            while stop < end {
                match self.region(stop) {
                    Some((region_end, true)) => stop = region_end,
                    _ => break,
                }
            }
            Some(start..stop.min(end))
        }
    }

    // Tells whether a memory region is committed, unguarded and allows reading.
    fn is_readable(info: &MEMORY_BASIC_INFORMATION) -> bool {
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && matches!(
                info.Protect & PAGE_ACCESS_MASK,
                PAGE_READONLY
                    | PAGE_READWRITE
                    | PAGE_WRITECOPY
                    | PAGE_EXECUTE_READ
                    | PAGE_EXECUTE_READWRITE
                    | PAGE_EXECUTE_WRITECOPY
            )
    }

    // Copies bytes with volatile reads so the compiler cannot skip or merge them.
    unsafe fn copy_volatile(source: *const u8, out: &mut [u8]) {
        const WORD: usize = core::mem::size_of::<usize>();
        let head = source.align_offset(WORD).min(out.len());
        for (index, slot) in out[..head].iter_mut().enumerate() {
            *slot = source.add(index).read_volatile();
        }
        let mut words = out[head..].chunks_exact_mut(WORD);
        let mut at = source.add(head);
        for slot in &mut words {
            let word = (at as *const usize).read_volatile();
            slot.copy_from_slice(&word.to_ne_bytes());
            at = at.add(WORD);
        }
        for (index, slot) in words.into_remainder().iter_mut().enumerate() {
            *slot = at.add(index).read_volatile();
        }
    }

    // Tells whether the page holding the pointer allows writing.
    unsafe fn is_writable(pointer: *const i32) -> bool {
        let mut info: MEMORY_BASIC_INFORMATION = core::mem::zeroed();
        let size = core::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        if VirtualQuery(pointer as *const c_void, &mut info, size) != size {
            return false;
        }
        matches!(
            info.Protect,
            PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
        )
    }

    // Keeps writing the wanted FPS until stopped, telling whether the session ended cleanly.
    unsafe fn hold(shared: &Shared, framerate: *mut i32, signal: Option<&Signal>) -> bool {
        let pid = GetCurrentProcessId();
        let mut focus = Focus::new(pid);
        let mut field = Field::default();
        let mut last_reset: Option<Instant> = None;

        loop {
            match command(shared, pid) {
                Command::Hold => {}
                Command::Pause => {
                    if let Some(own) = field.release(framerate.read_volatile()) {
                        framerate.write_volatile(own);
                    }
                    match paused(shared, pid, signal) {
                        Command::Hold => continue,
                        other => return other == Command::Exit,
                    }
                }
                Command::Exit => return true,
                Command::Leave => return false,
            }

            let power_save = shared.background_fps.load(Ordering::Relaxed) > 0;
            let focused = !power_save || focus.poll();
            let desired = shared.effective_fps(focused);

            let current = framerate.read_volatile();
            if field.observe(current) {
                shared.resets.fetch_add(1, Ordering::Relaxed);
                last_reset = Some(Instant::now());
            }
            if current != desired {
                framerate.write_volatile(desired);
            }
            field.hold(desired);

            wait(signal, poll_interval(focused, last_reset));
        }
    }

    // Waits while the session is paused and returns the next command that is not a pause.
    unsafe fn paused(shared: &Shared, pid: u32, signal: Option<&Signal>) -> Command {
        loop {
            match command(shared, pid) {
                Command::Pause => wait(signal, POLL_PAUSED_MS),
                other => return other,
            }
        }
    }

    #[derive(Debug, PartialEq)]
    enum Command {
        Hold,
        Pause,
        Exit,
        Leave,
    }

    // Reads what the launcher wants now, leaving when the section belongs to another launch.
    fn command(shared: &Shared, pid: u32) -> Command {
        let stop = shared.stop.load(Ordering::Acquire);
        if shared.game_pid.load(Ordering::Acquire) != pid {
            return Command::Leave;
        }
        match stop {
            STOP_NONE => Command::Hold,
            STOP_PAUSED => Command::Pause,
            _ => Command::Exit,
        }
    }

    // Waits for the launcher's signal or the interval, sleeping when there is no signal.
    unsafe fn wait(signal: Option<&Signal>, interval: u32) {
        match signal {
            Some(signal) => {
                signal.wait(interval);
            }
            None => windows_sys::Win32::System::Threading::Sleep(interval),
        }
    }

    #[derive(Default)]
    struct Field {
        held: Option<i32>,
        own: Option<i32>,
    }

    impl Field {
        // Records the game's own value and tells whether the game reset the held value.
        fn observe(&mut self, current: i32) -> bool {
            match self.held {
                None => {
                    self.own = Some(current);
                    false
                }
                Some(held) if held != current => {
                    self.own = Some(current);
                    true
                }
                Some(_) => false,
            }
        }

        // Remembers the value the stub just wrote.
        fn hold(&mut self, value: i32) {
            self.held = Some(value);
        }

        // Returns the game's own value to put back on pause, only if the field still holds ours.
        fn release(&mut self, current: i32) -> Option<i32> {
            let ours = self.held.take() == Some(current);
            self.own.filter(|&own| ours && own != current)
        }
    }

    // Returns how long to wait between writes, polling faster right after the game resets it.
    fn poll_interval(focused: bool, last_reset: Option<Instant>) -> u32 {
        if !focused {
            return POLL_BACKGROUND_MS;
        }
        match last_reset {
            Some(at) if at.elapsed() < BURST_WINDOW => POLL_BURST_MS,
            _ => POLL_ACTIVE_MS,
        }
    }

    struct Foreground {
        pid: u32,
        companion: bool,
    }

    struct Focus {
        self_pid: u32,
        focused: bool,
        away_since: Option<Instant>,
    }

    impl Focus {
        // Starts focus tracking for the game process, treated as focused.
        fn new(self_pid: u32) -> Self {
            Self {
                self_pid,
                focused: true,
                away_since: None,
            }
        }

        // Checks the foreground window and tells whether the game counts as focused.
        unsafe fn poll(&mut self) -> bool {
            let owner = foreground_window().map(|(window, pid)| Foreground {
                pid,
                companion: pid != self.self_pid && is_companion(window),
            });
            self.observe(owner, Instant::now())
        }

        // Updates focus from the foreground owner, going background only after a short delay.
        fn observe(&mut self, owner: Option<Foreground>, now: Instant) -> bool {
            match owner {
                None => {}
                Some(owner) if owner.pid == self.self_pid || owner.companion => {
                    self.away_since = None;
                    self.focused = true;
                }
                Some(_) => {
                    let away = *self.away_since.get_or_insert(now);
                    if now.duration_since(away) >= BACKGROUND_DELAY {
                        self.focused = false;
                    }
                }
            }
            self.focused
        }
    }

    // Returns the foreground window and its process id, or none when there is none.
    unsafe fn foreground_window() -> Option<(HWND, u32)> {
        let window: HWND = GetForegroundWindow();
        if window.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, &mut pid);
        (pid != 0).then_some((window, pid))
    }

    // Tells whether the window is the overlay's companion drawer, judged by its title.
    unsafe fn is_companion(window: HWND) -> bool {
        let mut buffer = [0u16; 32];
        let length = GetWindowTextW(window, buffer.as_mut_ptr(), buffer.len() as i32);
        length > 0 && is_companion_title(&buffer[..length as usize])
    }

    // Tells whether a window title exactly matches the companion drawer's title.
    fn is_companion_title(title: &[u16]) -> bool {
        title.iter().copied().eq(COMPANION_TITLE.encode_utf16())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const GAME: u32 = 100;
        const OTHER: u32 = 200;

        fn owner(pid: u32, companion: bool) -> Option<Foreground> {
            Some(Foreground { pid, companion })
        }

        #[test]
        fn other_window_backgrounds_after_delay() {
            let mut focus = Focus::new(GAME);
            let start = Instant::now();
            assert!(focus.observe(owner(OTHER, false), start));
            assert!(!focus.observe(owner(OTHER, false), start + BACKGROUND_DELAY));
            assert!(focus.observe(owner(GAME, false), start + BACKGROUND_DELAY * 2));
        }

        #[test]
        fn companion_window_keeps_focus() {
            let mut focus = Focus::new(GAME);
            let start = Instant::now();
            assert!(focus.observe(owner(OTHER, true), start));
            assert!(focus.observe(owner(OTHER, true), start + BACKGROUND_DELAY * 5));
        }

        #[test]
        fn companion_resets_away_timer() {
            let mut focus = Focus::new(GAME);
            let start = Instant::now();
            focus.observe(owner(OTHER, false), start);
            focus.observe(owner(OTHER, true), start + BACKGROUND_DELAY / 2);
            assert!(focus.observe(owner(OTHER, false), start + BACKGROUND_DELAY));
        }

        #[test]
        fn live_image_skips_and_refuses_unreadable_pages() {
            use crate::fps::scan::Image;
            use windows_sys::Win32::System::Memory::{
                VirtualAlloc, VirtualFree, VirtualProtect, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS,
            };

            const PAGE: usize = 4096;
            unsafe {
                let base = VirtualAlloc(
                    core::ptr::null(),
                    PAGE * 3,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                ) as *mut u8;
                assert!(!base.is_null());
                for index in 0..PAGE * 3 {
                    base.add(index).write(index as u8);
                }
                let mut old = 0u32;
                let middle = base.add(PAGE) as *const c_void;
                assert_ne!(VirtualProtect(middle, PAGE, PAGE_NOACCESS, &mut old), 0);

                let live = LiveImage {
                    base,
                    size: PAGE * 3,
                };
                assert_eq!(live.readable_run(0, PAGE * 3), Some(0..PAGE));
                assert_eq!(live.readable_run(PAGE, PAGE * 3), Some(PAGE * 2..PAGE * 3));
                assert_eq!(live.readable_run(PAGE + 8, PAGE * 2), None);

                let mut four = [0u8; 4];
                assert!(!live.read(PAGE - 2, &mut four));
                assert!(!live.read(PAGE * 3 - 2, &mut four));
                assert!(live.read(PAGE * 2 + 1, &mut four));
                assert_eq!(four, [1, 2, 3, 4]);

                let mut odd = [0u8; 37];
                assert!(live.read(3, &mut odd));
                assert!(odd.iter().enumerate().all(|(i, &b)| b == (i + 3) as u8));

                VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
            }
        }

        const SITE: usize = 0x40;
        const FIELD: usize = 0x300;

        fn branch(image: &mut [u8], at: usize, opcode: u8, target: usize) {
            image[at] = opcode;
            let rel = target as i64 - (at as i64 + 5);
            image[at + 1..at + 5].copy_from_slice(&(rel as i32).to_le_bytes());
        }

        fn put_site(image: &mut [u8], site: usize, thunk: usize, mov: usize, field: usize) {
            image[site..site + 5].copy_from_slice(&[0xB9, 0x3C, 0x00, 0x00, 0x00]);
            branch(image, site + 5, 0xE8, thunk);
            branch(image, thunk, 0xE9, mov);
            image[mov..mov + 3].copy_from_slice(&[0x48, 0x89, 0x05]);
            let rel = field as i64 - (mov as i64 + 7);
            image[mov + 3..mov + 7].copy_from_slice(&(rel as i32).to_le_bytes());
        }

        fn image_with_site() -> Vec<u8> {
            let mut image = vec![0u8; 0x400];
            put_site(&mut image, SITE, 0x100, 0x180, FIELD);
            image
        }

        #[test]
        fn hinted_site_in_code_resolves_to_its_field() {
            let image = image_with_site();
            assert_eq!(hinted_field(&image[..], 0..0x400, SITE as u64), Some(FIELD));
            assert_eq!(
                hinted_field(&image[..], SITE..SITE + scan::SITE_LEN, SITE as u64),
                Some(FIELD)
            );
        }

        #[test]
        fn hints_that_are_not_a_call_site_in_code_are_refused() {
            let image = image_with_site();
            assert_eq!(hinted_field(&image[..], 0..0x400, FIELD as u64), None);
            assert_eq!(hinted_field(&image[..], 0..0x400, 0x100), None);
            assert_eq!(hinted_field(&image[..], 0..0x400, SITE as u64 + 1), None);
            assert_eq!(hinted_field(&image[..], 0..0x400, 0), None);
            assert_eq!(hinted_field(&image[..], 0..0x400, u64::MAX), None);
            assert_eq!(hinted_field(&image[..], 0x80..0x400, SITE as u64), None);
            assert_eq!(
                hinted_field(&image[..], 0..SITE + scan::SITE_LEN - 1, SITE as u64),
                None
            );
        }

        #[test]
        fn scanned_site_is_accepted_as_the_next_hint() {
            let mut image = image_with_site();
            put_site(&mut image, 0x10, 0x110, 0x1C0, 0x310);
            put_site(&mut image, 0x60, 0x120, 0x1A0, FIELD);
            let found = scan::resolve_framerate_rva(&image[..], 0..0x400).expect("resolve the field");
            assert_eq!((found.rva as usize, found.site as usize), (FIELD, SITE));
            assert_eq!(
                hinted_field(&image[..], 0..0x400, found.site as u64),
                Some(FIELD)
            );
        }

        #[test]
        fn pause_puts_back_the_games_own_value() {
            let mut field = Field::default();
            assert!(!field.observe(60));
            field.hold(120);
            assert!(!field.observe(120));
            field.hold(120);
            assert_eq!(field.release(120), Some(60));

            assert!(!field.observe(60));
            field.hold(144);
            assert_eq!(field.release(144), Some(60));
        }

        #[test]
        fn a_reset_by_the_game_becomes_its_own_value() {
            let mut field = Field::default();
            field.observe(60);
            field.hold(120);
            assert!(field.observe(30));
            field.hold(120);
            assert_eq!(field.release(120), Some(30));
        }

        #[test]
        fn pause_leaves_a_value_the_game_wrote_since_the_last_poll() {
            let mut field = Field::default();
            field.observe(60);
            field.hold(120);
            assert_eq!(field.release(45), None);
        }

        #[test]
        fn pause_before_the_first_poll_writes_nothing() {
            let mut field = Field::default();
            assert_eq!(field.release(60), None);
            field.observe(120);
            field.hold(120);
            assert_eq!(field.release(120), None);
        }

        fn section_for(pid: u32) -> Box<Shared> {
            let shared: Box<Shared> = Box::new(unsafe { core::mem::zeroed() });
            shared.initialize();
            shared.game_pid.store(pid, Ordering::Release);
            shared
        }

        #[test]
        fn the_stub_follows_its_own_sessions_stop() {
            use crate::fps::shared::STOP_ENDED;

            let shared = section_for(GAME);
            assert_eq!(command(&shared, GAME), Command::Hold);
            shared.stop.store(STOP_PAUSED, Ordering::Release);
            assert_eq!(command(&shared, GAME), Command::Pause);
            shared.stop.store(STOP_NONE, Ordering::Release);
            assert_eq!(command(&shared, GAME), Command::Hold);
            shared.stop.store(STOP_ENDED, Ordering::Release);
            assert_eq!(command(&shared, GAME), Command::Exit);
        }

        #[test]
        fn a_paused_stub_leaves_when_another_launch_takes_the_section() {
            let shared = section_for(GAME);
            shared.stop.store(STOP_PAUSED, Ordering::Release);

            shared.initialize();
            assert_eq!(command(&shared, GAME), Command::Leave);
            shared.game_pid.store(OTHER, Ordering::Release);
            assert_eq!(command(&shared, GAME), Command::Leave);
            shared.stop.store(STOP_PAUSED, Ordering::Release);
            assert_eq!(command(&shared, GAME), Command::Leave);
            assert_eq!(command(&shared, OTHER), Command::Pause);
        }

        #[test]
        fn companion_title_is_exact() {
            let title: Vec<u16> = COMPANION_TITLE.encode_utf16().collect();
            assert!(is_companion_title(&title));
            assert!(!is_companion_title(&title[..title.len() - 1]));
            let longer: Vec<u16> = "Peebify Overlay 2".encode_utf16().collect();
            assert!(!is_companion_title(&longer));
            assert!(!is_companion_title(&[]));
        }
    }
}

#[cfg(windows)]
pub mod section {
    use core::sync::atomic::Ordering;

    pub use crate::common::section::Signal;

    use super::shared::Shared;

    pub type SectionView = crate::common::section::SectionView<Shared>;

    // Stores the target and background frame rates in the shared section for the stub to read.
    pub fn publish_settings(section: &SectionView, target_fps: i32, background_fps: i32) {
        let shared = section.shared();
        shared.target_fps.store(target_fps, Ordering::Relaxed);
        shared
            .background_fps
            .store(background_fps, Ordering::Relaxed);
    }
}
