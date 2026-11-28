// ------------ Shared Shader Uploads ------------
// What this PC recorded that the index doesn't list and neither shared.pack nor the game's own files hold, from clean
// sessions of the installed version: blobs first and the items that use them after, in batches of at most 8 MiB.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::{self, Key, Record, Session, SESSION_OTHER_GPU};
use serde_json::Value;

use crate::backend::system::host::{self, App};
use super::cloud::{
    decode_entry, encode_entry, key_at, record_len, set_uploading, u32_at, Failure, Server, KIND_BLOB, KIND_ITEM,
    KIND_LAYOUT, MAX_BLOB_BYTES, MAX_BODY_BYTES, MAX_ITEM_BYTES, MAX_REFS,
};
use super::download::{on_sink, Sink};
use super::index::{Listed, FLAG_FILE_REFS, FLAG_LAYOUTS, FLAG_STATE_OBJECTS};
use super::library::{write_atomic, RECORDING_FILE};
use super::recorder::opted_in;
use super::status::share_flags;

const UPLOAD_BATCH_BYTES: usize = 8 * 1024 * 1024;
const UPLOAD_BATCH_RECORDS: usize = 2048;
const UPLOAD_BATCH_RAW: usize = 64 * 1024 * 1024;
pub(super) const REFUSED_FILE: &str = "shared-refused.bin";
const REFUSED_ENTRY: usize = 28;
pub(super) const REFUSED_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_REFUSED: usize = 20_000;

static TOLD_UNSENT: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Default::default);

#[derive(Clone)]
enum Local {
    Blob { key: Key, at: u64, len: usize, session: Option<Arc<Session>> },
    Item { kind: u8, key: Key, at: u64, len: usize, refs: Vec<Key>, roots: Vec<Key>, session: Option<Arc<Session>> },
}

impl Local {
    // Returns the content key of this recorded blob or item.
    fn key(&self) -> Key {
        match self {
            Local::Blob { key, .. } | Local::Item { key, .. } => *key,
        }
    }

    // Returns the session mark recorded before this entry, if there was one.
    fn session(&self) -> Option<&Session> {
        match self {
            Local::Blob { session, .. } | Local::Item { session, .. } => session.as_deref(),
        }
    }

    // Returns the shader keys an item names, or nothing for a blob.
    fn refs(&self) -> &[Key] {
        match self {
            Local::Blob { .. } => &[],
            Local::Item { refs, .. } => refs,
        }
    }

    // Returns the root signature keys an item names, or nothing for a blob.
    fn roots(&self) -> &[Key] {
        match self {
            Local::Blob { .. } => &[],
            Local::Item { roots, .. } => roots,
        }
    }

    // Returns the wire kind of this entry: blob, item or input layout.
    fn kind(&self) -> u8 {
        match self {
            Local::Blob { .. } => KIND_BLOB,
            Local::Item { kind, .. } => *kind,
        }
    }

    // Reads the entry back from the recording and encodes it for upload, or gives none if it fails the checks.
    fn wire(&self, file: &mut File) -> Option<Vec<u8>> {
        let (kind, key, at, len) = match self {
            Local::Blob { key, at, len, .. } => (KIND_BLOB, key, *at, *len),
            Local::Item { kind, key, at, len, .. } => (*kind, key, *at, *len),
        };
        if len > MAX_BLOB_BYTES {
            return None;
        }
        let mut raw = vec![0u8; len];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut raw).ok()?;
        if pack::sha1_of(&raw) != *key {
            return None;
        }
        let record = encode_entry(kind, &raw, self.refs());
        decode_entry(&record).is_ok().then_some(record)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Takes {
    file_refs: bool,
    states: bool,
    layouts: bool,
}

impl Takes {
    // Tells which optional kinds the server takes from its index flags.
    fn of(flags: u8) -> Takes {
        Takes {
            file_refs: flags & FLAG_FILE_REFS != 0,
            states: flags & FLAG_STATE_OBJECTS != 0,
            layouts: flags & FLAG_LAYOUTS != 0,
        }
    }
}

// Reads the recording into its blobs and shareable items, plus the keys only unshared state objects name.
fn read_local(path: &Path, takes: Takes) -> (Vec<Local>, HashSet<Key>) {
    let (mut out, mut held) = (Vec::new(), HashSet::new());
    let Ok(file) = File::open(path) else {
        return (out, held);
    };
    let mut session: Option<Arc<Session>> = None;
    let _ = pack::walk(file, MAX_ITEM_BYTES, |found| match found {
        pack::Found::Session(mark) => session = mark.map(Arc::new),
        pack::Found::Blob { key, at, len } => {
            out.push(Local::Blob { key, at, len: len as usize, session: session.clone() })
        }
        pack::Found::Item { at, raw } => match pack::decode_framed(&raw) {
            Some(item) if shared_kind(&item, takes) => {
                let kind = if matches!(item, Record::Layout11(_)) { KIND_LAYOUT } else { KIND_ITEM };
                let (key, len, refs, roots) = (pack::sha1_of(&raw), raw.len(), item.keys(), item.roots());
                out.push(Local::Item { kind, key, at, len, refs, roots, session: session.clone() });
            }
            Some(Record::State12(object)) => held.extend(object.keys()),
            _ => {}
        },
    });
    (out, held)
}

// Tells whether an item of this kind may be shared with what the server takes.
fn shared_kind(item: &Record, takes: Takes) -> bool {
    match item {
        Record::Graphics12(_) | Record::Compute12(_) => true,
        Record::State12(_) => takes.states,
        Record::Layout11(_) => takes.layouts,
        _ => false,
    }
}

// ------------ Choosing What Goes Up ------------
// Items from clean sessions of the installed version whose shaders are listed, go along or sit in the game's files, and
// their blobs, minus last week's refusals; a non-NVIDIA session shares only input layouts, under the same rules.

// Returns the session flags an entry of this kind may carry and still go up.
fn allowed_flags(kind: u8) -> u8 {
    match kind {
        KIND_LAYOUT => SESSION_OTHER_GPU,
        _ => 0,
    }
}

// Picks the blobs and items to send, blobs first, keeping only complete items from clean current sessions.
fn choose_unsent(
    local: Vec<Local>,
    held: &HashSet<Key>,
    stored: impl Fn(&Key) -> bool,
    in_library: impl Fn(&Key) -> bool,
    listed: &HashSet<Key>,
    label: &str,
    file_refs: bool,
) -> Vec<Local> {
    let clean = |s: Option<&Session>| s.is_some_and(|s| s.flags == 0);
    let current = |l: &Local| l.session().is_some_and(|s| s.flags & !allowed_flags(l.kind()) == 0 && s.label == label);
    let sendable = |b: &Local| {
        matches!(b, Local::Blob { len, .. } if *len <= MAX_BLOB_BYTES) && clean(b.session()) && !stored(&b.key())
    };
    let (blobs, items): (Vec<Local>, Vec<Local>) = local.into_iter().partition(|l| matches!(l, Local::Blob { .. }));
    let usable: HashSet<Key> =
        blobs.iter().filter(|b| sendable(b)).map(Local::key).chain(listed.iter().copied()).collect();
    let reachable = |key: &Key, root: bool| usable.contains(key) || (file_refs && !root && in_library(key));
    let fresh = |key: &Key, seen: &HashSet<Key>| !stored(key) && !listed.contains(key) && !seen.contains(key);
    let (mut seen, mut named, mut later) = (HashSet::new(), HashSet::new(), Vec::new());
    for item in items {
        let refs = item.refs();
        let complete = match item.kind() {
            KIND_LAYOUT => refs.len() == 1 && usable.contains(&refs[0]),
            _ => (1..=MAX_REFS).contains(&refs.len()) && refs.iter().all(|r| reachable(r, item.roots().contains(r))),
        };
        if current(&item) && complete && fresh(&item.key(), &seen) {
            seen.insert(item.key());
            named.extend(refs.iter().copied());
            later.push(item);
        }
    }
    let mut first = Vec::new();
    for blob in blobs {
        let key = blob.key();
        let named_here = named.contains(&key);
        let only_held = held.contains(&key) && !named_here;
        let goes = sendable(&blob) && ((current(&blob) && !only_held) || named_here);
        if goes && fresh(&key, &seen) {
            seen.insert(key);
            first.push(blob);
        }
    }
    first.extend(later);
    first
}

// Lists what this recording holds that the server lacks, leaving out last week's refusals.
fn unsent(
    recording: &Path,
    index: &[Listed],
    label: &str,
    takes: Takes,
    refused: &Refused,
    stored: impl Fn(&Key) -> bool,
    in_library: impl Fn(&Key) -> bool,
) -> Vec<Local> {
    let listed: HashSet<Key> = index.iter().map(|e| e.key).collect();
    let (mut local, held) = read_local(recording, takes);
    local.retain(|entry| !refused.holds(&entry.key()));
    choose_unsent(local, &held, stored, in_library, &listed, label, takes.file_refs)
}

// ------------ Refused Entries ------------
// What peebify.net turned away, kept for 7 days in shared-refused.bin (a 20-byte key and an 8-byte time apiece), at
// most 20,000 with the oldest dropped first, and written only when the list changed.
#[derive(Default, Debug)]
struct Refused {
    keys: HashMap<Key, i64>,
    changed: bool,
}

impl Refused {
    // Reads the refused list from disk, dropping entries older than a week.
    fn load(dir: &Path, now: i64) -> Refused {
        let bytes = std::fs::read(dir.join(REFUSED_FILE)).unwrap_or_default();
        let entries = bytes
            .chunks_exact(REFUSED_ENTRY)
            .map(|entry| (key_at(entry, 0), i64::from_le_bytes(entry[20..].try_into().expect("8 bytes"))));
        let keys: HashMap<Key, i64> =
            entries.filter(|(_, at)| (0..REFUSED_FOR_MS).contains(&now.saturating_sub(*at))).collect();
        let changed = keys.len() * REFUSED_ENTRY != bytes.len();
        Refused { keys, changed }
    }

    // Tells whether this key was refused within the last week.
    fn holds(&self, key: &Key) -> bool {
        self.keys.contains_key(key)
    }

    // Returns the time of the oldest refusal still on the list, if any.
    fn first(&self) -> Option<i64> {
        self.keys.values().min().copied()
    }

    // Adds refused keys at this time and drops the oldest past the cap.
    fn add(&mut self, keys: impl IntoIterator<Item = Key>, now: i64) {
        for key in keys {
            self.keys.insert(key, now);
            self.changed = true;
        }
        if self.keys.len() > MAX_REFUSED {
            let mut by_age: Vec<(i64, Key)> = self.keys.iter().map(|(key, at)| (*at, *key)).collect();
            by_age.sort_unstable();
            for (_, key) in &by_age[..by_age.len() - MAX_REFUSED] {
                self.keys.remove(key);
            }
        }
    }

    // Writes the refused list only when it changed, removing the file once it is empty.
    fn save(&self, dir: &Path) -> std::io::Result<()> {
        if !self.changed {
            return Ok(());
        }
        if self.keys.is_empty() {
            return match std::fs::remove_file(dir.join(REFUSED_FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let mut entries: Vec<(i64, Key)> = self.keys.iter().map(|(key, at)| (*at, *key)).collect();
        entries.sort_unstable();
        let bytes: Vec<u8> = entries.iter().flat_map(|(at, key)| key.iter().copied().chain(at.to_le_bytes())).collect();
        write_atomic(&dir.join(REFUSED_FILE), &bytes)
    }
}

// Returns when the oldest refusal still in force was made, if any.
pub(super) fn first_refusal(dir: &Path, now: i64) -> Option<i64> {
    Refused::load(dir, now).first()
}

// ------------ Building A Batch ------------
// Each entry is read again from the recording and checked the way the server checks it before it goes. A blob that
// can't be read back, doesn't check out or doesn't fit a request is noted, and every later item that names it stays.

// Builds one upload batch from a start point and gives back where the next one starts.
fn build_batch(path: &Path, list: &[Local], start: usize, failed: &mut HashSet<Key>) -> (Vec<u8>, usize) {
    let mut file = File::open(path).ok();
    let (mut body, mut count, mut unpacked, mut at) = (Vec::new(), 0usize, 0usize, start);
    while at < list.len() {
        let local = &list[at];
        let record = match file.as_mut() {
            Some(file) if !local.refs().iter().any(|r| failed.contains(r)) => local.wire(file),
            _ => None,
        };
        let Some(record) = record.filter(|r| r.len() <= MAX_BODY_BYTES) else {
            if matches!(local, Local::Blob { .. }) {
                failed.insert(local.key());
            }
            at += 1;
            continue;
        };
        let raw_len = u32_at(&record, 21) as usize;
        let over = body.len() + record.len() > UPLOAD_BATCH_BYTES
            || unpacked + raw_len > UPLOAD_BATCH_RAW
            || count >= UPLOAD_BATCH_RECORDS;
        if count > 0 && over {
            break;
        }
        body.extend(record);
        unpacked += raw_len;
        count += 1;
        at += 1;
    }
    (body, at)
}

// Lists the kind and key of every record in a built batch.
fn batch_keys(body: &[u8]) -> Vec<(u8, Key)> {
    let mut at = 0;
    std::iter::from_fn(|| {
        let len = record_len(&body[at..]).ok()?;
        at += len;
        Some((body[at - len], key_at(&body[at - len..], 1)))
    })
    .collect()
}

// ------------ Sending ------------
// Uploads wait while a game runs and stop once sharing is turned off. A full database holds the game's uploads for a
// day; what the server refuses is remembered, and later batches leave out the items that name a refused shader.
#[derive(Default, Clone, Debug, PartialEq)]
pub(super) struct Uploaded {
    pub(super) chosen: usize,
    pub(super) accepted: u64,
    pub(super) duplicates: u64,
    pub(super) rejected: u64,
    pub(super) rejected_keys: Vec<Key>,
    pub(super) full: bool,
    pub(super) refused: bool,
    pub(super) said: Option<String>,
    pub(super) stopped: bool,
}

// Returns the blobs of a batch that the server refused or named as rejected.
fn turned_away(batch: &[(u8, Key)], sent: &Uploaded) -> Vec<Key> {
    let rejected: HashSet<&Key> = sent.rejected_keys.iter().collect();
    let blobs = batch.iter().filter(|(kind, key)| *kind == KIND_BLOB && (sent.refused || rejected.contains(key)));
    blobs.map(|(_, key)| *key).collect()
}

// Reads the server's upload answer into its counts and the keys it rejected.
pub(super) fn reply_of(body: &[u8]) -> Result<Uploaded, Failure> {
    let reply: Value = serde_json::from_slice(body)
        .map_err(|e| Failure::Error(format!("the server's answer could not be read: {e}")))?;
    let count = |name: &str| reply[name].as_u64().unwrap_or(0);
    let key = |text: &str| {
        let mut key = [0u8; 20];
        hex::decode_to_slice(text, &mut key).ok().map(|()| key)
    };
    let refused = reply["rejectedKeys"].as_array().into_iter().flatten();
    Ok(Uploaded {
        accepted: count("accepted"),
        duplicates: count("duplicates"),
        rejected: count("rejected"),
        rejected_keys: refused.filter_map(|k| k.as_str().and_then(key)).collect(),
        ..Uploaded::default()
    })
}

// Tells whether any game is running right now.
pub(super) fn game_running(app: &App) -> bool {
    app.backend().game.is_any_game_active()
}

// Tells whether another batch may go: entries are left, no game runs and sharing is on.
fn keep_sending(next: usize, len: usize, running: bool, upload_on: bool) -> bool {
    next < len && !running && upload_on
}

// Formats what the server said as a quoted note for the log, or nothing.
fn in_words(said: Option<&str>) -> String {
    said.map(|text| format!(" (\"{text}\")")).unwrap_or_default()
}

// Gives the reason for the log when nothing recorded on this PC qualifies to be sent.
fn why_unsent(local: &[Local], opted_in: bool, known: impl Fn(&Key) -> bool) -> &'static str {
    match local {
        [] if !opted_in => "recording is off for this game",
        [] => "nothing is recorded yet",
        _ if local.iter().all(|entry| known(&entry.key())) => "all of it is already on peebify.net",
        _ => "none of it qualifies (another game version, a session with layers or another GPU, or refused this week)",
    }
}

// Returns the reason only when it differs from the one last told for this game.
fn newly_unsent(
    told: &mut HashMap<String, &'static str>,
    game: &str,
    why: Option<&'static str>,
) -> Option<&'static str> {
    match why {
        Some(why) => (told.insert(game.to_string(), why) != Some(why)).then_some(why),
        None => {
            told.remove(game);
            None
        }
    }
}

// Sends this game's unshared recordings in batches until done, stopped or the database is full.
pub(super) async fn upload(
    app: &App,
    server: &Server,
    sink: &Arc<Mutex<Sink>>,
    dir: &Path,
    index: &Arc<[Listed]>,
    version: Option<&str>,
) -> Result<Uploaded, Failure> {
    let mut total = Uploaded::default();
    let Some(label) = version.and_then(pack::version_label).map(str::to_string) else {
        log::info!("shaders: {}: the installed version can't be read, so nothing is shared this time", server.game);
        return Ok(total);
    };
    let recording = dir.join(RECORDING_FILE);
    let opted = opted_in(app, &server.game);
    let (path, listed, wanted, folder) = (recording.clone(), Arc::clone(index), label.clone(), dir.to_path_buf());
    let (mine, mut refused, why) = on_sink(sink, move |s| {
        let refused = Refused::load(&folder, crate::backend::now_ms());
        let takes = Takes::of(s.flags);
        let mine = unsent(&path, &listed, &wanted, takes, &refused, |key| s.stored(key), |key| s.in_library(key));
        let why = mine.is_empty().then(|| {
            let known: HashSet<Key> = listed.iter().map(|e| e.key).collect();
            why_unsent(&read_local(&path, takes).0, opted, |key| s.stored(key) || known.contains(key))
        });
        (mine, refused, why)
    })
    .await?;
    let mine = Arc::new(mine);
    total.chosen = mine.len();
    if let Some(why) = newly_unsent(&mut TOLD_UNSENT.lock(), &server.game, why) {
        log::info!("shaders: {}: nothing recorded on this PC is sent to peebify.net, as {why}", server.game);
    }
    if mine.is_empty() {
        save_refused(server, dir, refused).await;
        return Ok(total);
    }
    set_uploading(app, true);
    let go_on = |next: usize| {
        let upload_on = share_flags(app).0;
        (keep_sending(next, mine.len(), game_running(app), upload_on), !upload_on)
    };
    let (mut next, mut failed) = (0, HashSet::new());
    let result = loop {
        let (more, off) = go_on(next);
        if !more {
            total.stopped = off && next < mine.len();
            break Ok(());
        }
        let (list, path, start, mut gone) = (Arc::clone(&mine), recording.clone(), next, std::mem::take(&mut failed));
        let built = host::spawn_blocking(move || (build_batch(&path, &list, start, &mut gone), gone));
        let ((body, after), gone) = match built.await {
            Ok(batch) => batch,
            Err(e) => break Err(Failure::Error(e.to_string())),
        };
        failed = gone;
        if !body.is_empty() {
            let (more, off) = go_on(next);
            if !more {
                total.stopped = off;
                break Ok(());
            }
            let keys = batch_keys(&body);
            match server.send(body, Some(&label)).await {
                Ok(sent) if sent.full => {
                    sink.lock().saved.hold_uploads(crate::backend::now_ms());
                    let (game, said) = (&server.game, in_words(sent.said.as_deref()));
                    log::info!("shaders: the shared database of {game} is full{said}, so nothing is sent for a day");
                    break Ok(());
                }
                Ok(sent) if sent.refused => {
                    let (game, count, said) = (&server.game, keys.len(), in_words(sent.said.as_deref()));
                    log::warn!("shaders: {game}: peebify.net refused a batch of {count}{said}; it isn't sent for a week");
                    failed.extend(turned_away(&keys, &sent));
                    refused.add(keys.into_iter().map(|(_, key)| key), crate::backend::now_ms());
                }
                Ok(sent) => {
                    total.accepted += sent.accepted;
                    total.duplicates += sent.duplicates;
                    total.rejected += sent.rejected;
                    failed.extend(turned_away(&keys, &sent));
                    refused.add(sent.rejected_keys, crate::backend::now_ms());
                }
                Err(failure) => break Err(failure),
            }
        }
        next = after;
    };
    if total.stopped {
        log::info!("shaders: {}: uploading stopped because sharing was turned off", server.game);
    }
    if !failed.is_empty() {
        let (game, count) = (&server.game, failed.len());
        log::info!("shaders: {game}: {count} recorded shaders couldn't be read back, checked or sent, so their pipelines stay");
    }
    set_uploading(app, false);
    save_refused(server, dir, refused).await;
    result.map(|()| total)
}

// Saves the refused list off the async thread, logging a failure instead of returning it.
async fn save_refused(server: &Server, dir: &Path, refused: Refused) {
    let folder = dir.to_path_buf();
    let saved = host::spawn_blocking(move || refused.save(&folder)).await;
    if let Ok(Err(e)) = saved {
        log::warn!("shaders: {}: the list of refused shared entries could not be saved: {e}", server.game);
    }
}

#[cfg(test)]
mod tests;
