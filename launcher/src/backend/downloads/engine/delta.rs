// ------------ Patch Updates ------------
// An update can skip downloading a file by reusing an installed copy under another name or by patching old files.
// Both are only optimisations: a file goes in once it matches its entry, and any failure falls back to the download.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use peebify_transfer::control::Control;
use peebify_transfer::part::{discard_part, with_suffix};
use peebify_transfer::progress::gib;

use crate::backend::system::fs_util::{
    checksum_file, checksum_matches, finalize_replace, manifest_key, remove_empty_parents, safe_join, CANCELLED_MSG,
};
use crate::backend::system::host;
use super::cleanup::{behind_link, never_moved, remove_base, spelled_as};
use super::install::Steps;
use super::sizes_on_disk;
use super::super::manifest::{Base, Delta, Entry, Hash, Manifest, PatchFile, PatchJob, Patched};
use super::super::validator::{on_disk_stamp, Hashed, Record, RecordEntry, Triage, PATCH_SUFFIX, PENDING_SUFFIX, STAGED_SUFFIX};

const ABORTED: &str = "Download aborted by user.";
const SMALL_DELTA_BYTES: u64 = 64 << 20;
const DELTA_LANES: u32 = 4;
const COPY_BUFFER: usize = 1 << 20;

#[derive(Default)]
pub(super) struct Patching {
    pub(super) fetch: Vec<Entry>,
    pub(super) written: Vec<PathBuf>,
    pub(super) unremoved: Vec<RecordEntry>,
    pub(super) freed_bytes: u64,
    pub(super) freed_files: u64,
}

// Returns the manifest keys of the given entries.
fn keys<'a>(files: impl IntoIterator<Item = &'a Entry>) -> HashSet<String> {
    files.into_iter().map(|file| manifest_key(&file.path)).collect()
}

// Tells whether the checksum is strong enough to match files by, MD5 or CRC64.
fn strong(hash: Hash) -> bool {
    matches!(hash, Hash::Md5(_) | Hash::Crc64(_))
}

// Fails with the abort message when the job has been cancelled.
fn check_control(control: &dyn Control) -> Result<(), String> {
    peebify_transfer::check_cancel(control, ABORTED)
}

// Tells whether two checksums are of the same kind.
fn same_kind(a: Hash, b: Hash) -> bool {
    std::mem::discriminant(&a) == std::mem::discriminant(&b)
}

// Maps each recorded file by its key, or nothing when the record is held back.
fn recorded_files(record: &Record) -> HashMap<String, &RecordEntry> {
    record.files().iter().filter(|_| !record.held()).map(|file| (manifest_key(&file.path), file)).collect()
}

// Tells whether the record vouches for the file at this size, time and checksum.
fn vouched_by(recorded: &HashMap<String, &RecordEntry>, key: &str, size: u64, hash: Hash, mtime: u64) -> bool {
    recorded
        .get(key)
        .is_some_and(|file| file.size == size && file.mtime == Some(mtime) && file.hash.eq_ignore_ascii_case(&hash.expected()))
}

// Reads the size and time of each file, leaving out those missing or behind a link.
fn plain_stamps(dir: &Path, paths: Vec<String>) -> HashMap<String, Option<(u64, u64)>> {
    let plain = |rel: &str| safe_join(dir, rel).is_ok_and(|file| !behind_link(dir, &file));
    paths.into_iter().map(|rel| (manifest_key(&rel), on_disk_stamp(dir, &rel).filter(|_| plain(&rel)))).collect()
}

// ------------ Reuse by Hash ------------
// A file the record vouches for, with the size and checksum an entry asks for, stands in for that entry's download:
// moved when the new build drops its old name, copied otherwise.
pub(super) struct Reuse {
    from: RecordEntry,
    to: Entry,
    moved: bool,
}

// Plans which fetched entries an installed file with the same size and checksum can stand in for.
pub(super) async fn plan_reuse(dir: &Path, manifest: &Manifest, record: &Record, fetch: &[Entry]) -> Vec<Reuse> {
    if record.held() || record.is_empty() || fetch.is_empty() {
        return Vec::new();
    }
    let wanted = keys(fetch);
    let kept = keys(manifest.files().chain(&manifest.listed));
    let bases: HashSet<String> = manifest.deltas.iter().flat_map(|d| d.bases.iter().map(|b| manifest_key(&b.path))).collect();
    let mut held: HashMap<(u64, String), &RecordEntry> = HashMap::new();
    for file in record.files() {
        if file.mtime.is_some() && strong(Hash::parse(&file.hash)) && !wanted.contains(&manifest_key(&file.path)) {
            held.entry((file.size, file.hash.to_lowercase())).or_insert(file);
        }
    }
    let mut pairs: Vec<(RecordEntry, Vec<Entry>)> = Vec::new();
    for entry in fetch.iter().filter(|entry| entry.size > 0 && strong(entry.hash)) {
        let Some(from) = held.get(&(entry.size, entry.hash.expected())) else {
            continue;
        };
        match pairs.iter_mut().find(|(source, _)| source.path == from.path) {
            Some((_, targets)) => targets.push(entry.clone()),
            None => pairs.push(((*from).clone(), vec![entry.clone()])),
        }
    }
    let dir = dir.to_path_buf();
    let untouched = host::spawn_blocking(move || {
        let real_dir = std::fs::canonicalize(&dir).ok();
        pairs.retain(|(from, _)| {
            let plain = |path: &PathBuf| !behind_link(&dir, path) && real_dir.as_deref().is_some_and(|real| spelled_as(real, path, &manifest_key(&from.path)));
            safe_join(&dir, &from.path).is_ok_and(|path| plain(&path)) && from.untouched(&dir)
        });
        pairs
    })
    .await
    .unwrap_or_default();
    let mut reuse = Vec::new();
    for (from, targets) in untouched {
        let key = manifest_key(&from.path);
        let droppable = !kept.contains(&key) && !bases.contains(&key) && !never_moved(&key);
        let last = targets.len() - 1;
        for (index, to) in targets.into_iter().enumerate() {
            reuse.push(Reuse { from: from.clone(), to, moved: droppable && index == last });
        }
    }
    reuse
}

// Returns the keys of the files reuse places, or only of those it moves when asked.
pub(super) fn reuse_targets(reuse: &[Reuse], moved_only: bool) -> HashSet<String> {
    reuse.iter().filter(|r| r.moved || !moved_only).map(|r| manifest_key(&r.to.path)).collect()
}

// Copies a file in large chunks and fails if it was cancelled or its size changed meanwhile.
fn copy_file(from: &Path, to: &Path, size: u64, control: &dyn Control) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("could not copy {} ({e})", from.display());
    let mut source = std::fs::File::open(from).map_err(failed)?;
    let mut target = std::fs::File::create(to).map_err(failed)?;
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut copied = 0u64;
    loop {
        check_control(control)?;
        let read = source.read(&mut buffer).map_err(failed)?;
        if read == 0 {
            break;
        }
        target.write_all(&buffer[..read]).map_err(failed)?;
        copied += read as u64;
    }
    if copied != size {
        return Err(format!("{} changed while it was copied", from.display()));
    }
    Ok(())
}

// Moves or copies the recorded file into place, failing when it is no longer the one recorded.
fn place(dir: &Path, reuse: &Reuse, control: &dyn Control) -> Result<PathBuf, String> {
    let (from, to) = (safe_join(dir, &reuse.from.path)?, safe_join(dir, &reuse.to.path)?);
    if behind_link(dir, &from) || behind_link(dir, &to) || !reuse.from.untouched(dir) {
        return Err(format!("{} is no longer the file that was recorded", reuse.from.path));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("could not create {} ({e})", parent.display()))?;
    }
    if reuse.moved {
        finalize_replace(&from, &to)?;
        remove_empty_parents(&from, dir);
    } else {
        let staged = with_suffix(&to, STAGED_SUFFIX);
        let still = || reuse.from.untouched(dir).then_some(()).ok_or_else(|| format!("{} changed while it was copied", reuse.from.path));
        let copied = copy_file(&from, &staged, reuse.from.size, control).and_then(|()| still()).and_then(|()| finalize_replace(&staged, &to));
        if copied.is_err() {
            let _ = std::fs::remove_file(&staged);
        }
        copied?;
    }
    let _ = std::fs::remove_file(with_suffix(&to, PENDING_SUFFIX));
    Ok(to)
}

// Places every planned reuse and takes those files off the fetch list, downloading any that fail instead.
async fn run_reuse<S: Steps + ?Sized>(s: &S, dir: &Path, reuse: Vec<Reuse>, patching: &mut Patching) -> Result<(), String> {
    if reuse.is_empty() {
        return Ok(());
    }
    let targets: Vec<Entry> = reuse.iter().map(|item| item.to.clone()).collect();
    s.begin_round(&targets, Some("Reusing files already installed..."));
    s.note_write();
    let (dir, control) = (dir.to_path_buf(), s.control());
    let placed = host::spawn_blocking(move || {
        let mut placed: Vec<(Reuse, PathBuf)> = Vec::new();
        for item in reuse {
            check_control(control.as_ref())?;
            match place(&dir, &item, control.as_ref()) {
                Ok(path) => placed.push((item, path)),
                Err(e) if control.is_cancelled() => return Err(e),
                Err(e) => log::warn!("{} is downloaded instead of reused: {e}.", item.to.path),
            }
        }
        Ok(placed)
    })
    .await
    .map_err(|e| format!("reuse task panicked: {e}"))??;
    if placed.is_empty() {
        return Ok(());
    }
    let done: HashSet<String> = placed.iter().map(|(item, _)| manifest_key(&item.to.path)).collect();
    let bytes: u64 = placed.iter().map(|(item, _)| item.to.size).sum();
    log::info!(
        "Reused {} file(s) the install already held under another name ({} moved), {:.2} GB not downloaded.",
        placed.len(),
        placed.iter().filter(|(item, _)| item.moved).count(),
        gib(bytes as f64)
    );
    patching.fetch.retain(|entry| !done.contains(&manifest_key(&entry.path)));
    patching.written.extend(placed.into_iter().map(|(_, path)| path));
    Ok(())
}

// ------------ Checked Up Front ------------
// Old files the patches read and patches left from an earlier run are hashed in the same Check as the file list.
// A file that check reads anyway, at the same size and kind of checksum, is left to it.

// Lists the old files the patches read and any patches already fetched, for hashing in the update's Check.
pub(super) async fn up_front(dir: &Path, manifest: &Manifest, record: &Record, triage: &Triage) -> Vec<Entry> {
    if manifest.deltas.is_empty() {
        return Vec::new();
    }
    let listed: HashMap<String, &Entry> = manifest.entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let hashing: HashMap<String, (u64, Hash)> = manifest
        .files()
        .filter(|file| file.hash != Hash::None && !file.in_place())
        .map(|file| (manifest_key(&file.path), (file.size, file.hash)))
        .filter(|(key, _)| !triage.trusted.contains(key) && !triage.stale.contains(key))
        .collect();
    let (mut bases, mut patches, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
    for delta in &manifest.deltas {
        let outputs: Option<Vec<&Entry>> = delta.outputs.iter().map(|path| listed.get(&manifest_key(path)).copied()).collect();
        let Some(outputs) = outputs.filter(|outputs| outputs.iter().all(|output| output.hash != Hash::None)) else {
            continue;
        };
        let saved: u64 = outputs.iter().filter(|output| !triage.trusted.contains(&manifest_key(&output.path))).map(|o| o.fetch_size()).sum();
        if outputs.is_empty() || delta.patch.size == 0 || delta.patch.size >= saved {
            continue;
        }
        for base in delta.bases.iter().filter(|base| base.hash != Hash::None) {
            let key = manifest_key(&base.path);
            let hashed_there = hashing.get(&key).is_some_and(|(size, hash)| *size == base.size && same_kind(*hash, base.hash));
            if !hashed_there && seen.insert(key) {
                bases.push(Entry::new(base.path.clone(), base.size, base.hash, ""));
            }
        }
        if delta.patch.hash != Hash::None {
            patches.push(delta.patch.entry(format!("{}{PATCH_SUFFIX}", outputs[0].path)));
        }
    }
    let (path, paths) = (dir.to_path_buf(), bases.iter().chain(&patches).map(|entry| entry.path.to_string()).collect());
    let stamps = host::spawn_blocking(move || plain_stamps(&path, paths)).await.unwrap_or_default();
    let on_disk = |entry: &Entry| stamps.get(&manifest_key(&entry.path)).copied().flatten().filter(|(len, _)| *len == entry.size);
    let recorded = recorded_files(record);
    bases.retain(|base| on_disk(base).is_some_and(|(_, mtime)| !vouched_by(&recorded, &manifest_key(&base.path), base.size, base.hash, mtime)));
    patches.retain(|patch| on_disk(patch).is_some());
    bases.extend(patches);
    bases
}

// ------------ Planning ------------
// A delta is used when it writes a fetched file, costs less than that fetch, and its outputs and old files check out.
// An old file accepted by its size alone is read but never removed.
pub(super) struct Planned<'a> {
    delta: &'a Delta,
    outputs: Vec<Entry>,
    wanted: Vec<bool>,
    stamps: Vec<Option<u64>>,
}

impl Planned<'_> {
    // Returns the total size of the files the patch writes.
    fn bytes(&self) -> u64 {
        self.outputs.iter().map(|output| output.size).sum()
    }

    // Returns where the patch file is downloaded to, beside its first output.
    fn patch_path(&self) -> String {
        format!("{}{PATCH_SUFFIX}", self.outputs[0].path)
    }

    // Returns the outputs the update actually wants from this patch.
    fn written(&self) -> impl Iterator<Item = &Entry> {
        self.outputs.iter().zip(&self.wanted).filter(|(_, wanted)| **wanted).map(|(output, _)| output)
    }
}

// Returns the keys of every file the planned patches write.
pub(super) fn patched_outputs(planned: &[Planned<'_>]) -> HashSet<String> {
    planned.iter().flat_map(|plan| plan.written().map(|output| manifest_key(&output.path))).collect()
}

// Picks the deltas worth using and drops those whose old files are missing or not what the patch expects.
pub(super) async fn plan<'a, S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    manifest: &'a Manifest,
    record: &Record,
    fetch: &[Entry],
    spoken_for: &HashSet<String>,
    hashed: &Hashed,
) -> Result<Vec<Planned<'a>>, String> {
    if manifest.deltas.is_empty() || fetch.is_empty() {
        return Ok(Vec::new());
    }
    let listed: HashMap<String, &Entry> = manifest.entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let costs: HashMap<String, u64> =
        fetch.iter().map(|entry| (manifest_key(&entry.path), entry.fetch_size())).filter(|(key, _)| !spoken_for.contains(key)).collect();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut planned: Vec<Planned<'a>> = Vec::new();
    let mut unusable = 0usize;
    for delta in &manifest.deltas {
        let output_keys: Vec<String> = delta.outputs.iter().map(|path| manifest_key(path)).collect();
        let saved: u64 = output_keys.iter().filter_map(|key| costs.get(key)).sum();
        if saved == 0 {
            continue;
        }
        let outputs: Vec<Entry> = output_keys.iter().filter_map(|key| listed.get(key).map(|entry| (*entry).clone())).collect();
        let sound = outputs.len() == delta.outputs.len()
            && outputs.iter().all(|output| output.hash != Hash::None)
            && output_keys.iter().all(|key| !claimed.contains(key));
        if !sound || delta.patch.size == 0 || delta.patch.size >= saved {
            unusable += 1;
            continue;
        }
        claimed.extend(output_keys.iter().cloned());
        let wanted = output_keys.iter().map(|key| costs.contains_key(key)).collect();
        planned.push(Planned { delta, outputs, wanted, stamps: Vec::new() });
    }
    if unusable > 0 {
        log::info!("{unusable} patch(es) are not used: they save nothing, or the file list cannot check what they write.");
    }
    if planned.is_empty() {
        return Ok(planned);
    }

    let bases: Vec<String> = planned.iter().flat_map(|plan| plan.delta.bases.iter().map(|b| b.path.to_string())).collect();
    let path = dir.to_path_buf();
    let stamps: HashMap<String, Option<(u64, u64)>> = host::spawn_blocking(move || plain_stamps(&path, bases))
        .await
        .map_err(|e| format!("patch planning task panicked: {e}"))?;
    let recorded = recorded_files(record);
    let mut unsure: HashMap<String, Entry> = HashMap::new();
    let mut absent: HashSet<String> = HashSet::new();
    for base in planned.iter().flat_map(|plan| &plan.delta.bases) {
        let key = manifest_key(&base.path);
        match stamps.get(&key).copied().flatten() {
            Some((len, mtime)) if len == base.size => {
                if base.hash == Hash::None || vouched_by(&recorded, &key, base.size, base.hash, mtime) {
                    continue;
                }
                match hashed.knows(&key, Some((len, mtime)), base.hash) {
                    Some(true) => {}
                    Some(false) => {
                        absent.insert(key);
                    }
                    None => {
                        unsure.entry(key).or_insert_with(|| Entry::new(base.path.clone(), base.size, base.hash, ""));
                    }
                }
            }
            _ => {
                absent.insert(key);
            }
        }
    }
    let unsure: Vec<Entry> = unsure.into_values().collect();
    if !unsure.is_empty() {
        log::info!("Checking {} installed file(s) the patches are made for...", unsure.len());
        let differing = s.check(dir, unsure, "Checking the files to patch...", false).await?.invalid;
        absent.extend(keys(&differing));
    }
    let before = planned.len();
    planned.retain(|plan| plan.delta.bases.iter().all(|base| !absent.contains(&manifest_key(&base.path))));
    if planned.len() < before {
        log::info!(
            "{} patch(es) do not fit the installed files, so the files they cover are downloaded in full.",
            before - planned.len()
        );
    }
    for plan in &mut planned {
        let proven = |base: &Base| stamps.get(&manifest_key(&base.path)).copied().flatten().filter(|_| base.hash != Hash::None);
        plan.stamps = plan.delta.bases.iter().map(|base| proven(base).map(|(_, mtime)| mtime)).collect();
    }
    Ok(planned)
}

// Returns the room patching needs: growth plus one big patch or the small ones run together.
pub(super) fn delta_bytes(deltas: &[(u64, u64, bool)]) -> u64 {
    let growth: u64 = deltas.iter().map(|(growth, _, _)| growth).sum();
    let alone = deltas.iter().filter(|(_, _, small)| !small).map(|(_, staged, _)| *staged).max().unwrap_or(0);
    let mut small: Vec<u64> = deltas.iter().filter(|(_, _, small)| *small).map(|(_, staged, _)| *staged).collect();
    small.sort_unstable_by(|a, b| b.cmp(a));
    let together: u64 = small.iter().take(DELTA_LANES as usize).sum();
    growth.saturating_add(alone.max(together))
}

// Returns the disk space the planned patches need, the patch files included.
pub(super) async fn patch_room(dir: &Path, planned: &[Planned<'_>]) -> u64 {
    let patches: u64 = planned.iter().map(|plan| plan.delta.patch.size).sum();
    let outputs: Vec<Vec<(String, u64)>> =
        planned.iter().map(|plan| plan.outputs.iter().map(|output| (output.path.to_string(), output.size)).collect()).collect();
    let dir = dir.to_path_buf();
    let deltas = host::spawn_blocking(move || {
        let sized = |listed: &Vec<(String, u64)>| {
            let sizes = sizes_on_disk(&dir, listed);
            let growth = sizes.iter().map(|(size, on_disk)| size.saturating_sub(*on_disk)).sum();
            let staged: u64 = sizes.iter().map(|(size, on_disk)| (*size).min(*on_disk)).sum();
            let small = listed.iter().map(|(_, size)| size).sum::<u64>() <= SMALL_DELTA_BYTES;
            (growth, staged, small)
        };
        outputs.iter().map(sized).collect::<Vec<(u64, u64, bool)>>()
    })
    .await
    .unwrap_or_default();
    patches.saturating_add(delta_bytes(&deltas))
}

// ------------ Applying ------------
// Patches are fetched as one download, then applied a few small ones at a time or a large one alone.
// Each output is proven against its entry before it replaces the old file, and a failure leaves it to the download.
enum Fail {
    Stopped(String),
    Fallback(String),
}

struct Meter {
    tick: Arc<dyn Fn(u64) + Send + Sync>,
    size: u64,
    done: AtomicU64,
}

impl Meter {
    // Creates a meter that reports progress up to the given size through the tick.
    fn new(tick: &Arc<dyn Fn(u64) + Send + Sync>, size: u64) -> Arc<Self> {
        Arc::new(Self { tick: Arc::clone(tick), size, done: AtomicU64::new(0) })
    }

    // Adds bytes to the meter, never reporting more than its size in total.
    fn add(&self, bytes: u64) {
        let before = self.done.fetch_add(bytes, Ordering::Relaxed).min(self.size);
        (self.tick)(bytes.min(self.size - before));
    }

    // Reports whatever the meter has not reported yet, so it ends full.
    fn fill(&self) {
        self.add(self.size);
    }
}

#[derive(Default)]
struct Applied {
    swapped: Vec<usize>,
    complete: bool,
}

// Returns the staging path a patched file is written to beside its final place.
fn staged_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    Ok(with_suffix(&safe_join(dir, rel)?, STAGED_SUFFIX))
}

// Checks every patched output's size and checksum, stopping on cancel and falling back on a mismatch.
fn verify_outputs(job: &PatchJob, patched: &Patched, checking: &Meter) -> Result<(), Fail> {
    for (index, output) in job.outputs.iter().enumerate() {
        let on_disk = std::fs::metadata(&output.path).map(|meta| meta.len()).ok();
        if on_disk != Some(output.size) {
            return Err(Fail::Fallback(format!("the patched {} is not the size the file list gives", output.rel)));
        }
        if patched.hashes.get(index).copied().flatten() == Some(output.hash) {
            checking.add(output.size);
            continue;
        }
        let expected = output.hash.expected();
        let hashed = checksum_file(&output.path, &expected, &mut || job.check().is_err(), &mut |read| checking.add(read));
        match hashed {
            Ok(actual) if checksum_matches(&expected, &actual) => {}
            Ok(_) => return Err(Fail::Fallback(format!("the patched {} does not match its checksum", output.rel))),
            Err(e) if e == CANCELLED_MSG => return Err(Fail::Stopped(ABORTED.to_string())),
            Err(e) => return Err(Fail::Fallback(e)),
        }
    }
    Ok(())
}

// Swaps the wanted outputs into place in order and stops swapping after the first one that fails.
fn swap_outputs(dir: &Path, job: &PatchJob, wanted: &[bool]) -> Applied {
    let mut applied = Applied { complete: true, ..Applied::default() };
    for (index, output) in job.outputs.iter().enumerate() {
        let swapped = wanted[index] && applied.complete && {
            let placed = safe_join(dir, &output.rel).and_then(|dest| finalize_replace(&output.path, &dest).map(|()| dest));
            match placed {
                Ok(dest) => {
                    let _ = std::fs::remove_file(with_suffix(&dest, PENDING_SUFFIX));
                    true
                }
                Err(e) => {
                    log::warn!("The patched {} could not be put in place, so it is downloaded instead: {e}", output.rel);
                    false
                }
            }
        };
        if swapped {
            applied.swapped.push(index);
        } else {
            applied.complete &= !wanted[index];
            let _ = std::fs::remove_file(&output.path);
        }
    }
    applied
}

// Applies one patch into staged files, proves them and swaps the wanted ones into place.
async fn apply_one<S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    plan: &Planned<'_>,
    tick: &Arc<dyn Fn(u64) + Send + Sync>,
) -> Result<Applied, Fail> {
    let control = s.control();
    peebify_transfer::wait_while_paused(control.as_ref()).await;
    if s.cancelled() {
        return Err(Fail::Stopped(ABORTED.to_string()));
    }
    let (mut bases, mut outputs) = (Vec::new(), Vec::new());
    for base in &plan.delta.bases {
        let path = safe_join(dir, &base.path).map_err(Fail::Fallback)?;
        bases.push(PatchFile { rel: base.path.clone(), path, size: base.size, hash: base.hash });
    }
    for output in &plan.outputs {
        let path = staged_path(dir, &output.path).map_err(Fail::Fallback)?;
        let _ = std::fs::remove_file(&path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Fail::Fallback(format!("could not create {} ({e})", parent.display())))?;
        }
        outputs.push(PatchFile { rel: output.path.clone(), path, size: output.size, hash: output.hash });
    }
    let (writing, checking) = (Meter::new(tick, plan.bytes()), Meter::new(tick, plan.bytes()));
    let progress: Arc<dyn Fn(u64) + Send + Sync> = {
        let (writing, disk) = (Arc::clone(&writing), s.disk_writes());
        Arc::new(move |bytes| {
            disk(bytes);
            writing.add(bytes);
        })
    };
    let patch = safe_join(dir, &plan.patch_path()).map_err(Fail::Fallback)?;
    let job = PatchJob { patch, bases, outputs, control, progress };
    let discard = |job: &PatchJob| job.outputs.iter().for_each(|output| drop(std::fs::remove_file(&output.path)));

    let patched = plan.delta.apply.apply(&job).await;
    writing.fill();
    let patched = match patched {
        _ if s.cancelled() => {
            discard(&job);
            return Err(Fail::Stopped(ABORTED.to_string()));
        }
        Err(e) => {
            discard(&job);
            checking.fill();
            return Err(Fail::Fallback(e));
        }
        Ok(patched) => patched,
    };
    let (dir, wanted, job) = (dir.to_path_buf(), plan.wanted.clone(), job.clone());
    s.note_write();
    host::spawn_blocking(move || {
        let verified = verify_outputs(&job, &patched, &checking);
        checking.fill();
        if verified.is_err() {
            job.outputs.iter().for_each(|output| drop(std::fs::remove_file(&output.path)));
        }
        verified.map(|()| swap_outputs(&dir, &job, &wanted))
    })
    .await
    .map_err(|e| Fail::Fallback(format!("patch task panicked: {e}")))?
}

// Returns the keys of patches already on disk that are missing, the wrong size or fail their checksum.
async fn damaged_patches<S: Steps + ?Sized>(s: &S, dir: &Path, planned: &[Planned<'_>], hashed: &Hashed) -> Result<HashSet<String>, String> {
    let patches: Vec<Entry> =
        planned.iter().map(|plan| plan.delta.patch.entry(plan.patch_path())).filter(|patch| patch.hash != Hash::None).collect();
    if patches.is_empty() {
        return Ok(HashSet::new());
    }
    let (path, paths) = (dir.to_path_buf(), patches.iter().map(|patch| patch.path.to_string()).collect());
    let stamps = host::spawn_blocking(move || plain_stamps(&path, paths)).await.map_err(|e| format!("patch check task panicked: {e}"))?;
    let (mut damaged, mut unsure) = (HashSet::new(), Vec::new());
    for patch in patches {
        let key = manifest_key(&patch.path);
        let Some(stamp) = stamps.get(&key).copied().flatten().filter(|(len, _)| *len == patch.size) else {
            damaged.insert(key);
            continue;
        };
        match hashed.knows(&key, Some(stamp), patch.hash) {
            Some(true) => {}
            Some(false) => {
                damaged.insert(key);
            }
            None => unsure.push(patch),
        }
    }
    if !unsure.is_empty() {
        damaged.extend(keys(&s.check(dir, unsure, "Checking the patches already fetched...", false).await?.invalid));
    }
    Ok(damaged)
}

// Reuses installed files, fetches and applies the patches, and returns what is still left to download.
pub(super) async fn run<S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    manifest: &Manifest,
    reuse: Vec<Reuse>,
    planned: Vec<Planned<'_>>,
    fetch: Vec<Entry>,
    hashed: &Hashed,
) -> Result<Patching, String> {
    let mut patching = Patching { fetch, ..Patching::default() };
    let damaged = damaged_patches(s, dir, &planned, hashed).await?;
    run_reuse(s, dir, reuse, &mut patching).await?;
    let still: HashSet<String> = keys(&patching.fetch);
    let planned: Vec<Planned<'_>> = planned.into_iter().filter(|plan| plan.written().any(|o| still.contains(&manifest_key(&o.path)))).collect();
    if planned.is_empty() {
        return Ok(patching);
    }

    let patches: Vec<Entry> = planned.iter().map(|plan| plan.delta.patch.entry(plan.patch_path())).collect();
    let staged = |patch: &Entry| safe_join(dir, &patch.path).ok().and_then(|path| std::fs::metadata(path).ok()).is_some_and(|meta| meta.len() == patch.size);
    let missing: Vec<Entry> = patches.iter().filter(|patch| !staged(patch) || damaged.contains(&manifest_key(&patch.path))).cloned().collect();
    let covered = patched_outputs(&planned);
    let rest: u64 = patching.fetch.iter().filter(|entry| !covered.contains(&manifest_key(&entry.path))).map(Entry::fetch_size).sum();
    let (fetching, writing): (u64, u64) = (missing.iter().map(|patch| patch.size).sum(), planned.iter().map(Planned::bytes).sum());
    let share = |done: u64| done as f64 / (fetching + writing + rest).max(1) as f64 * 100.0;
    if !missing.is_empty() {
        s.stage_round(share(fetching));
        log::info!(
            "Fetching {} patch(es), {:.2} GB, for files that would take {:.2} GB to download.",
            missing.len(),
            gib(fetching as f64),
            gib(writing as f64)
        );
        s.begin_round(&missing, None);
        if let Err(e) = s.fetch(missing, dir).await {
            if s.cancelled() {
                return Err(e);
            }
            log::warn!("Not every patch could be fetched ({e}); the files they cover are downloaded in full.");
        }
    }
    let ready: Vec<&Planned<'_>> = planned.iter().zip(&patches).filter(|(_, patch)| staged(patch)).map(|(plan, _)| plan).collect();
    if ready.is_empty() {
        s.stage_round(100.0);
        return Ok(patching);
    }
    s.stage_round(share(fetching + writing));

    let tick = s.patching(ready.iter().map(|plan| plan.bytes() * 2).sum(), ready.iter().map(|plan| plan.outputs.len()).sum());
    let lanes = tokio::sync::Semaphore::new(DELTA_LANES as usize);
    let results = futures::future::join_all(ready.iter().map(|plan| {
        let (lanes, tick) = (&lanes, &tick);
        async move {
            let width = if plan.bytes() <= SMALL_DELTA_BYTES { 1 } else { DELTA_LANES };
            let _lane = lanes.acquire_many(width).await;
            apply_one(s, dir, plan, tick).await
        }
    }))
    .await;

    let kept = keys(manifest.files().chain(&manifest.listed));
    let (mut done, mut fell_back) = (HashSet::new(), 0usize);
    let mut spent: Vec<RecordEntry> = Vec::new();
    let mut stopped = None;
    for (plan, result) in ready.iter().zip(results) {
        match result {
            Ok(applied) => {
                for index in &applied.swapped {
                    let output = &plan.outputs[*index];
                    done.insert(manifest_key(&output.path));
                    patching.written.extend(safe_join(dir, &output.path).ok());
                }
                if applied.complete {
                    let bases = plan.delta.bases.iter().zip(&plan.stamps);
                    spent.extend(bases.map(|(b, mtime)| RecordEntry { path: b.path.to_string(), size: b.size, hash: b.hash.expected(), mtime: *mtime }));
                } else {
                    fell_back += 1;
                }
            }
            Err(Fail::Stopped(e)) => stopped = Some(e),
            Err(Fail::Fallback(e)) => {
                fell_back += 1;
                log::warn!("The patch for {} was not used, so the file is downloaded in full: {e}", plan.outputs[0].path);
            }
        }
    }
    if let Some(e) = stopped {
        return Err(e);
    }
    for patch in &patches {
        if let Ok(path) = safe_join(dir, &patch.path) {
            let _ = std::fs::remove_file(&path);
            discard_part(&path);
        }
    }
    log::info!(
        "Patched {} file(s); {} patch(es) of {} fell back to a full download.",
        done.len(),
        fell_back + planned.len() - ready.len(),
        planned.len()
    );
    patching.fetch.retain(|entry| !done.contains(&manifest_key(&entry.path)));

    let mut once = HashSet::new();
    spent.retain(|base| !kept.contains(&manifest_key(&base.path)) && base.mtime.is_some() && once.insert(manifest_key(&base.path)));
    if !spent.is_empty() {
        let (dir, playing) = (dir.to_path_buf(), crate::backend::system::http::shared_transfer().is_playing());
        let removed = host::spawn_blocking(move || {
            let (mut freed, mut unremoved) = ((0u64, 0u64), Vec::new());
            for base in &spent {
                match remove_base(&dir, base, &kept, playing) {
                    Ok(bytes) => freed = (freed.0 + bytes, freed.1 + 1),
                    Err(retry) => unremoved.extend(retry),
                }
            }
            (freed, unremoved)
        })
        .await
        .map_err(|e| format!("patch clean-up task panicked: {e}"))?;
        ((patching.freed_bytes, patching.freed_files), patching.unremoved) = removed;
    }
    s.stage_round(100.0);
    Ok(patching)
}

#[cfg(test)]
mod tests;
