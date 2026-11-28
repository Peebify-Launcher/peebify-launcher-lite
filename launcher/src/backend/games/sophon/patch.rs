// ------------ HoYoverse (Sophon) Patches ------------
// The patch side of a build: getPatchBuild's per-category patch lists (zstd protobuf), and the deltas an update takes
// from them. A file is patched only from an old file it names, and only where the list agrees with the build's own.

use std::collections::HashMap;

use serde_json::Value;

use crate::backend::downloads::manifest::{Base, Delta, Hash, Patch};
use crate::backend::{downloads::extract, system::http};
use super::{
    build_query, decode_capped, fetch_cached, join_url, num, Asset, BranchAuth, Category, Reader, CONTROL_MAX_RETRIES,
    CONTROL_RETRY_BASE_MS, MAX_MANIFEST_BYTES,
};

pub(super) const PATCH_BUILD_URL: &str = "https://sg-public-api.hoyoverse.com/downloader/sophon_chunk/api/getPatchBuild";

// ------------ Patch Lists ------------
// SophonDiff: every file of the new build with, per source version, where its patch sits in a shared blob and which
// old file it reads. The delete lists (field 2) are skipped: clean-up works from the install record.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct DiffChunk {
    pub(super) patch_name: String,
    pub(super) patch_size: u64,
    pub(super) patch_offset: u64,
    pub(super) patch_length: u64,
    pub(super) original_filename: String,
    pub(super) original_file_length: u64,
    pub(super) original_md5: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct DiffFile {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) md5: String,
    pub(super) chunks: Vec<(String, DiffChunk)>,
}

impl DiffFile {
    // Returns this file's patch from the given source version, or nothing when it has none.
    fn from_tag(&self, tag: &str) -> Option<&DiffChunk> {
        self.chunks.iter().find(|(from, _)| from == tag).map(|(_, chunk)| chunk)
    }
}

// Reads one patch entry: where the patch sits in its blob and which old file it reads.
fn parse_diff_chunk(buf: &[u8]) -> Result<DiffChunk, String> {
    let mut r = Reader::new(buf);
    let mut c = DiffChunk::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => c.patch_name = r.string()?,
            (4, 0) => c.patch_size = r.varint()?,
            (6, 0) => c.patch_offset = r.varint()?,
            (7, 0) => c.patch_length = r.varint()?,
            (8, 2) => c.original_filename = r.string()?,
            (9, 0) => c.original_file_length = r.varint()?,
            (10, 2) => c.original_md5 = r.string()?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok(c)
}

// Reads one source version tag together with the patch the file has from it.
fn parse_chunk_entry(buf: &[u8]) -> Result<(String, DiffChunk), String> {
    let mut r = Reader::new(buf);
    let (mut tag, mut chunk) = (String::new(), DiffChunk::default());
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => tag = r.string()?,
            (2, 2) => chunk = parse_diff_chunk(r.slice()?)?,
            (_, w) => r.skip(w)?,
        }
    }
    Ok((tag, chunk))
}

// Reads one file of the new build with its size, MD5 and patches per source version.
fn parse_diff_file(buf: &[u8]) -> Result<DiffFile, String> {
    let mut r = Reader::new(buf);
    let mut f = DiffFile::default();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => f.name = r.string()?,
            (2, 0) => f.size = r.varint()?,
            (3, 2) => f.md5 = r.string()?,
            (4, 2) => f.chunks.push(parse_chunk_entry(r.slice()?)?),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(f)
}

// Reads a whole patch list into its files, skipping fields it does not know.
pub(super) fn parse_diff(buf: &[u8]) -> Result<Vec<DiffFile>, String> {
    let mut r = Reader::new(buf);
    let mut files = Vec::new();
    while !r.eof() {
        let key = r.varint()?;
        match (key >> 3, key & 7) {
            (1, 2) => files.push(parse_diff_file(r.slice()?)?),
            (_, w) => r.skip(w)?,
        }
    }
    Ok(files)
}

// Turns a downloaded patch list into its files, unpacking zstd first when it is compressed.
pub(super) fn decode_diff(manifest_id: &str, compressed: bool, bytes: &[u8]) -> Result<Vec<DiffFile>, String> {
    if !compressed {
        return parse_diff(bytes);
    }
    let raw = decode_capped(bytes, MAX_MANIFEST_BYTES)
        .map_err(|e| format!("sophon: patch list {manifest_id} is not valid zstd: {e}"))?;
    parse_diff(&raw)
}

// ------------ Patch Builds ------------
// getPatchBuild names the build its patches lead to and, per category, its patch list, its blob folder and the
// source versions it has patches from (the keys of its stats).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PatchCategory {
    pub(super) matching_field: String,
    pub(super) manifest_id: String,
    pub(super) manifest_url: String,
    pub(super) manifest_compressed: bool,
    pub(super) diff_prefix: String,
    pub(super) diff_suffix: String,
    pub(super) from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PatchBuild {
    pub(super) tag: String,
    pub(super) categories: Vec<PatchCategory>,
}

// Reads a getPatchBuild answer into its target build and per-category patch lists.
pub(super) fn parse_patch_build(body: &Value) -> Result<PatchBuild, String> {
    let data = body.get("data").filter(|d| d.is_object()).ok_or_else(|| {
        format!(
            "sophon getPatchBuild failed: {}",
            body.get("message").and_then(|v| v.as_str()).unwrap_or("no data")
        )
    })?;
    let text = |v: Option<&Value>| v.and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let categories = data
        .get("manifests")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let id = m.pointer("/manifest/id")?.as_str()?.to_string();
                    let md = m.get("manifest_download")?;
                    let dd = m.get("diff_download")?;
                    Some(PatchCategory {
                        matching_field: m.get("matching_field")?.as_str()?.to_string(),
                        manifest_url: join_url(md.get("url_prefix")?.as_str()?, &id, &text(md.get("url_suffix"))),
                        manifest_id: id,
                        manifest_compressed: md.get("compression").map(num).unwrap_or(0) != 0,
                        diff_prefix: dd.get("url_prefix")?.as_str()?.to_string(),
                        diff_suffix: text(dd.get("url_suffix")),
                        from: m
                            .get("stats")
                            .and_then(|s| s.as_object())
                            .map(|s| s.keys().cloned().collect())
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(PatchBuild { tag: text(data.get("tag")), categories })
}

// Posts an empty request to getPatchBuild and returns its JSON, failing on anything but 200.
async fn post_json(url: &str) -> Result<Value, String> {
    let response = http::client()
        .post(url)
        .body("")
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status} from getPatchBuild"));
    }
    let bytes = http::read_capped(response, url).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Invalid JSON from getPatchBuild: {e}"))
}

// Asks getPatchBuild for this branch's patches, retrying on failure.
async fn fetch_patch_build(auth: &BranchAuth) -> Result<PatchBuild, String> {
    let url = build_query(PATCH_BUILD_URL, auth, None);
    let body = http::with_retry(|| post_json(&url), CONTROL_MAX_RETRIES, CONTROL_RETRY_BASE_MS, "sophon getPatchBuild").await?;
    parse_patch_build(&body)
}

// Downloads one category's patch list through the shared manifest cache.
async fn fetch_diff(category: &PatchCategory) -> Result<Vec<DiffFile>, String> {
    let (id, compressed) = (category.manifest_id.clone(), category.manifest_compressed);
    fetch_cached(&category.manifest_id, &category.manifest_url, move |bytes| decode_diff(&id, compressed, bytes)).await
}

// ------------ Choosing Deltas ------------
// Patches come only from a version listed in diff_tags, only for categories already installed, and only where the patch
// build has stats for that version. Each file then needs an old file to read and must match the build's own entry.

// Returns the installed version to patch from, or nothing when patches cannot start there.
pub(super) fn patch_source<'a>(auth: &BranchAuth, installed: Option<&'a str>, target: &str) -> Option<&'a str> {
    installed.filter(|tag| !tag.is_empty() && *tag != target && auth.diff_tags.iter().any(|d| d == tag))
}

// Picks the installed categories that have patches from the given version, with their index.
pub(super) fn patched_categories(
    categories: &[&Category],
    recorded: &[String],
    build: &PatchBuild,
    from: &str,
) -> Vec<(usize, PatchCategory)> {
    categories
        .iter()
        .enumerate()
        .filter(|(_, c)| recorded.is_empty() || recorded.contains(&c.matching_field))
        .filter_map(|(i, c)| {
            build
                .categories
                .iter()
                .find(|p| p.matching_field == c.matching_field && p.from.iter().any(|t| t == from))
                .map(|p| (i, p.clone()))
        })
        .collect()
}

// Builds the deltas for one category, keeping only files whose patch and old file check out.
pub(super) fn deltas_from(assets: &[Asset], files: &[DiffFile], from: &str, category: &PatchCategory) -> Vec<Delta> {
    let by_name: HashMap<&str, &Asset> =
        assets.iter().filter(|a| !a.is_dir()).map(|a| (a.name.as_str(), a)).collect();
    files
        .iter()
        .filter_map(|file| {
            let chunk = file.from_tag(from)?;
            if chunk.original_filename.is_empty() || chunk.patch_name.is_empty() || chunk.patch_length == 0 {
                return None;
            }
            let end = chunk.patch_offset.checked_add(chunk.patch_length)?;
            if chunk.patch_size != 0 && end > chunk.patch_size {
                return None;
            }
            let asset = by_name.get(file.name.as_str())?;
            let hash = Hash::parse(&asset.md5);
            if hash == Hash::None || asset.size != file.size || Hash::parse(&file.md5) != hash {
                return None;
            }
            let base_hash = Hash::parse(&chunk.original_md5);
            if base_hash == Hash::None {
                return None;
            }
            Some(Delta::single(
                Patch::range(
                    join_url(&category.diff_prefix, &chunk.patch_name, &category.diff_suffix),
                    chunk.patch_offset,
                    chunk.patch_length,
                ),
                Base::new(chunk.original_filename.as_str(), chunk.original_file_length, base_hash),
                asset.name.as_str(),
                extract::hpatchz_patcher(),
            ))
        })
        .collect()
}

// Returns every delta an update can use, or an empty list so the update downloads whole files.
pub(super) async fn update_deltas(
    auth: &BranchAuth,
    target: &str,
    installed: Option<&str>,
    recorded: &[String],
    categories: &[&Category],
    assets: &[Vec<Asset>],
) -> Vec<Delta> {
    use futures::stream::{self, StreamExt};

    let Some(from) = patch_source(auth, installed, target) else {
        if let Some(tag) = installed.filter(|tag| *tag != target) {
            log::info!("sophon: no patches from {tag} to {target} (offered from: {}).", auth.diff_tags.join(", "));
        }
        return Vec::new();
    };
    let build = match fetch_patch_build(auth).await {
        Ok(build) => build,
        Err(e) => {
            log::warn!("sophon: could not read the patches from {from} to {target}, downloading files instead: {e}");
            return Vec::new();
        }
    };
    if build.tag != target {
        log::warn!("sophon: the patches lead to {} rather than {target}, downloading files instead.", build.tag);
        return Vec::new();
    }
    let planned = patched_categories(categories, recorded, &build, from);
    let lists: Vec<(usize, PatchCategory, Result<Vec<DiffFile>, String>)> = stream::iter(planned)
        .map(|(i, category)| async move {
            let list = fetch_diff(&category).await;
            (i, category, list)
        })
        .buffered(8)
        .collect()
        .await;

    let mut deltas = Vec::new();
    for (i, category, list) in lists {
        match list {
            Ok(files) => deltas.extend(deltas_from(assets.get(i).map_or(&[][..], Vec::as_slice), &files, from, &category)),
            Err(e) => log::warn!("sophon: the {} patch list is unreadable, downloading its files instead: {e}", category.matching_field),
        }
    }
    let bytes: u64 = deltas.iter().map(|d| d.patch.size).sum();
    log::info!("sophon: {} files can be patched from {from} to {target} with {bytes} bytes of patches.", deltas.len());
    deltas
}
