// ------------ Custom Media ------------
// Which icon or wallpaper a game shows: the user's pick, the server's, the built-in one, or the game's gradient while
// its still is not shipped. A local file is shown only when the interface may open it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use peebify_ui::image::Source;
use peebify_ui::look::Fill;

use crate::backend::system::fs_util::ui_may_open;
use crate::views::data::games::{game, GameId};
use super::assets;
use super::ipc::{MediaSlice, MediaType, RemoteMedia};

#[derive(Clone, Debug, PartialEq)]
pub enum MediaSrc {
    Image(Source),
    Video(PathBuf),
    Gradient { wash: Fill, glow: Fill },
}

const VIDEO_EXT: [&str; 4] = ["mp4", "webm", "mov", "m4v"];

// Tells whether a path names a video file by its extension, ignoring case.
fn is_video_path(path: &str) -> bool {
    let ext = Path::new(path).extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    ext.is_some_and(|ext| VIDEO_EXT.contains(&ext.as_str()))
}

// Returns the path as a file the interface may open, or nothing when it is not allowed.
fn openable(path: &str) -> Option<PathBuf> {
    let path = PathBuf::from(path);
    ui_may_open(&path).then_some(path)
}

// Returns the user's own file path from a media choice, or nothing when no custom file is set.
fn custom_path(slice: Option<&MediaSlice>) -> Option<&str> {
    let slice = slice.filter(|slice| slice.kind == MediaType::Custom)?;
    slice.path.as_deref().filter(|path| !path.is_empty())
}

// Returns a local file as a video or image source, or nothing when the interface may not open it.
fn local(path: &str) -> Option<MediaSrc> {
    let file = openable(path)?;
    Some(if is_video_path(path) { MediaSrc::Video(file) } else { MediaSrc::Image(Source::File(file)) })
}

// ------------ Icons ------------
// A custom icon when one is set and may be opened, else the built-in one, which is also what a failed custom icon
// falls back to.

// Returns a game's custom icon when one is set and may be opened, else its built-in icon.
pub fn icon_src_for(id: GameId, icons: &HashMap<GameId, MediaSlice>) -> Option<Source> {
    let custom = custom_path(icons.get(&id)).and_then(openable).map(Source::File);
    custom.or_else(|| icon_fallback(id))
}

// Returns a game's built-in icon, also used when a custom icon fails to load.
pub fn icon_fallback(id: GameId) -> Option<Source> {
    assets::source(game(id).icon)
}

// ------------ Wallpapers ------------
// A custom wallpaper wins (a video by its extension); then the server's animation when animation is on, else its
// still (or a wallpaper that is no video); then the built-in still, or the game's gradient when none is shipped.

// Picks a game's wallpaper: the custom one, the server's, the built-in still, or its gradient.
pub fn wallpaper_for(id: GameId, slice: Option<&MediaSlice>, remote: Option<&RemoteMedia>, animated: bool) -> MediaSrc {
    if let Some(custom) = custom_path(slice).and_then(local) {
        return custom;
    }
    let remote_wallpaper = remote.and_then(|remote| remote.wallpaper.as_deref());
    let still = remote
        .and_then(|remote| remote.still.as_deref())
        .or_else(|| remote_wallpaper.filter(|wallpaper| !is_video_path(wallpaper)));
    let remote_path = remote_wallpaper.filter(|_| animated).or(still);
    if let Some(found) = remote_path.and_then(local) {
        return found;
    }
    let shown = game(id);
    match assets::source(shown.wallpaper_static) {
        Some(built_in) => MediaSrc::Image(built_in),
        None => MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
    }
}

// ------------ Tests ------------
// The server's animation plays, a still stands in when animation is off, a custom wallpaper leads, a game whose still
// is not shipped shows its gradient, and icons fall back to the built-in one.

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> RemoteMedia {
        RemoteMedia { wallpaper: Some("C:/cache/dna/loop.mp4".to_string()), still: None }
    }

    #[test]
    fn plays_the_servers_animated_wallpaper() {
        let shown = wallpaper_for(GameId::Dna, None, Some(&remote()), true);
        assert_eq!(shown, MediaSrc::Video(PathBuf::from("C:/cache/dna/loop.mp4")));
    }

    #[test]
    fn falls_back_to_the_bundled_still_when_animation_is_off_and_the_server_has_no_still() {
        let shown = wallpaper_for(GameId::Dna, None, Some(&remote()), false);
        let built_in = assets::source("/icons/wallpaper_dna_noneanimated.webp").unwrap();
        assert_eq!(shown, MediaSrc::Image(built_in));
    }

    #[test]
    fn keeps_a_custom_wallpaper_ahead_of_the_servers_animation() {
        let custom = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".to_string()) };
        let shown = wallpaper_for(GameId::Dna, Some(&custom), Some(&remote()), true);
        assert_eq!(shown, MediaSrc::Image(Source::File(PathBuf::from("C:/pics/mine.png"))));
    }

    #[test]
    fn a_game_whose_still_is_not_shipped_shows_its_gradient() {
        let shown = wallpaper_for(GameId::Wuwa, None, None, true);
        let fallback = game(GameId::Wuwa).wallpaper_fallback;
        if assets::source(game(GameId::Wuwa).wallpaper_static).is_none() {
            assert_eq!(shown, MediaSrc::Gradient { wash: fallback.wash(), glow: fallback.glow() });
        }
        let still = RemoteMedia { wallpaper: Some("C:/cache/wuwa/still.webp".to_string()), still: None };
        let from_server = wallpaper_for(GameId::Wuwa, None, Some(&still), false);
        assert_eq!(from_server, MediaSrc::Image(Source::File(PathBuf::from("C:/cache/wuwa/still.webp"))));
    }

    #[test]
    fn a_default_or_unopenable_custom_icon_falls_back_to_the_built_in_one() {
        let built_in = icon_fallback(GameId::Zzz);
        assert!(built_in.is_some());
        assert_eq!(icon_src_for(GameId::Zzz, &HashMap::new()), built_in);
        let relative = MediaSlice { kind: MediaType::Custom, path: Some("icon.png".to_string()) };
        assert_eq!(icon_src_for(GameId::Zzz, &HashMap::from([(GameId::Zzz, relative)])), built_in);
        let custom = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/zzz.webp".to_string()) };
        let picked = icon_src_for(GameId::Zzz, &HashMap::from([(GameId::Zzz, custom)]));
        assert_eq!(picked, Some(Source::File(PathBuf::from("C:/pics/zzz.webp"))));
        assert!(is_video_path("C:/a/B.MOV") && !is_video_path("C:/a/b.png"));
    }
}
