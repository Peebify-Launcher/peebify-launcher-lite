// ------------ Game Banner ------------
// The header of the Games tab: the selected game's icon, name and artwork, changing together when another game is
// picked, and the game's animated wallpaper playing in the art while the tab is seen.

use peebify_ui::event::{Access, Event, Hit, Input, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Fill, Shadow, Style};
use peebify_ui::motion;
use peebify_ui::runs::Trim;
use peebify_ui::scene::NodeId;
use peebify_ui::text::LineHeight;
use peebify_ui::{window, Color};

use super::absolute;
use crate::views::app::Cx;
use crate::views::components::layout::wallpaper_layer::{game_switch_wave, PARK_AFTER};
use crate::views::components::ui::crossfade_media::{CrossfadeMedia, CrossfadeProps, MediaOut, Wave};
use crate::views::components::ui::{flow, label, plain_text};
use crate::views::data::games::{game, is_managed, GameId};
use crate::views::lib::assets;
use crate::views::lib::custom_media::{icon_fallback, icon_src_for, wallpaper_for, MediaSrc};
use crate::views::lib::i18n::t;
use crate::views::lib::ipc::{MediaSlice, RemoteMedia};
use crate::views::lib::page_preload::{warm_banners, warm_banners_at};
use crate::views::store::ui_store::{seen, View};
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, art_mask, black, white, Recipe};

const BANNER_RADIUS: f32 = 11.0;
const FOCUS: (f32, f32) = (0.72, 0.28);

// ------------ Looks And Sources ------------
// The glass card and shade (the About banner wears them too), the still art, the icon and the animation.
// A picture that fails to load is skipped for the next one, and the animation is the video Home would play.

// Returns the banner's rounded glass card, which the About banner wears too.
pub fn banner_look() -> Content {
    Content::Glass(GlassLook { radius: Corners::all(BANNER_RADIUS), ..theme::glass(Recipe::BannerArt) })
}

// Returns the shade that darkens the banner toward its bottom edge.
pub fn banner_shade() -> Content {
    let ink = |a: f32| Color { r: 10, g: 12, b: 16, a };
    let stops = vec![(0.0, ink(0.0)), (0.35, ink(0.0)), (1.0, ink(0.72))];
    Content::Box(BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() })
}

// Returns the still art, skipping videos and failed pictures and falling back to the built-in wallpaper.
pub fn art_src(id: GameId, slice: Option<&MediaSlice>, remote: Option<&RemoteMedia>, failed: &[MediaSrc]) -> MediaSrc {
    let candidates = [wallpaper_for(id, slice, remote, false), wallpaper_for(id, None, remote, false)];
    let usable = candidates.into_iter().filter(|src| !matches!(src, MediaSrc::Video(_)));
    if let Some(found) = usable.into_iter().find(|src| !failed.contains(src)) {
        return found;
    }
    let shown = game(id);
    match assets::source(shown.wallpaper_static) {
        Some(still) => MediaSrc::Image(still),
        None => MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
    }
}

// Returns the custom icon unless it failed, else the game's built-in icon or a gradient.
pub fn icon_src(id: GameId, custom: Option<MediaSrc>, failed: &[MediaSrc]) -> MediaSrc {
    let fallback = || {
        let shown = game(id);
        icon_fallback(id).map_or_else(
            || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
            MediaSrc::Image,
        )
    };
    custom.filter(|src| !failed.contains(src)).unwrap_or_else(fallback)
}

// Returns the wallpaper's video while animated wallpapers are on and it has not failed, else nothing.
pub fn motion_src(
    id: GameId,
    slice: Option<&MediaSlice>,
    remote: Option<&RemoteMedia>,
    animated: bool,
    failed: &[MediaSrc],
) -> Option<MediaSrc> {
    let found = wallpaper_for(id, slice, remote, animated);
    (animated && matches!(found, MediaSrc::Video(_)) && !failed.contains(&found)).then_some(found)
}

// Tells whether animated wallpapers are on and motion is not reduced.
pub fn animated(stores: &Stores) -> bool {
    stores.settings.value("animatedWallpaper") != "false" && !motion::reduced()
}

// Returns the game's still art, icon and animation, skipping anything that failed.
pub fn game_sources(stores: &Stores, id: GameId, failed: &[MediaSrc]) -> (MediaSrc, MediaSrc, Option<MediaSrc>) {
    let (slice, remote) = (stores.customization.wallpaper.get(&id), stores.remote.media.get(&id));
    let art = art_src(id, slice, remote, failed);
    let custom = icon_src_for(id, &stores.customization.game_icons).map(MediaSrc::Image);
    (art, icon_src(id, custom, failed), motion_src(id, slice, remote, animated(stores), failed))
}

// Returns the still art and icon for the game picked in Settings.
pub fn sources(cx: &mut Cx, failed: &[MediaSrc]) -> (MediaSrc, MediaSrc) {
    let (art, icon, _) = game_sources(cx.stores, cx.stores.session.settings_game, failed);
    (art, icon)
}

// ------------ Playing ------------
// The animation plays as Home's wallpaper does, only on Settings while the window is seen and not suspended.
// After a minute suspended, or at once when a game runs, it parks on its still and releases its player.

// Tells whether the animation may play, on Settings while the window is seen and not suspended.
pub fn plays(stores: &Stores, suspended: bool) -> bool {
    let ui = &stores.ui;
    !suspended && ui.active_view == View::Settings && seen(ui, ui.focused)
}

#[derive(Debug, Default)]
struct Rest {
    suspended: bool,
    parked: bool,
    park: Option<u32>,
}

impl Rest {
    // Starts the park timer when the window is suspended and parks at once when a game runs meanwhile.
    fn follow(&mut self, cx: &mut Cx) {
        let suspended = cx.stores.ui.power_save;
        if suspended != self.suspended {
            self.suspended = suspended;
            self.parked = false;
            self.park = suspended.then(|| cx.timer(PARK_AFTER));
        }
        if suspended && !cx.stores.games.running.is_empty() {
            (self.park, self.parked) = (None, true);
        }
    }

    // Tells whether the timer is the park timer, parking the animation if the window is still suspended.
    fn fired(&mut self, timer: u32) -> bool {
        if self.park != Some(timer) {
            return false;
        }
        (self.park, self.parked) = (None, self.suspended);
        true
    }
}

// ------------ The Banner ------------
// The art opens with the game-switch wave from the icon clicked, or crossfades in 200 ms when none was noted.
// Icon, name and art change together once decoded, and a newer pick drops what an older one had not shown yet.

pub struct GameBanner {
    pub node: NodeId,
    art_box: NodeId,
    art: CrossfadeMedia,
    icon: CrossfadeMedia,
    name: NodeId,
    line: NodeId,
    failed: Vec<MediaSrc>,
    named: Option<GameId>,
    wave: Option<Wave>,
    warmed: Option<(f32, f32)>,
    rest: Rest,
}

// Returns the art crossfade settings, masked at the focus point with an optional wave.
fn art(src: MediaSrc, playing: bool, wave: Option<Wave>) -> CrossfadeProps {
    let instant = motion::reduced();
    let mask = Some(art_mask());
    CrossfadeProps { src, playing, instant, wave, mask, takes_failures: true, at: Some(FOCUS), quick: true }
}

// Returns the icon crossfade settings, instant under reduced motion.
fn icon(src: MediaSrc) -> CrossfadeProps {
    let instant = motion::reduced();
    CrossfadeProps { src, playing: false, instant, wave: None, mask: None, takes_failures: true, at: None, quick: true }
}

impl GameBanner {
    // Returns the stores whose changes redraw the banner.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LANGUAGE
            | Changed::SETTINGS
            | Changed::UI
            | Changed::GAMES
    }

    // Plants the banner card with its art, shade, icon, name and line, warming every sidebar game first.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<GameBanner> {
        warm_banners(cx);
        let (art_src, icon_src) = sources(cx, &[]);
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let min = (Dim::Auto, Dim::Px(176.0));
        let hairline = Edges::all(1.0);
        let style = Style { direction: Direction::Column, justify: Align::End, min, padding: hairline, ..flow() };
        scene.set_style(node, style);
        scene.set_clip(node, Clip::Rounded(Corners::all(BANNER_RADIUS)));
        let art_box = scene.add(node, Content::Group);
        let right = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Px(1.0), left: Dim::Auto };
        scene.set_style(art_box, absolute(right, (Dim::Pct(62.0), Dim::Auto)));
        scene.set_input(art_box, Input { hit: Hit::None, ..Input::default() });
        let shade = scene.add(node, banner_shade());
        scene.set_style(shade, absolute(Edges::all(Dim::Px(1.0)), (Dim::Auto, Dim::Auto)));
        let content = scene.add(node, Content::Group);
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (24.0, 16.0),
            padding: Edges::all(22.0),
            ..flow()
        };
        scene.set_style(content, style);
        let left = scene.add(content, Content::Group);
        scene.set_style(
            left,
            Style { align: Align::Center, gap: (18.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let drop = Shadow { dx: 0.0, dy: 6.0, blur: 14.0, spread: -6.0, color: black(0.6), inset: false };
        let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.12), inset: false };
        let look = BoxLook { radius: Corners::all(16.0), shadows: vec![ring, drop], ..BoxLook::default() };
        let frame = scene.add(left, Content::Box(look));
        scene.set_style(frame, Style { size: (Dim::Px(72.0), Dim::Px(72.0)), shrink: 0.0, ..flow() });
        let face = scene.add(frame, Content::Group);
        scene.set_style(face, Style { grow: 1.0, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(16.0)));
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = scene.add(words, plain_text());
        scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let line = scene.add(words, plain_text());
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { margin, ..flow() });
        let art_media = CrossfadeMedia::plant(cx, art_box, art(art_src, false, None));
        let icon_media = CrossfadeMedia::plant(cx, face, icon(icon_src));
        let mut banner = GameBanner {
            node,
            art_box,
            art: art_media,
            icon: icon_media,
            name,
            line,
            failed: Vec::new(),
            named: None,
            wave: None,
            warmed: None,
            rest: Rest::default(),
        };
        banner.update(cx, Changed::NONE);
        Some(banner)
    }

    // Shows the picked game's art or video, icon and name, noting the game-switch wave when the game changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        self.rest.follow(cx);
        self.warm(cx);
        let id = cx.stores.session.settings_game;
        if self.named.is_some_and(|named| named != id) {
            self.wave = self.capture_wave(cx);
        }
        let (still, face, moving) = game_sources(cx.stores, id, &self.failed);
        let moving = moving.filter(|_| !self.rest.parked);
        let playing = plays(cx.stores, self.rest.suspended);
        let shown = moving.unwrap_or(still);
        let wave = self.wave;
        self.art.set(cx, art(shown, playing, wave));
        self.icon.set(cx, icon(face));
        if self.named != Some(id) || changed.meets(Changed::LANGUAGE) {
            self.named = Some(id);
            self.name(cx, id);
        }
    }

    // Warms every sidebar game's banner pictures at the art's laid-out size once it is known or changes.
    fn warm(&mut self, cx: &mut Cx) {
        let Some(laid) = cx.scene().and_then(|scene| scene.bounds(self.art_box)) else {
            return;
        };
        let size = (laid.w, laid.h);
        if size.0 > 0.0 && size.1 > 0.0 && self.warmed != Some(size) {
            self.warmed = Some(size);
            warm_banners_at(cx, size);
        }
    }

    // Returns the game-switch wave from the art's corner, or nothing under reduced motion.
    fn capture_wave(&self, cx: &mut Cx) -> Option<Wave> {
        if motion::reduced() {
            return None;
        }
        let origin = cx.scene().and_then(|scene| scene.bounds(self.art_box))?;
        let client = window::client(cx.ui, cx.window);
        game_switch_wave(cx.ui, cx.now, (origin.x, origin.y), (client.w, client.h))
    }

    // Draws the game's name and whether Peebify or the game's own launcher manages it.
    fn name(&mut self, cx: &mut Cx, id: GameId) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let shown = game(id);
        scene.set_access(self.node, Access::new(Role::Region, shown.name));
        let mut name = label(shown.name, theme::display(28.0, 600), white(1.0));
        (name.line_height, name.tracking_em, name.trim) = (LineHeight::Times(1.15), -0.01, Trim::Ellipsis);
        scene.set_content(self.name, Content::Text(name));
        let key = if is_managed(id) {
            "maintenance.selectedGame.managedByPeebify"
        } else {
            "maintenance.selectedGame.managedByOwn"
        };
        let mut line = label(&t(key), theme::sans(13.0, 400), white(0.7));
        line.line_height = LineHeight::Times(18.0 / 13.0);
        scene.set_content(self.line, Content::Text(line));
    }

    // Handles the park timer and media results, skipping a failed source and redrawing when ready.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if self.rest.fired(*timer) {
                self.update(cx, Changed::NONE);
                return true;
            }
        }
        let out = match self.art.event(cx, event) {
            Some(out) => Some(out),
            None => self.icon.event(cx, event),
        };
        match out {
            Some(MediaOut::Failed(src)) => {
                self.failed.push(src);
                self.update(cx, Changed::NONE);
                true
            }
            Some(MediaOut::Ready) => {
                self.update(cx, Changed::NONE);
                true
            }
            None => false,
        }
    }

    // Removes the art and icon crossfades and the banner.
    pub fn remove(self, cx: &mut Cx) {
        self.art.remove(cx);
        self.icon.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The art skips failed pictures and videos, the icon falls back past a failed one, and the animation plays.
// The animation is the wallpaper's video only while animated wallpapers are on, and plays only while seen.

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use peebify_ui::image::Source;

    use super::*;
    use crate::views::lib::ipc::MediaType;

    fn looped() -> RemoteMedia {
        RemoteMedia { wallpaper: Some("C:/cache/dna/loop.mp4".to_string()), still: None }
    }

    #[test]
    fn the_art_skips_a_failed_picture_and_is_never_a_video() {
        let id = GameId::Dna;
        let still = art_src(id, None, None, &[]);
        assert!(matches!(still, MediaSrc::Image(_)));
        let after = art_src(id, None, None, &[still.clone()]);
        assert_eq!(after, still);
        assert!(!matches!(art_src(id, None, Some(&looped()), &[]), MediaSrc::Video(_)));
        let custom = Some(MediaSrc::Image(Source::File("C:/pics/dna.png".into())));
        let icon = icon_src(id, custom.clone(), &[]);
        assert_eq!(Some(icon.clone()), custom);
        assert_ne!(icon_src(id, custom, &[icon]), MediaSrc::Image(Source::File("C:/pics/dna.png".into())));
    }

    #[test]
    fn the_animation_is_the_wallpapers_video_only_while_animated_wallpapers_are_on() {
        let id = GameId::Dna;
        let video = MediaSrc::Video(PathBuf::from("C:/cache/dna/loop.mp4"));
        assert_eq!(motion_src(id, None, Some(&looped()), true, &[]), Some(video.clone()));
        assert_eq!(motion_src(id, None, Some(&looped()), false, &[]), None);
        assert_eq!(motion_src(id, None, Some(&looped()), true, &[video]), None);
        assert_eq!(motion_src(id, None, None, true, &[]), None);
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".to_string()) };
        assert_eq!(motion_src(id, Some(&picture), Some(&looped()), true, &[]), None);
        let clip = MediaSlice { kind: MediaType::Custom, path: Some("C:/clips/mine.webm".to_string()) };
        let mine = Some(MediaSrc::Video(PathBuf::from("C:/clips/mine.webm")));
        assert_eq!(motion_src(id, Some(&clip), None, true, &[]), mine);
        let mut stores = Stores::default();
        stores.settings.values.insert("animatedWallpaper".to_string(), "false".to_string());
        assert!(!animated(&stores));
    }

    #[test]
    fn the_animation_plays_on_settings_while_the_window_is_seen() {
        let mut stores = Stores::default();
        (stores.ui.active_view, stores.ui.focused) = (View::Settings, true);
        assert!(plays(&stores, false) && !plays(&stores, true));
        (stores.ui.focused, stores.ui.covered) = (false, true);
        assert!(!plays(&stores, false));
        stores.ui.covered = false;
        assert!(plays(&stores, false));
        stores.games.running.push(GameId::Zzz);
        assert!(plays(&stores, false), "a running game alone pauses nothing");
        stores.ui.away = true;
        assert!(!plays(&stores, false));
        stores.ui.focused = true;
        assert!(!plays(&stores, false), "the display is off");
        stores.ui.away = false;
        assert!(plays(&stores, false));
        stores.ui.active_view = View::Home;
        assert!(!plays(&stores, false));
    }
}
