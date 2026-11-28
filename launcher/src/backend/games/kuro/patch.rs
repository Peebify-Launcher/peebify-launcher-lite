// ------------ Kuro Patch Updates ------------
// Updates installed packs with Kuro's krpdiff patches where offered, and names the files an update leaves behind.
// Wuthering Waves patches from the last two versions of a pack; Punishing: Gray Raven ships only whole files.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use peebify_transfer::krdiff::{self, Info, KrFile};
use serde_json::Value;

use crate::backend::downloads::engine::combine_url;
use crate::backend::downloads::manifest::{
    json_u64, Base, Delta, Entry, Hash, Leftover, Manifest, Patch, PatchFile, PatchJob, Patched, Patcher,
};
use crate::backend::system::fs_util::{json_version, manifest_key};
use crate::backend::system::host;
use super::{cdn_urls, fetch_checked_index, index_list, live_channel, Bundle, PACK_RECORD_DIR};

const PATCH_EXT: &str = ".krpdiff";

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Cleanup {
    pub(super) deletes: Vec<Leftover>,
    pub(super) later: Vec<Offered>,
    pub(super) cdns: Vec<String>,
    pub(super) others: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Offered {
    pub(super) index_file: String,
    pub(super) md5: String,
}

pub(super) struct Planned {
    pub(super) deltas: Vec<Delta>,
    pub(super) cleanup: Cleanup,
}

pub(super) struct PackOffer<'a> {
    pub(super) name: String,
    pub(super) config: &'a Value,
    pub(super) installed: Option<String>,
}

// ------------ Choosing a Patch ------------
// A pack patches from the version it is at: a patchConfig entry for that version that names the disk space its patch
// needs is a real binary patch, and one without is only the list of whole files that changed since.
#[derive(Debug, PartialEq)]
pub(super) enum Offer<'a> {
    Patches(&'a Value),
    Files(&'a Value),
    Nothing,
}

// Tells whether two versions match once trailing zero parts are dropped, never for an empty one.
pub(super) fn same_version(a: &str, b: &str) -> bool {
    let trimmed = |v: &str| {
        let mut parts: Vec<&str> = v.trim().split('.').collect();
        while parts.len() > 1 && parts.last().is_some_and(|p| p.chars().all(|c| c == '0')) {
            parts.pop();
        }
        parts.join(".")
    };
    !a.trim().is_empty() && trimmed(a) == trimmed(b)
}

// Returns the binary patch or changed-file list offered from the installed version, or Nothing.
pub(super) fn offer<'a>(config: &'a Value, installed: &str) -> Offer<'a> {
    let mut files = None;
    for entry in config["patchConfig"].as_array().into_iter().flatten() {
        let from = entry.get("version").and_then(json_version).unwrap_or_default();
        let indexed = entry["indexFile"].as_str().is_some_and(|index| !index.trim().is_empty());
        if !indexed || !same_version(&from, installed) {
            continue;
        }
        if json_u64(entry["ext"].get("requiredDiskSpace")).is_some_and(|room| room > 0) {
            return Offer::Patches(entry);
        }
        files.get_or_insert(entry);
    }
    files.map_or(Offer::Nothing, Offer::Files)
}

// Reads a pack's installed version from its pack record, or None when missing or for another pack.
pub(super) fn pack_version(dir: &Path, pack: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(PACK_RECORD_DIR).join(format!("{pack}.json"))).ok()?;
    let record: Value = serde_json::from_str(&text).ok()?;
    let named = record.get("packName").and_then(Value::as_str).is_none_or(|name| name == pack);
    record.get("version").and_then(json_version).filter(|_| named)
}

// Returns the CDNs and each pack to patch with its installed version, for a quality or the live channel.
pub(super) fn packs<'a>(
    game_config: &'a Value,
    bundle: Option<&Bundle>,
    dir: &Path,
    installed: Option<&str>,
) -> (Vec<String>, Vec<PackOffer<'a>>) {
    match bundle {
        Some(bundle) => {
            let packs = bundle
                .packs
                .iter()
                .map(|pack| PackOffer {
                    name: pack.clone(),
                    config: &game_config["resourcePacks"][pack.as_str()],
                    installed: pack_version(dir, pack),
                })
                .collect();
            (bundle.cdns.clone(), packs)
        }
        None => match live_channel(game_config) {
            Ok(channel) => {
                let pack = PackOffer {
                    name: super::LIVE_CHANNEL.to_string(),
                    config: &channel["config"],
                    installed: installed.map(str::to_string),
                };
                (cdn_urls(channel), vec![pack])
            }
            Err(_) => (Vec::new(), Vec::new()),
        },
    }
}

// ------------ Planning ------------
// Each group of a patch index becomes one delta when the full file list agrees with every file it writes; anything
// else stays a whole-file download. A failed fetch only costs the patches.

// Plans the patches each outdated pack offers and what they delete, downloading whole files otherwise.
pub(super) async fn plan(name: &str, cdns: &[String], packs: &[PackOffer<'_>], manifest: &Manifest) -> Planned {
    let mut planned = Planned { deltas: Vec::new(), cleanup: Cleanup { cdns: cdns.to_vec(), ..Cleanup::default() } };
    for pack in packs {
        let Some(installed) = pack.installed.as_deref() else {
            continue;
        };
        if same_version(installed, &manifest.version) {
            continue;
        }
        let entry = match offer(pack.config, installed) {
            Offer::Patches(entry) => entry,
            Offer::Files(entry) => {
                let index_file = entry["indexFile"].as_str().unwrap_or_default().trim().to_string();
                let md5 = entry["indexFileMd5"].as_str().unwrap_or_default().to_string();
                planned.cleanup.later.push(Offered { index_file, md5 });
                log::info!("{name}: the {} pack has no patch from {installed}, so it downloads whole files.", pack.name);
                continue;
            }
            Offer::Nothing => {
                log::info!("{name}: the {} pack offers nothing from {installed}, so it downloads whole files.", pack.name);
                continue;
            }
        };
        let index_file = entry["indexFile"].as_str().unwrap_or_default().trim();
        let md5 = entry["indexFileMd5"].as_str();
        let (cdn, index) = match fetch_checked_index(name, cdns, index_file, md5).await {
            Ok(found) => found,
            Err(e) => {
                log::warn!("{name}: the {} patch list from {installed} could not be read, so it downloads whole files: {e}", pack.name);
                continue;
            }
        };
        let base = combine_url(&cdns[cdn], entry["baseUrl"].as_str().unwrap_or_default());
        let (deltas, refused) = group_deltas(&index, &base, &manifest.entries);
        let bytes: u64 = deltas.iter().map(|delta| delta.patch.size).sum();
        log::info!(
            "{name}: the {} pack patches from {installed} with {} patch(es), {:.2} GB{}.",
            pack.name,
            deltas.len(),
            bytes as f64 / 1e9,
            if refused > 0 { format!("; {refused} group(s) download whole files") } else { String::new() }
        );
        planned.deltas.extend(deltas);
        planned.cleanup.deletes.extend(delete_leftovers(&index));
    }
    planned
}

// Returns a listed file's MD5, or None when it is missing or not an MD5.
fn md5_of(value: &Value) -> Option<Hash> {
    Some(Hash::parse(value["md5"].as_str()?)).filter(|hash| matches!(hash, Hash::Md5(_)))
}

// Returns a listed file's path, size and MD5, or None when any is missing.
fn listed_file(value: &Value) -> Option<(&str, u64, Hash)> {
    let dest = value["dest"].as_str().filter(|dest| !manifest_key(dest).is_empty())?;
    Some((dest, json_u64(value.get("size"))?, md5_of(value)?))
}

// Returns one side of a patch group's files, or None when empty, malformed or repeating a path.
fn group_files(group: &Value, side: &str) -> Option<Vec<(Box<str>, u64, Hash)>> {
    let list = group[side].as_array().filter(|list| !list.is_empty())?;
    let mut seen = HashSet::new();
    list.iter()
        .map(|file| listed_file(file).filter(|(dest, ..)| seen.insert(manifest_key(dest))).map(|(d, s, h)| (d.into(), s, h)))
        .collect()
}

// Builds a delta per group that agrees with the file list and reads no other group's output.
pub(super) fn group_deltas(index: &Value, base: &str, entries: &[Entry]) -> (Vec<Delta>, usize) {
    let listed: HashMap<String, &Entry> = entries.iter().map(|entry| (manifest_key(&entry.path), entry)).collect();
    let patches: HashMap<&str, (u64, Hash)> = index_list(index)
        .iter()
        .filter(|resource| resource.get("fromFolder").is_none())
        .filter_map(listed_file)
        .filter(|(dest, size, _)| dest.ends_with(PATCH_EXT) && *size > 0)
        .map(|(dest, size, hash)| (dest, (size, hash)))
        .collect();
    let groups = index["groupInfos"].as_array().map_or(&[][..], Vec::as_slice);
    let mut built: Vec<(Vec<String>, Delta)> = Vec::new();
    for group in groups {
        let patch = group["dest"].as_str().and_then(|dest| Some((dest, *patches.get(dest)?)));
        let (Some((dest, (size, hash))), Some(srcs), Some(dsts)) = (patch, group_files(group, "srcFiles"), group_files(group, "dstFiles")) else {
            continue;
        };
        let agrees = dsts.iter().all(|(path, size, hash)| {
            listed.get(&manifest_key(path)).is_some_and(|entry| entry.size == *size && entry.hash == *hash)
        });
        if !agrees {
            continue;
        }
        let keys = dsts.iter().map(|(path, ..)| manifest_key(path)).collect();
        let bases = srcs.into_iter().map(|(path, size, hash)| Base::new(path, size, hash)).collect();
        let outputs = dsts.into_iter().map(|(path, ..)| path).collect();
        let patch = Patch::whole(combine_url(base, dest), size, hash);
        built.push((keys, Delta::new(patch, bases, outputs, Arc::new(KrPatch))));
    }
    let writers: HashMap<&str, usize> =
        built.iter().enumerate().flat_map(|(i, (keys, _))| keys.iter().map(move |key| (key.as_str(), i))).collect();
    let independent: Vec<bool> = built
        .iter()
        .enumerate()
        .map(|(i, (_, delta))| delta.bases.iter().all(|b| writers.get(manifest_key(&b.path).as_str()).is_none_or(|w| *w == i)))
        .collect();
    let deltas: Vec<Delta> = built.into_iter().zip(independent).filter(|(_, ok)| *ok).map(|((_, delta), _)| delta).collect();
    let refused = groups.len() - deltas.len();
    (deltas, refused)
}

// ------------ Left Behind ------------
// An update's patch list names the old paths it moved away from; a file-level list is read only when no install record
// can name the dropped files instead.

// Names the files a patch list deletes, sized from its old files where known.
pub(super) fn delete_leftovers(index: &Value) -> Vec<Leftover> {
    let groups = index["groupInfos"].as_array().into_iter().flatten();
    let sizes: HashMap<String, u64> = groups
        .flat_map(|group| group["srcFiles"].as_array().into_iter().flatten())
        .filter_map(|file| Some((manifest_key(file["dest"].as_str()?), json_u64(file.get("size"))?)))
        .collect();
    let mut seen = HashSet::new();
    index["deleteFiles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file.as_str().or_else(|| file["dest"].as_str()))
        .filter(|path| {
            let key = manifest_key(path);
            !key.is_empty() && seen.insert(key)
        })
        .map(|path| match sizes.get(&manifest_key(path)) {
            Some(size) => Leftover::sized(path, *size),
            None => Leftover::new(path),
        })
        .collect()
}

// Fetches the changed-file lists of packs without patches and names the files they delete.
pub(super) async fn later_deletes(name: &str, cdns: &[String], later: &[Offered]) -> Vec<Leftover> {
    let mut files = Vec::new();
    for offered in later {
        match fetch_checked_index(name, cdns, &offered.index_file, Some(&offered.md5)).await {
            Ok((_, index)) => files.extend(delete_leftovers(&index)),
            Err(e) => log::warn!("{name}: could not read the list of files the update drops: {e}"),
        }
    }
    files
}

// ------------ Applying ------------
// A krpdiff joins its old files and its new files in its own order. The patch's lists are matched by name and size to
// the files the engine checked, so a patch that is not the one the file list describes is refused before it writes.
pub(super) struct KrPatch;

#[derive(Debug)]
pub(super) struct Arranged {
    pub(super) bases: Vec<PathBuf>,
    pub(super) outputs: Vec<PathBuf>,
    pub(super) order: Vec<usize>,
}

impl Arranged {
    // Places the patch's output MD5s in the order the engine's outputs are listed.
    pub(super) fn hashes(&self, md5s: &[String]) -> Vec<Option<Hash>> {
        let mut hashes = vec![None; self.order.len()];
        for (at, md5) in self.order.iter().zip(md5s) {
            hashes[*at] = Some(Hash::parse(md5));
        }
        hashes
    }
}

// Matches the patch's files to the engine's by path and size, failing on any mismatch.
fn match_files(side: &str, listed: &[KrFile], files: &[PatchFile]) -> Result<Vec<usize>, String> {
    if listed.len() != files.len() {
        return Err(format!("the patch has {} {side} file(s) but the file list names {}", listed.len(), files.len()));
    }
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        if by_key.insert(manifest_key(&file.rel), i).is_some() {
            return Err(format!("the file list names {} twice", file.rel));
        }
    }
    listed
        .iter()
        .map(|kr| {
            let at = by_key
                .remove(&manifest_key(&kr.path))
                .ok_or_else(|| format!("the patch's {side} file {} is not in the file list", kr.path))?;
            if files[at].size != kr.size {
                return Err(format!("the patch's {side} file {} is {} bytes, not {}", kr.path, kr.size, files[at].size));
            }
            Ok(at)
        })
        .collect()
}

// Orders the old and new files the way the patch expects, refusing a patch that does not fit.
pub(super) fn arrange(info: &Info, bases: &[PatchFile], outputs: &[PatchFile]) -> Result<Arranged, String> {
    let old = match_files("old", &info.old, bases)?;
    let new = match_files("new", &info.new, outputs)?;
    Ok(Arranged {
        bases: old.iter().map(|at| bases[*at].path.clone()).collect(),
        outputs: new.iter().map(|at| outputs[*at].path.clone()).collect(),
        order: new,
    })
}

impl Patcher for KrPatch {
    // Applies the krpdiff off the async runtime and returns the MD5 of each file it wrote.
    fn apply<'a>(&'a self, job: &'a PatchJob) -> BoxFuture<'a, Result<Patched, String>> {
        Box::pin(async move {
            let job = job.clone();
            host::spawn_blocking(move || {
                let info = krdiff::inspect(&job.patch).map_err(|e| e.to_string())?;
                let arranged = arrange(&info, &job.bases, &job.outputs)?;
                let applied = krdiff::apply(&job.patch, &arranged.bases, &arranged.outputs, &job).map_err(|e| e.to_string())?;
                let md5s: Vec<String> = applied.outputs.into_iter().map(|output| output.md5).collect();
                Ok(Patched::hashed(arranged.hashes(&md5s)))
            })
            .await
            .map_err(|e| format!("patch task failed: {e}"))?
        })
    }
}
