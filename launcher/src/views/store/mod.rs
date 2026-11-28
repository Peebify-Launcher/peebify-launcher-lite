// ------------ Stores ------------
// The views' state, one store per area, kept together in Stores, and the bits that say which ones a turn changed.
// Seq is the latest-wins order every optimistic write follows.

pub mod customization_store;
pub mod downloads_store;
pub mod games_store;
pub mod launcher_update_store;
pub mod library_store;
pub mod media_store;
pub mod modal_store;
pub mod mods_store;
pub mod notifications_store;
pub mod overlay_store;
pub mod playtime_store;
pub mod queue_store;
pub mod remote_content_store;
pub mod session_ui_store;
pub mod settings_store;
pub mod shader_store;
pub mod ui_store;

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::BitOr;

use customization_store::CustomizationStore;
use downloads_store::Downloads;
use games_store::GamesStore;
use launcher_update_store::LauncherUpdateStore;
use library_store::LibraryStore;
use media_store::MediaStore;
use modal_store::ModalStore;
use mods_store::{ModsStore, ProfilesStore};
use notifications_store::Notifications;
use overlay_store::OverlayStore;
use playtime_store::PlaytimeStore;
use queue_store::QueueStore;
use remote_content_store::RemoteContent;
use session_ui_store::SessionUiStore;
use settings_store::SettingsStore;
use shader_store::ShaderStore;
use ui_store::UiStore;

// ------------ All Stores ------------
// One per process, shared by every views window, and lent to a turn through `app::with`.

#[derive(Default)]
pub struct Stores {
    pub ui: UiStore,
    pub settings: SettingsStore,
    pub customization: CustomizationStore,
    pub library: LibraryStore,
    pub games: GamesStore,
    pub queue: QueueStore,
    pub downloads: Downloads,
    pub mods: ModsStore,
    pub profiles: ProfilesStore,
    pub modal: ModalStore,
    pub notifications: Notifications,
    pub playtime: PlaytimeStore,
    pub remote: RemoteContent,
    pub media: MediaStore,
    pub session: SessionUiStore,
    pub shaders: ShaderStore,
    pub overlay: OverlayStore,
    pub launcher_update: LauncherUpdateStore,
    pub changed: Changed,
}

// ------------ Changed ------------
// What a turn changed: one bit per store (the launcher update included), plus the loader settings, the FPS unlock state, the language and the shared
// clock. A screen updates when the bits it reads meet these.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changed(u32);

impl Changed {
    pub const NONE: Changed = Changed(0);
    pub const UI: Changed = Changed(1);
    pub const SETTINGS: Changed = Changed(1 << 1);
    pub const CUSTOMIZATION: Changed = Changed(1 << 2);
    pub const LIBRARY: Changed = Changed(1 << 3);
    pub const GAMES: Changed = Changed(1 << 4);
    pub const QUEUE: Changed = Changed(1 << 5);
    pub const DOWNLOADS: Changed = Changed(1 << 6);
    pub const MODS: Changed = Changed(1 << 7);
    pub const PROFILES: Changed = Changed(1 << 8);
    pub const LAUNCHER_UPDATE: Changed = Changed(1 << 12);
    pub const MODAL: Changed = Changed(1 << 13);
    pub const NOTIFICATIONS: Changed = Changed(1 << 14);
    pub const PLAYTIME: Changed = Changed(1 << 15);
    pub const REMOTE: Changed = Changed(1 << 16);
    pub const MEDIA: Changed = Changed(1 << 17);
    pub const SESSION: Changed = Changed(1 << 18);
    pub const SHADERS: Changed = Changed(1 << 19);
    pub const OVERLAY: Changed = Changed(1 << 20);
    pub const LOADER: Changed = Changed(1 << 21);
    pub const FPS: Changed = Changed(1 << 22);
    pub const LANGUAGE: Changed = Changed(1 << 23);
    pub const NOW: Changed = Changed(1 << 24);

    // Adds the given change bits to this set.
    pub fn insert(&mut self, other: Changed) {
        self.0 |= other.0;
    }

    // Tells whether this set shares at least one bit with the other.
    pub fn meets(self, other: Changed) -> bool {
        self.0 & other.0 != 0
    }

    // Empties the set so the next turn starts with nothing changed.
    pub fn clear(&mut self) {
        self.0 = 0;
    }
}

impl BitOr for Changed {
    type Output = Changed;

    // Returns the union of both sets of change bits.
    fn bitor(self, other: Changed) -> Changed {
        Changed(self.0 | other.0)
    }
}

// ------------ Seq ------------
// Latest-wins writes per key: a write applies at once and takes the next number; its reply rolls back only while it
// is still the newest write of its key, and a success confirms only when it is newer than the last confirmed one.

pub struct Seq<K> {
    writes: u64,
    pending: HashMap<K, u64>,
    confirmed: HashMap<K, u64>,
}

impl<K> Default for Seq<K> {
    // Starts with no writes made, none waiting and none confirmed.
    fn default() -> Self {
        Self { writes: 0, pending: HashMap::new(), confirmed: HashMap::new() }
    }
}

impl<K: Eq + Hash> Seq<K> {
    // Records a new write for the key and returns its number, the newest so far.
    pub fn begin(&mut self, key: K) -> u64 {
        self.writes += 1;
        self.pending.insert(key, self.writes);
        self.writes
    }

    // Tells whether a reply is for the key's newest write, and stops waiting on it if so.
    pub fn settle(&mut self, key: &K, n: u64) -> bool {
        let newest = self.pending.get(key) == Some(&n);
        if newest {
            self.pending.remove(key);
        }
        newest
    }

    // Tells whether the key still has a write waiting for its reply.
    pub fn pending(&self, key: &K) -> bool {
        self.pending.contains_key(key)
    }

    // Confirms a write only when it is newer than the last confirmed one for the key.
    pub fn confirm(&mut self, key: K, n: u64) -> bool {
        let newer = self.confirmed.get(&key).is_none_or(|&last| n > last);
        if newer {
            self.confirmed.insert(key, n);
        }
        newer
    }
}

// ------------ Tests ------------
// The bits are distinct, and `Seq` keeps the newest write: an older reply is dropped, an older confirm refused.

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[Changed] = &[
        Changed::UI,
        Changed::SETTINGS,
        Changed::CUSTOMIZATION,
        Changed::LIBRARY,
        Changed::GAMES,
        Changed::QUEUE,
        Changed::DOWNLOADS,
        Changed::MODS,
        Changed::PROFILES,
        Changed::LAUNCHER_UPDATE,
        Changed::MODAL,
        Changed::NOTIFICATIONS,
        Changed::PLAYTIME,
        Changed::REMOTE,
        Changed::MEDIA,
        Changed::SESSION,
        Changed::SHADERS,
        Changed::OVERLAY,
        Changed::LOADER,
        Changed::FPS,
        Changed::LANGUAGE,
        Changed::NOW,
    ];

    #[test]
    fn every_bit_is_one_distinct_bit() {
        let mut seen = Changed::NONE;
        for &bit in ALL {
            assert_eq!(bit.0.count_ones(), 1, "{bit:?}");
            assert!(!seen.meets(bit), "{bit:?} is used twice");
            seen.insert(bit);
        }
        assert_eq!(seen.0.count_ones() as usize, ALL.len());
    }

    #[test]
    fn bits_meet_only_when_they_share_one() {
        let read = Changed::SETTINGS | Changed::LANGUAGE;
        assert!(read.meets(Changed::LANGUAGE));
        assert!(!read.meets(Changed::QUEUE | Changed::NOW));
        assert!(!Changed::NONE.meets(read));
        let mut changed = Changed::QUEUE;
        changed.insert(Changed::SETTINGS);
        assert!(read.meets(changed));
        changed.clear();
        assert_eq!(changed, Changed::NONE);
    }

    #[test]
    fn the_newest_write_settles_and_clears_its_key() {
        let mut seq = Seq::default();
        let n = seq.begin("language");
        assert!(seq.pending(&"language"));
        assert!(!seq.pending(&"timeFormat"));
        assert!(seq.settle(&"language", n));
        assert!(!seq.pending(&"language"));
    }

    #[test]
    fn an_older_reply_is_dropped_while_a_newer_write_waits() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        let other = seq.begin("timeFormat");
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.pending(&"uiScale"));
        assert!(seq.settle(&"uiScale", second));
        assert!(!seq.settle(&"uiScale", first));
        assert!(seq.settle(&"timeFormat", other));
    }

    #[test]
    fn an_older_confirm_is_refused() {
        let mut seq = Seq::default();
        let first = seq.begin("uiScale");
        let second = seq.begin("uiScale");
        assert!(seq.confirm("uiScale", second));
        assert!(!seq.confirm("uiScale", first));
        assert!(!seq.confirm("uiScale", second));
        assert!(seq.confirm("timeFormat", first));
    }
}
