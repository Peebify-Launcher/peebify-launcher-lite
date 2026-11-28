// ------------ Remote Images ------------
// Pictures from the web fetched as bytes for the kit to decode, as the browser did: one request per address however
// many screens wait, a cap on each picture's size, and a small cache of recent pictures held to a total size.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use peebify_ui::image::Source;
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;

use crate::views::app::{self, Cx, Screens};

const MAX_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 48 * 1024 * 1024;

// ------------ Cache ------------
// Recent pictures by address, the least recently used dropped first once the total passes the cap, and all of them
// once the launcher rests or its graphics devices are let go.

#[derive(Default)]
struct Kept {
    entries: VecDeque<(String, Arc<[u8]>)>,
    bytes: usize,
}

impl Kept {
    // Returns a cached picture's bytes and marks it as the most recently used.
    fn get(&mut self, url: &str) -> Option<Arc<[u8]>> {
        let at = self.entries.iter().position(|(kept, _)| kept == url)?;
        let entry = self.entries.remove(at)?;
        let bytes = entry.1.clone();
        self.entries.push_back(entry);
        Some(bytes)
    }

    // Caches a picture's bytes, dropping the least recently used ones while the total is over the cap.
    fn put(&mut self, url: &str, bytes: Arc<[u8]>, cap: usize) {
        if let Some(at) = self.entries.iter().position(|(kept, _)| kept == url) {
            if let Some((_, old)) = self.entries.remove(at) {
                self.bytes = self.bytes.saturating_sub(old.len());
            }
        }
        self.bytes += bytes.len();
        self.entries.push_back((url.to_string(), bytes));
        while self.bytes > cap && self.entries.len() > 1 {
            if let Some((_, dropped)) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(dropped.len());
            }
        }
    }
}

// Wraps a picture's bytes as an image source keyed by a hash of its address.
fn source(url: &str, bytes: Arc<[u8]>) -> Source {
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    Source::Bytes { key: hasher.finish(), bytes }
}

// Tells whether an address is a web address that can be fetched.
fn fetchable(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

// ------------ Fetching ------------
// The first screen to ask starts the request and later ones wait on it, each answered in its own window's turn.
// A snapshot run answers from its fixture's files.

type Then = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, Option<Source>)>;

#[derive(Default)]
struct Images {
    kept: Kept,
    waiting: HashMap<String, Vec<(WindowId, Then)>>,
}

// Drops every cached picture, as when the launcher rests or lets its graphics devices go.
pub fn forget(ui: &mut Ui) {
    ui.slot::<Images>().kept = Kept::default();
}

// Returns a cached picture for the address as an image source, or none when it is not cached.
pub fn cached(ui: &mut Ui, url: &str) -> Option<Source> {
    ui.slot::<Images>().kept.get(url).map(|bytes| source(url, bytes))
}

// Gets a web picture from the cache or the web and hands it to the caller, none when it cannot be fetched.
pub fn fetch(cx: &mut Cx<'_>, url: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Source>) + 'static) {
    if !fetchable(url) {
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, None));
        return;
    }
    if let Some(found) = cached(cx.ui, url) {
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, Some(found)));
        return;
    }
    let window = cx.window;
    let images = cx.ui.slot::<Images>();
    if let Some(waiters) = images.waiting.get_mut(url) {
        waiters.push((window, Box::new(then)));
        return;
    }
    images.waiting.insert(url.to_string(), vec![(window, Box::new(then))]);
    let url = url.to_string();
    #[cfg(debug_assertions)]
    if let Some(bytes) = super::snapshot::remote(&url) {
        cx.ui.after(Duration::ZERO, move |ui| arrived(ui, &url, bytes));
        return;
    }
    crate::backend::system::host::spawn(async move {
        let bytes = download(&url).await;
        crate::backend::system::native::post(move |ui| arrived(ui, &url, bytes));
    });
}

// Downloads a picture's bytes, giving none on an error, an empty answer or one over the size cap.
async fn download(url: &str) -> Option<Arc<[u8]>> {
    let response = crate::backend::system::http::client().get(url).send().await;
    let mut response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            log::warn!("[image] {url} answered {}", response.status());
            return None;
        }
        Err(error) => {
            log::warn!("[image] {url} could not be fetched: {error}");
            return None;
        }
    };
    if response.content_length().is_some_and(|length| length > MAX_IMAGE_BYTES as u64) {
        log::warn!("[image] {url} is larger than {MAX_IMAGE_BYTES} bytes");
        return None;
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_IMAGE_BYTES => bytes.extend_from_slice(&chunk),
            Ok(Some(_)) => {
                log::warn!("[image] {url} is larger than {MAX_IMAGE_BYTES} bytes");
                return None;
            }
            Ok(None) => break,
            Err(error) => {
                log::warn!("[image] {url} stopped arriving: {error}");
                return None;
            }
        }
    }
    (!bytes.is_empty()).then(|| Arc::from(bytes))
}

// Caches a downloaded picture and hands it to every screen that waited for that address.
fn arrived(ui: &mut Ui, url: &str, bytes: Option<Arc<[u8]>>) {
    let images = ui.slot::<Images>();
    if let Some(bytes) = &bytes {
        images.kept.put(url, bytes.clone(), MAX_CACHE_BYTES);
    }
    let waiters = images.waiting.remove(url).unwrap_or_default();
    let found = bytes.map(|bytes| source(url, bytes));
    for (window, then) in waiters {
        let found = found.clone();
        app::with(ui, window, move |cx, screens| then(cx, screens, found));
    }
}

// ------------ Tests ------------
// Only web addresses are fetched, the cache drops its least recently used pictures past its cap, and one address
// always gives the same key.

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(n: usize) -> Arc<[u8]> {
        Arc::from(vec![0u8; n])
    }

    #[test]
    fn only_web_addresses_are_fetched() {
        assert!(fetchable("https://images.gamebanana.com/a.jpg"));
        assert!(fetchable("HTTP://example.com/a.png"));
        assert!(!fetchable("C:/pics/a.png"));
        assert!(!fetchable("file:///C:/a.png"));
        assert!(!fetchable(""));
    }

    #[test]
    fn the_cache_drops_the_least_recently_used_past_its_cap() {
        let mut kept = Kept::default();
        kept.put("a", bytes(4), 10);
        kept.put("b", bytes(4), 10);
        assert!(kept.get("a").is_some());
        kept.put("c", bytes(4), 10);
        assert!(kept.get("b").is_none());
        assert!(kept.get("a").is_some() && kept.get("c").is_some());
        assert_eq!(kept.bytes, 8);
        kept.put("a", bytes(2), 10);
        assert_eq!((kept.bytes, kept.entries.len()), (6, 2));
        kept.put("huge", bytes(40), 10);
        assert_eq!((kept.entries.len(), kept.bytes), (1, 40));
    }

    #[test]
    fn the_cap_takes_the_largest_profile_banner_the_server_keeps_with_room_for_two_and_an_avatar() {
        let banner = 8 * 1024 * 1024;
        assert!(MAX_IMAGE_BYTES > banner);
        let mut kept = Kept::default();
        kept.put("banner", bytes(banner), MAX_CACHE_BYTES);
        kept.put("blurred", bytes(banner), MAX_CACHE_BYTES);
        kept.put("avatar", bytes(5 * 1024 * 1024), MAX_CACHE_BYTES);
        assert_eq!(kept.entries.len(), 3);
    }

    #[test]
    fn one_address_always_gives_the_same_key() {
        let key = |url: &str| match source(url, bytes(1)) {
            Source::Bytes { key, .. } => key,
            _ => 0,
        };
        assert_eq!(key("https://a/1.png"), key("https://a/1.png"));
        assert_ne!(key("https://a/1.png"), key("https://a/2.png"));
    }
}
