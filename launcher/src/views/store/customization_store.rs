// ------------ Customization Store ------------
// Per-game looks and settings: wallpaper, game icon, graphics API, download quality, voice pack and playtime color.
// Saves to the backend as you change them and puts a value back when its save fails.

use std::collections::HashMap;
use std::time::Duration;

use peebify_ui::Color;
use serde_json::json;

use super::{Changed, Stores};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game_color, GameId, GraphicsApi, ResourceQuality};
use crate::views::lib::ipc::{
    get_customization, save_game_icon, save_wallpaper, set_config_value, Customization, MediaSlice, VoicePackLanguage,
};

const PLAYTIME_COLOR_PERSIST_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaSection {
    Wallpaper,
    GameIcons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigSection {
    GraphicsApi,
    ResourceQuality,
    VoicePack,
}

impl ConfigSection {
    // Returns the per-game config key this section is saved under.
    fn key(self) -> &'static str {
        match self {
            ConfigSection::GraphicsApi => "graphicsApi",
            ConfigSection::ResourceQuality => "resourceQuality",
            ConfigSection::VoicePack => "voicePackLanguage",
        }
    }
}

struct ConfigWrites {
    latest: u64,
    pending: u32,
    saved: Option<String>,
    saved_seq: u64,
}

// ------------ The Store ------------
// A failed media save rolls back only while it is still the newest write of that slice and still shows.
// A failed config save puts back the last value the backend took, and only when no newer write was made.

#[derive(Default)]
pub struct CustomizationStore {
    pub wallpaper: HashMap<GameId, MediaSlice>,
    pub game_icons: HashMap<GameId, MediaSlice>,
    pub graphics_api: HashMap<GameId, GraphicsApi>,
    pub resource_quality: HashMap<GameId, ResourceQuality>,
    pub voice_pack: HashMap<GameId, VoicePackLanguage>,
    pub playtime_color: HashMap<GameId, String>,
    pub hydrated: bool,
    media_writes: HashMap<(MediaSection, GameId), u64>,
    config_writes: HashMap<(ConfigSection, GameId), ConfigWrites>,
    seq: u64,
    color_timers: HashMap<GameId, u64>,
}

pub struct MediaWrite {
    pub n: u64,
    pub previous: Option<MediaSlice>,
}

impl CustomizationStore {
    // Takes the customization read from the backend, keeping what the store had when the read failed.
    pub fn apply(&mut self, read: Option<Customization>) {
        if let Some(read) = read {
            self.wallpaper = read.wallpaper;
            self.game_icons = read.game_icons;
            self.graphics_api = read.graphics_api;
            self.resource_quality = read.resource_quality;
            self.voice_pack = read.voice_pack;
            self.playtime_color = read.playtime_color;
        }
        self.hydrated = true;
    }

    // Returns the game's playtime colour, using the custom one when set.
    pub fn game_color(&self, id: &str) -> Color {
        let custom = id.parse::<GameId>().ok().and_then(|known| self.playtime_color.get(&known));
        game_color(id, custom.map(String::as_str))
    }

    // Returns the wallpaper or game icon map for a media section.
    fn media(&mut self, section: MediaSection) -> &mut HashMap<GameId, MediaSlice> {
        match section {
            MediaSection::Wallpaper => &mut self.wallpaper,
            MediaSection::GameIcons => &mut self.game_icons,
        }
    }

    // Shows a new media slice at once and returns the write number with the slice it replaced.
    pub fn begin_media(&mut self, section: MediaSection, id: GameId, slice: MediaSlice) -> MediaWrite {
        self.seq += 1;
        let n = self.seq;
        self.media_writes.insert((section, id), n);
        let previous = self.media(section).insert(id, slice);
        MediaWrite { n, previous }
    }

    // Puts the previous slice back after a failed save if this write is still newest and shown.
    pub fn settle_media(
        &mut self,
        section: MediaSection,
        id: GameId,
        slice: &MediaSlice,
        write: MediaWrite,
        saved: bool,
    ) -> bool {
        let newest = self.media_writes.get(&(section, id)) == Some(&write.n);
        if newest {
            self.media_writes.remove(&(section, id));
        }
        if saved || !newest || self.media(section).get(&id) != Some(slice) {
            return false;
        }
        match write.previous {
            Some(previous) => self.media(section).insert(id, previous),
            None => self.media(section).remove(&id),
        };
        true
    }

    // Returns a config section's current value for a game as saved text.
    fn config_value(&self, section: ConfigSection, id: GameId) -> Option<String> {
        match section {
            ConfigSection::GraphicsApi => self.graphics_api.get(&id).map(|api| api.as_str().to_string()),
            ConfigSection::ResourceQuality => self.resource_quality.get(&id).map(|q| q.as_str().to_string()),
            ConfigSection::VoicePack => self.voice_pack.get(&id).map(|language| language.as_str().to_string()),
        }
    }

    // Sets or clears a config section's value for a game from its saved text.
    fn put_config(&mut self, section: ConfigSection, id: GameId, value: Option<&str>) {
        fn put<T>(map: &mut HashMap<GameId, T>, id: GameId, value: Option<T>) {
            match value {
                Some(value) => map.insert(id, value),
                None => map.remove(&id),
            };
        }
        match section {
            ConfigSection::GraphicsApi => put(&mut self.graphics_api, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::ResourceQuality => put(&mut self.resource_quality, id, value.and_then(|v| v.parse().ok())),
            ConfigSection::VoicePack => put(&mut self.voice_pack, id, value.and_then(|v| v.parse().ok())),
        }
    }

    // Shows a new config value at once and returns its write number, remembering the last saved one.
    pub fn begin_config(&mut self, section: ConfigSection, id: GameId, value: &str) -> u64 {
        self.seq += 1;
        let n = self.seq;
        let saved = self.config_value(section, id);
        let writes = self.config_writes.entry((section, id)).or_insert(ConfigWrites {
            latest: n,
            pending: 0,
            saved,
            saved_seq: 0,
        });
        writes.latest = n;
        writes.pending += 1;
        self.put_config(section, id, Some(value));
        n
    }

    // Puts the last value the backend took back after a failed save, unless a newer write was made.
    pub fn settle_config(&mut self, section: ConfigSection, id: GameId, value: &str, n: u64, saved: bool) -> bool {
        let Some(writes) = self.config_writes.get_mut(&(section, id)) else {
            return false;
        };
        writes.pending = writes.pending.saturating_sub(1);
        let (latest, back) = (writes.latest, writes.saved.clone());
        if saved && n > writes.saved_seq {
            writes.saved = Some(value.to_string());
            writes.saved_seq = n;
        }
        if writes.pending == 0 {
            self.config_writes.remove(&(section, id));
        }
        if saved || latest != n || self.config_value(section, id).as_deref() != Some(value) {
            return false;
        }
        self.put_config(section, id, back.as_deref());
        true
    }

    // Shows a new playtime colour at once and returns the number that its delayed save waits on.
    pub fn begin_color(&mut self, id: GameId, color: Option<&str>) -> u64 {
        match color.filter(|color| !color.is_empty()) {
            Some(color) => self.playtime_color.insert(id, color.to_string()),
            None => self.playtime_color.remove(&id),
        };
        self.seq += 1;
        self.color_timers.insert(id, self.seq);
        self.seq
    }

    // Tells whether this colour change is still the newest, so its save should go ahead.
    pub fn color_due(&mut self, id: GameId, n: u64) -> bool {
        let due = self.color_timers.get(&id) == Some(&n);
        if due {
            self.color_timers.remove(&id);
        }
        due
    }
}

// ------------ Reading and Saving ------------

// Reads every game's customization from the backend, then runs the follow-up.
pub fn hydrate(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    get_customization(cx, move |cx, screens, read| {
        cx.stores.customization.apply(read);
        cx.stores.changed.insert(Changed::CUSTOMIZATION);
        then(cx, screens);
    });
}

// Marks the customization as changed.
fn mark(stores: &mut Stores) {
    stores.changed.insert(Changed::CUSTOMIZATION);
}

// Shows a wallpaper or game icon at once and saves it, rolling it back if the save fails.
fn set_media(cx: &mut Cx<'_>, section: MediaSection, id: GameId, slice: MediaSlice) {
    let sent = slice.clone();
    let write = cx.stores.customization.begin_media(section, id, slice.clone());
    mark(cx.stores);
    let settle = move |cx: &mut Cx<'_>, _: &mut Screens, saved: bool| {
        if cx.stores.customization.settle_media(section, id, &slice, write, saved) {
            mark(cx.stores);
        }
    };
    match section {
        MediaSection::Wallpaper => save_wallpaper(cx, id, &sent, settle),
        MediaSection::GameIcons => save_game_icon(cx, id, &sent, settle),
    }
}

// Sets a game's wallpaper and saves it.
pub fn set_wallpaper(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::Wallpaper, id, slice);
}

// Sets a game's icon and saves it.
pub fn set_game_icon(cx: &mut Cx<'_>, id: GameId, slice: MediaSlice) {
    set_media(cx, MediaSection::GameIcons, id, slice);
}

// Shows a per-game config value at once and saves it, putting the old one back on failure.
fn save_config(cx: &mut Cx<'_>, section: ConfigSection, id: GameId, value: &str) {
    let n = cx.stores.customization.begin_config(section, id, value);
    mark(cx.stores);
    let key = format!("games.{}.{}", id.as_str(), section.key());
    let value = value.to_string();
    set_config_value(cx, &key, json!(value), move |cx, _, saved| {
        if cx.stores.customization.settle_config(section, id, &value, n, saved) {
            mark(cx.stores);
        }
    });
}

// Sets a game's graphics API and saves it.
pub fn set_graphics_api(cx: &mut Cx<'_>, id: GameId, api: GraphicsApi) {
    save_config(cx, ConfigSection::GraphicsApi, id, api.as_str());
}

// Sets a game's download quality and saves it.
pub fn set_resource_quality(cx: &mut Cx<'_>, id: GameId, quality: ResourceQuality) {
    save_config(cx, ConfigSection::ResourceQuality, id, quality.as_str());
}

// Sets a game's voice pack language and saves it.
pub fn set_voice_pack(cx: &mut Cx<'_>, id: GameId, language: VoicePackLanguage) {
    save_config(cx, ConfigSection::VoicePack, id, language.as_str());
}

// Sets a game's playtime colour, saving only the last change after a short pause.
pub fn set_playtime_color(cx: &mut Cx<'_>, id: GameId, color: Option<&str>) {
    let n = cx.stores.customization.begin_color(id, color);
    mark(cx.stores);
    let key = format!("games.{}.playtimeColor", id.as_str());
    let Some(color) = color.filter(|color| !color.is_empty()).map(str::to_string) else {
        cx.stores.customization.color_due(id, n);
        set_config_value(cx, &key, json!(""), |_, _, _| {});
        return;
    };
    cx.after(PLAYTIME_COLOR_PERSIST_DELAY, move |cx, _| {
        if cx.stores.customization.color_due(id, n) {
            set_config_value(cx, &key, json!(color), |_, _, _| {});
        }
    });
}

// ------------ Tests ------------
// A failed read keeps what the store had, and saves that fail put back the last value the backend took, leaving a
// newer one alone.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::MediaType;

    fn wuwa_dx11() -> CustomizationStore {
        let mut store = CustomizationStore::default();
        store.graphics_api.insert(GameId::Wuwa, GraphicsApi::Dx11);
        store
    }

    #[test]
    fn keeps_the_customization_in_the_store_when_its_read_fails() {
        let mut store = wuwa_dx11();
        store.voice_pack.insert(GameId::Wuwa, VoicePackLanguage::JaJp);
        store.apply(None);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), Some(&VoicePackLanguage::JaJp));
        assert!(store.hydrated);
    }

    #[test]
    fn put_the_graphics_api_and_voice_pack_back() {
        let mut store = wuwa_dx11();
        let api = store.begin_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12");
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
        let voice = store.begin_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp");
        assert!(store.settle_config(ConfigSection::GraphicsApi, GameId::Wuwa, "dx12", api, false));
        assert!(store.settle_config(ConfigSection::VoicePack, GameId::Wuwa, "ja-jp", voice, false));
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx11));
        assert_eq!(store.voice_pack.get(&GameId::Wuwa), None);
    }

    #[test]
    fn leave_a_newer_graphics_api_alone() {
        let mut store = wuwa_dx11();
        let section = ConfigSection::GraphicsApi;
        let writes: Vec<(u64, &str)> = ["dx12", "dx11", "dx12"]
            .into_iter()
            .map(|api| (store.begin_config(section, GameId::Wuwa, api), api))
            .collect();
        store.settle_config(section, GameId::Wuwa, writes[2].1, writes[2].0, true);
        store.settle_config(section, GameId::Wuwa, writes[1].1, writes[1].0, false);
        store.settle_config(section, GameId::Wuwa, writes[0].1, writes[0].0, false);
        assert_eq!(store.graphics_api.get(&GameId::Wuwa), Some(&GraphicsApi::Dx12));
    }

    #[test]
    fn put_the_setting_back_to_the_last_value_the_backend_took() {
        let mut store = CustomizationStore::default();
        store.resource_quality.insert(GameId::Wuwa, ResourceQuality::Sd);
        let section = ConfigSection::ResourceQuality;
        let hd = store.begin_config(section, GameId::Wuwa, "hd");
        let uhd = store.begin_config(section, GameId::Wuwa, "uhd");
        store.settle_config(section, GameId::Wuwa, "hd", hd, true);
        assert!(store.settle_config(section, GameId::Wuwa, "uhd", uhd, false));
        assert_eq!(store.resource_quality.get(&GameId::Wuwa), Some(&ResourceQuality::Hd));
    }

    #[test]
    fn a_failed_media_save_puts_the_previous_slice_back_unless_a_newer_one_was_set() {
        let mut store = CustomizationStore::default();
        let custom = |path: &str| MediaSlice { kind: MediaType::Custom, path: Some(path.to_string()) };
        let first = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("a.png"));
        assert!(store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("a.png"), first, false));
        assert!(!store.wallpaper.contains_key(&GameId::Zzz));
        let older = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("b.png"));
        let newer = store.begin_media(MediaSection::Wallpaper, GameId::Zzz, custom("c.png"));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("b.png"), older, false));
        assert!(!store.settle_media(MediaSection::Wallpaper, GameId::Zzz, &custom("c.png"), newer, true));
        assert_eq!(store.wallpaper.get(&GameId::Zzz), Some(&custom("c.png")));
    }

    #[test]
    fn only_the_last_color_change_is_saved_and_a_custom_color_paints_the_game() {
        let mut store = CustomizationStore::default();
        let first = store.begin_color(GameId::Hsr, Some("#ff0000"));
        let second = store.begin_color(GameId::Hsr, Some("#00ff00"));
        assert!(!store.color_due(GameId::Hsr, first));
        assert!(store.color_due(GameId::Hsr, second));
        assert_eq!(store.game_color("hsr"), Color { r: 0, g: 255, b: 0, a: 1.0 });
        store.begin_color(GameId::Hsr, None);
        assert_eq!(store.game_color("hsr"), game_color("hsr", None));
    }
}
