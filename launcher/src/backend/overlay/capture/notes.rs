// ------------ Capture Notes ------------
// What the gallery keeps about its captures beside their thumbnails: which are favourites and how long each clip runs,
// keyed by the path under the captures folder so both move with it. Deleting a capture forgets it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path};

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{err_response, ok_response, system::fs_util};
use super::{capture_kind, hide_dir, THUMB_DIR};

const FAVOURITES: &str = "favourites.json";
const LENGTHS: &str = "lengths.json";
const MEASURED_PER_LISTING: usize = 64;
const BOX_STEPS: usize = 64;

static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ------------ Keys And Files ------------
// A capture's key is its path under the captures folder, parts joined by backslashes; a path outside it has none.
// Each note file is plain JSON in the hidden thumbnail folder, read as empty when missing or unreadable.

// Returns the capture's key, its path under the captures folder, or nothing for a path outside it.
pub(super) fn key(root: &Path, path: &Path) -> Option<String> {
    let under = path.strip_prefix(root).ok()?;
    let parts = under
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Option<Vec<String>>>()?;
    (!parts.is_empty()).then(|| parts.join("\\"))
}

// Reads a note file from the thumbnail folder, giving null when it is missing or unreadable.
fn read_note(root: &Path, name: &str) -> Value {
    let bytes = std::fs::read(root.join(THUMB_DIR).join(name)).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// Saves a note file atomically into the thumbnail folder and keeps that folder hidden.
fn write_note(root: &Path, name: &str, value: &Value) -> Result<(), String> {
    let folder = root.join(THUMB_DIR);
    let bytes = serde_json::to_vec(value).map_err(|e| format!("Could not save the capture notes: {e}"))?;
    fs_util::write_atomic(&folder.join(name), &bytes)?;
    hide_dir(&folder);
    Ok(())
}

// Reads the set of favourite capture keys, empty when there is none.
fn read_favourites(root: &Path) -> BTreeSet<String> {
    match read_note(root, FAVOURITES) {
        Value::Array(list) => list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => BTreeSet::new(),
    }
}

// Reads each clip's saved length in milliseconds by key, empty when there is none.
fn read_lengths(root: &Path) -> BTreeMap<String, u64> {
    match read_note(root, LENGTHS) {
        Value::Object(map) => map.iter().filter_map(|(key, ms)| Some((key.clone(), ms.as_u64()?))).collect(),
        _ => BTreeMap::new(),
    }
}

// ------------ The Notes Of A Listing ------------
// A listing drops favourites whose file is gone and, when whole, lengths of clips no longer listed.
// It measures at most 64 new clips each time, and one it cannot measure is noted as 0 and never retried.

#[derive(Debug, Default)]
pub(super) struct Notes {
    favourites: BTreeSet<String>,
    lengths: BTreeMap<String, u64>,
}

impl Notes {
    // Loads the notes for a listing, prunes stale ones, measures new clips and saves what changed.
    pub(super) fn listed(root: &Path, clips: &[(&str, &Path)], whole: bool) -> Notes {
        let _held = WRITING.lock();
        let mut notes = Notes { favourites: read_favourites(root), lengths: read_lengths(root) };
        let (favourites, lengths) = (notes.favourites.len(), notes.lengths.clone());
        if root.is_dir() {
            notes.favourites.retain(|key| root.join(key).is_file());
        }
        if whole {
            notes.lengths.retain(|key, _| clips.iter().any(|(listed, _)| *listed == key.as_str()));
        }
        let unmeasured = clips.iter().filter(|(key, _)| !lengths.contains_key(*key));
        for (key, path) in unmeasured.take(MEASURED_PER_LISTING) {
            notes.lengths.insert(key.to_string(), clip_length(path).unwrap_or(0));
        }
        let saved = [
            (notes.favourites.len() != favourites).then(|| write_note(root, FAVOURITES, &json!(notes.favourites))),
            (notes.lengths != lengths).then(|| write_note(root, LENGTHS, &json!(notes.lengths))),
        ];
        for failed in saved.into_iter().flatten().filter_map(Result::err) {
            log::warn!("capture: {failed}");
        }
        notes
    }

    // Tells whether the capture with this key is a favourite.
    pub(super) fn favourite(&self, key: &str) -> bool {
        self.favourites.contains(key)
    }

    // Returns the clip's length in milliseconds, or nothing when it is unknown or unmeasurable.
    pub(super) fn length(&self, key: &str) -> Option<u64> {
        self.lengths.get(key).copied().filter(|ms| *ms > 0)
    }
}

// ------------ Favourites ------------
// Marking or unmarking captures as favourites, by the paths the listing gave, and forgetting a deleted capture.

// Adds or removes the keys from the favourites, writing only when something changed.
fn mark(root: &Path, keys: &[String], on: bool) -> Result<(), String> {
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let before = favourites.clone();
    for key in keys {
        if on {
            favourites.insert(key.clone());
        } else {
            favourites.remove(key);
        }
    }
    if favourites == before {
        return Ok(());
    }
    write_note(root, FAVOURITES, &json!(favourites))
}

// Marks or unmarks the given captures as favourites, ignoring paths outside the captures folder.
pub(in crate::backend) async fn set_favourite(app: &App, args: &[Value]) -> Result<Value, String> {
    let root = crate::backend::overlay::capture_dir(app);
    let given = args.first().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let keys: Vec<String> = given
        .filter(|path| capture_kind(Path::new(path)).is_some())
        .filter_map(|path| key(&root, Path::new(path)))
        .collect();
    if keys.is_empty() {
        return Ok(err_response("Those captures are not in the captures folder."));
    }
    let on = args.get(1).and_then(Value::as_bool).unwrap_or(true);
    let marked = host::spawn_blocking(move || mark(&root, &keys, on))
        .await
        .map_err(|e| format!("the favourite task failed: {e}"))?;
    Ok(marked.map_or_else(err_response, |()| ok_response()))
}

// Forgets a deleted capture's favourite mark and clip length.
pub(super) fn forget(root: &Path, path: &Path) {
    let Some(key) = key(root, path) else {
        return;
    };
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let mut lengths = read_lengths(root);
    let saved = [
        favourites.remove(&key).then(|| write_note(root, FAVOURITES, &json!(favourites))),
        lengths.remove(&key).is_some().then(|| write_note(root, LENGTHS, &json!(lengths))),
    ];
    for failed in saved.into_iter().flatten().filter_map(Result::err) {
        log::warn!("capture: {failed}");
    }
}

// ------------ Clip Lengths ------------
// A clip's length is read from its MP4 movie header: the top-level boxes are walked to `moov`, then its children to
// `mvhd`, whose duration over its timescale gives the milliseconds (in either header version).

// Finds the MP4 box of the given kind between two offsets and returns where its body starts and ends.
fn find_box(file: &mut std::fs::File, mut at: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..BOX_STEPS {
        if at.checked_add(8)? > end {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head).ok()?;
        let (size, header) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (end - at, 8),
            1 => {
                let mut large = [0u8; 8];
                file.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header {
            return None;
        }
        if &head[4..] == kind {
            return Some((at + header, at.saturating_add(size).min(end)));
        }
        at = at.checked_add(size)?;
    }
    None
}

// Reads the duration in milliseconds from a movie header in either version, or nothing on a zero scale.
fn movie_length(header: &[u8]) -> Option<u64> {
    let word = |at: usize| header.get(at..at + 4).and_then(|bytes| bytes.try_into().ok()).map(u32::from_be_bytes);
    let (scale, duration) = match header.first()? {
        1 => {
            let long = header.get(24..32).and_then(|bytes| bytes.try_into().ok()).map(u64::from_be_bytes)?;
            (word(20)?, long)
        }
        _ => (word(12)?, u64::from(word(16)?)),
    };
    (scale > 0).then(|| duration.saturating_mul(1000) / u64::from(scale))
}

// Reads a clip's length in milliseconds from its MP4 movie header, or nothing when it has none.
pub(super) fn clip_length(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let (moov, moov_end) = find_box(&mut file, 0, end, b"moov")?;
    let (mvhd, mvhd_end) = find_box(&mut file, moov, moov_end, b"mvhd")?;
    file.seek(SeekFrom::Start(mvhd)).ok()?;
    let mut header = vec![0u8; (mvhd_end - mvhd).min(32) as usize];
    file.read_exact(&mut header).ok()?;
    movie_length(&header)
}

// ------------ Tests ------------
// Keys under the folder, the movie header in both versions and inside a written clip, and favourites and lengths
// saved, pruned and forgotten.

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn header_v0(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 12];
        body.extend(scale.to_be_bytes());
        body.extend(duration.to_be_bytes());
        body.resize(100, 0);
        body
    }

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-notes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Game")).unwrap();
        dir
    }

    #[test]
    fn a_key_is_the_path_under_the_folder_and_nothing_outside_it() {
        let root = Path::new(r"C:\caps");
        assert_eq!(key(root, Path::new(r"C:\caps\Wuthering Waves\a.png")).as_deref(), Some(r"Wuthering Waves\a.png"));
        assert_eq!(key(root, Path::new(r"C:\caps/b.mp4")).as_deref(), Some("b.mp4"));
        assert_eq!(key(root, Path::new(r"C:\other\a.png")), None);
        assert_eq!(key(root, Path::new(r"C:\caps\..\a.png")), None);
        assert_eq!(key(root, root), None);
    }

    #[test]
    fn the_movie_header_gives_milliseconds_in_either_version() {
        assert_eq!(movie_length(&header_v0(1000, 42_500)), Some(42_500));
        assert_eq!(movie_length(&header_v0(90_000, 90_000 * 78)), Some(78_000));
        assert_eq!(movie_length(&header_v0(0, 10)), None);
        let mut long = vec![1u8, 0, 0, 0];
        long.extend([0u8; 16]);
        long.extend(600u32.to_be_bytes());
        long.extend((600u64 * 27).to_be_bytes());
        assert_eq!(movie_length(&long), Some(27_000));
        assert_eq!(movie_length(&[0u8; 8]), None);
    }

    #[test]
    fn a_clip_is_measured_past_its_media_data() {
        let dir = temp();
        let clip = dir.join("Game").join("a.mp4");
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend(boxed(b"mdat", &[7u8; 4096]));
        bytes.extend(boxed(b"moov", &boxed(b"mvhd", &header_v0(1000, 61_000))));
        std::fs::write(&clip, bytes).unwrap();
        let bare = dir.join("Game").join("b.mp4");
        std::fs::write(&bare, boxed(b"mdat", b"no movie")).unwrap();
        let (measured, missing) = (clip_length(&clip), clip_length(&bare));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((measured, missing), (Some(61_000), None));
    }

    #[test]
    fn favourites_and_lengths_are_saved_pruned_and_forgotten() {
        let dir = temp();
        let (shot, clip) = (dir.join("Game").join("a.png"), dir.join("Game").join("b.mp4"));
        std::fs::write(&shot, b"x").unwrap();
        std::fs::write(&clip, b"x").unwrap();
        let (shot_key, clip_key) = (key(&dir, &shot).unwrap(), key(&dir, &clip).unwrap());
        mark(&dir, &[shot_key.clone(), clip_key.clone(), r"Game\gone.png".to_string()], true).unwrap();
        let listed = Notes::listed(&dir, &[(clip_key.as_str(), clip.as_path())], true);
        let (kept, measured) = (listed.favourite(&shot_key) && listed.favourite(&clip_key), listed.lengths.clone());
        let pruned = !listed.favourite(r"Game\gone.png");
        mark(&dir, &[clip_key.clone()], false).unwrap();
        forget(&dir, &shot);
        let after = Notes::listed(&dir, &[], true);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(kept && pruned);
        assert_eq!(measured, BTreeMap::from([(clip_key.clone(), 0)]));
        assert!(after.favourites.is_empty() && after.lengths.is_empty());
        assert_eq!(listed.length(&clip_key), None);
    }
}
