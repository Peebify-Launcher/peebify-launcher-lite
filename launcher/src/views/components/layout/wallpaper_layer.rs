// ------------ Wallpaper Layer ------------
// The active game's background (own, server or built-in, over its gradient, under a scrim), playing only on Home while
// seen, its still after a minute not playing (at once when a game runs), failed ones retried; the boot reveal.

use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input};
use peebify_ui::image::ImageLook;
use peebify_ui::look::{BoxLook, Content, Dim, Edges, Fill, Position, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::thread::Ui;
use peebify_ui::{motion, video, window, Color};

use crate::views::app::Cx;
use crate::views::components::ui::crossfade_media::{CrossfadeMedia, CrossfadeProps, MediaOut, Wave};
use crate::views::data::games::{game, GameId};
use crate::views::lib::assets;
use crate::views::lib::custom_media::{wallpaper_for, MediaSrc};
use crate::views::lib::page_preload::media_look;
use crate::views::store::ui_store::{seen, View};
use crate::views::store::Changed;

pub const PARK_AFTER: Duration = Duration::from_secs(60);
const WAVE_WINDOW: Duration = Duration::from_millis(1500);
const FIRST_PAINT_CAP: Duration = Duration::from_millis(1500);
const BACKSTOP: Duration = Duration::from_secs(8);
const RETRY_AFTER: Duration = Duration::from_secs(5);
const RECENT: Duration = Duration::from_secs(600);
const TRIES: usize = 3;

// Returns the store changes that make the wallpaper update.
pub fn reads() -> Changed {
    Changed::UI | Changed::SETTINGS | Changed::CUSTOMIZATION | Changed::REMOTE | Changed::GAMES
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Returns the scrim gradient, darkening the top a little and the bottom more.
fn scrim() -> Fill {
    let ink = |a| Color { r: 8, g: 8, b: 12, a };
    Fill::Linear { angle: 180.0, stops: vec![(0.0, ink(0.28)), (0.3, ink(0.0)), (1.0, ink(0.45))] }
}

// ------------ Game Switch Wave ------------
// For 1.5 s after a game switch, the wallpaper (on Home only), news banner and Games banner read the clicked icon.
// Each measures from its own corner with the radius reaching the window's farthest corner, so they share one front.

#[derive(Default)]
struct SwitchWave {
    point: Option<(f32, f32, Instant)>,
    stamp: u64,
}

// Notes where the clicked game icon is so the wallpaper and banners can wave from it.
pub fn start_game_switch_wave(ui: &mut Ui, x: f32, y: f32, now: Instant) {
    let wave = ui.slot::<SwitchWave>();
    wave.stamp += 1;
    wave.point = Some((x, y, now));
}

// Returns the current game switch wave seen from the given corner, or nothing once it has passed.
pub fn game_switch_wave(ui: &mut Ui, now: Instant, origin: (f32, f32), window: (f32, f32)) -> Option<Wave> {
    let wave = ui.slot::<SwitchWave>();
    let (x, y, at) = wave.point?;
    wave_at((x, y), now.saturating_duration_since(at), origin, window, wave.stamp)
}

// Returns the wave from a point reaching the window's farthest corner, or nothing after 1.5 s.
fn wave_at(point: (f32, f32), age: Duration, origin: (f32, f32), window: (f32, f32), stamp: u64) -> Option<Wave> {
    if age > WAVE_WINDOW {
        return None;
    }
    let (x, y) = point;
    let r = (x.max(window.0 - x)).hypot(y.max(window.1 - y));
    Some(Wave { x: x - origin.0, y: y - origin.1, r, at: stamp })
}

// ------------ Boot Reveal ------------
// The window stays hidden until the first wallpaper paints and first-run setup is decided, at most 1.5 s.
// The backend then shows it as the start asks, and its failsafe shows a still hidden window after 8 s.

pub struct Reveal {
    done: bool,
    painted: bool,
    settled: bool,
    cap: Option<u32>,
    backstop: Option<u32>,
}

impl Reveal {
    // Starts waiting for the first paint, with the 1.5 s cap and the 8 s failsafe timers.
    pub fn start(cx: &mut Cx) -> Reveal {
        Reveal {
            done: false,
            painted: false,
            settled: false,
            cap: Some(cx.timer(FIRST_PAINT_CAP)),
            backstop: Some(cx.timer(BACKSTOP)),
        }
    }

    // Tells whether the window has been shown.
    pub fn revealed(&self) -> bool {
        self.done
    }

    // Notes that the first wallpaper has painted and shows the window if setup is decided too.
    pub fn painted(&mut self) {
        self.painted = true;
        self.ready();
    }

    // Notes that first-run setup is decided and shows the window if the wallpaper has painted too.
    pub fn settled(&mut self) {
        self.settled = true;
        self.ready();
    }

    // Tells whether the window is still hidden with both the paint and setup ready.
    fn due(&self) -> bool {
        !self.done && self.painted && self.settled
    }

    // Tells the backend the views are ready to show, once both conditions are met.
    fn ready(&mut self) {
        if !self.due() {
            return;
        }
        self.done = true;
        self.cap = None;
        if let Some(app) = crate::views::host() {
            crate::backend::system::window_manager::native_window::views_ready(app);
        }
    }

    // Handles the cap timer, which shows the window anyway, and the failsafe timer.
    pub fn event(&mut self, event: &Event) -> bool {
        let Event::Timer(id) = event else {
            return false;
        };
        if self.cap == Some(*id) {
            (self.painted, self.settled) = (true, true);
            self.ready();
            return true;
        }
        if self.backstop == Some(*id) {
            self.backstop = None;
            if let Some(app) = crate::views::host() {
                crate::backend::system::window_manager::native_window::failsafe(app);
            }
            return true;
        }
        false
    }
}

// ------------ Failed Sources ------------
// A source that failed gives way to the next one down until it is tried again: 5 s after it failed and whenever the
// window comes back, unless it failed three times in the last ten minutes.

#[derive(Debug, Default)]
struct Failures {
    kept: Vec<(MediaSrc, Vec<Instant>, bool)>,
}

impl Failures {
    // Records a source's failure and tells whether it may be retried, false after three in ten minutes.
    fn failed(&mut self, src: MediaSrc, now: Instant) -> bool {
        let at = match self.kept.iter().position(|(kept, _, _)| *kept == src) {
            Some(at) => at,
            None => {
                self.kept.push((src, Vec::new(), true));
                self.kept.len() - 1
            }
        };
        let (_, times, skipped) = &mut self.kept[at];
        times.retain(|when| now.saturating_duration_since(*when) < RECENT);
        times.push(now);
        *skipped = true;
        times.len() < TRIES
    }

    // Tells whether a failed source is being skipped for now.
    fn skips(&self, src: &MediaSrc) -> bool {
        self.kept.iter().any(|(kept, _, skipped)| kept == src && *skipped)
    }

    // Lets failed sources be tried again unless they failed three times recently, forgetting old failures.
    fn retry(&mut self, now: Instant) {
        for (_, times, skipped) in &mut self.kept {
            times.retain(|when| now.saturating_duration_since(*when) < RECENT);
            *skipped = times.len() >= TRIES;
        }
        self.kept.retain(|(_, times, _)| !times.is_empty());
    }
}

// ------------ The Layer ------------

pub struct WallpaperLayer {
    pub node: NodeId,
    wash: NodeId,
    glow: NodeId,
    media: Option<CrossfadeMedia>,
    game: Option<GameId>,
    failures: Failures,
    retry: Option<u32>,
    suspended: bool,
    idle: bool,
    parked: bool,
    park: Option<u32>,
}

// Tells whether the wallpaper is not playing, because of power save or not being on a seen Home.
fn unplayed(suspended: bool, on_home: bool, seen: bool) -> bool {
    suspended || !(on_home && seen)
}

// Adds a full-size box with the given fill.
fn plant_fill(scene: &mut Scene, parent: NodeId, fill: Fill) -> NodeId {
    let node = scene.add(parent, Content::Box(BoxLook { fill, ..BoxLook::default() }));
    scene.set_style(node, filled());
    node
}

impl WallpaperLayer {
    // Builds the wallpaper layer with the game's gradient wash and glow under the media.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> WallpaperLayer {
        let (node, wash, glow) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, filled());
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                let wash = plant_fill(scene, node, Fill::None);
                let glow = plant_fill(scene, node, Fill::None);
                (node, wash, glow)
            }
            None => (parent, parent, parent),
        };
        WallpaperLayer {
            node,
            wash,
            glow,
            media: None,
            game: None,
            failures: Failures::default(),
            retry: None,
            suspended: false,
            idle: false,
            parked: false,
            park: None,
        }
    }

    // Follows power save, idling and the active game, showing the right wallpaper once the stores load.
    pub fn update(&mut self, cx: &mut Cx, focused: bool) {
        let (id, suspended) = (cx.stores.ui.active_game, cx.stores.ui.power_save);
        if suspended != self.suspended {
            self.suspended = suspended;
            video::hidden(cx.ui, suspended);
            if !suspended {
                self.failures.retry(cx.now);
            }
        }
        let idle = unplayed(suspended, cx.stores.ui.active_view == View::Home, seen(&cx.stores.ui, focused));
        if idle != self.idle {
            self.idle = idle;
            match idle {
                true => self.park = Some(cx.timer(PARK_AFTER)),
                false => (self.park, self.parked) = (None, false),
            }
        }
        if self.game != Some(id) {
            self.game = Some(id);
            let fallback = &game(id).wallpaper_fallback;
            let (wash, glow) = (fallback.wash(), fallback.glow());
            if let Some(scene) = cx.scene() {
                scene.set_content(self.wash, Content::Box(BoxLook { fill: wash, ..BoxLook::default() }));
                scene.set_content(self.glow, Content::Box(BoxLook { fill: glow, ..BoxLook::default() }));
            }
        }
        let stores = &cx.stores;
        let ready = stores.settings.hydrated && stores.customization.hydrated && stores.remote.media_hydrated;
        if !ready {
            return;
        }
        let props = self.props(cx, focused);
        match self.media.as_mut() {
            Some(media) => media.set(cx, props),
            None => {
                let media = CrossfadeMedia::plant(cx, self.node, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(media.node, 2);
                    let shade = plant_fill(scene, self.node, scrim());
                    scene.reorder(shade, 3);
                }
                self.media = Some(media);
            }
        }
    }

    // Swaps to the still at once while power save is on, doing nothing if already parked.
    pub fn park_now(&mut self, cx: &mut Cx, focused: bool) {
        if !self.suspended || self.parked {
            return;
        }
        (self.park, self.parked) = (None, true);
        self.update(cx, focused);
    }

    // Returns the still image of the newest wallpaper, or nothing while a video plays.
    pub fn still(&self) -> Option<ImageLook> {
        let media = self.media.as_ref()?;
        let newest = media.newest()?;
        let playing = matches!(newest, MediaSrc::Video(_)) && media.showing() == Some(newest);
        media_look(newest).filter(|_| !playing)
    }

    // Handles park and retry timers and media results, telling whether the wallpaper became ready.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, focused: bool) -> Option<bool> {
        if let Event::Timer(id) = event {
            if self.park == Some(*id) {
                self.park = None;
                self.parked = self.idle;
                self.update(cx, focused);
                return Some(false);
            }
            if self.retry == Some(*id) {
                self.retry = None;
                self.failures.retry(cx.now);
                self.update(cx, focused);
                return Some(false);
            }
        }
        match self.media.as_mut()?.event(cx, event)? {
            MediaOut::Ready => Some(true),
            MediaOut::Failed(src) => {
                if self.failures.failed(src, cx.now) {
                    self.retry = Some(cx.timer(RETRY_AFTER));
                }
                self.update(cx, focused);
                Some(false)
            }
        }
    }

    // Returns the wallpaper to show, the first source not skipped, and whether it plays and waves.
    fn props(&self, cx: &mut Cx, focused: bool) -> CrossfadeProps {
        let stores = &cx.stores;
        let id = stores.ui.active_game;
        let animated = stores.settings.value("animatedWallpaper") != "false";
        let slice = stores.customization.wallpaper.get(&id);
        let remote = stores.remote.media.get(&id);
        let parked = self.parked;
        let shown = game(id);
        let built_in = assets::source(shown.wallpaper_static).map_or_else(
            || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
            MediaSrc::Image,
        );
        let candidates =
            [wallpaper_for(id, slice, remote, animated && !parked), wallpaper_for(id, None, remote, false), built_in];
        let src = candidates.iter().find(|src| !self.failures.skips(src)).unwrap_or(&candidates[2]).clone();
        let on_home = stores.ui.active_view == View::Home;
        let playing = !self.suspended && on_home && seen(&stores.ui, focused);
        let client = window::client(cx.ui, cx.window);
        let waves = on_home && !motion::reduced();
        let wave = if waves { game_switch_wave(cx.ui, cx.now, (0.0, 0.0), (client.w, client.h)) } else { None };
        CrossfadeProps {
            src,
            playing,
            instant: self.suspended,
            wave,
            mask: None,
            takes_failures: true,
            at: None,
            quick: false,
        }
    }
}

// ------------ Tests ------------
// The wave's reach and its 1.5 s window, a full wave covering every device pixel at each scale, the pour's start
// square, the scrim's stops, failed sources tried again, and what the boot reveal waits for.

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn the_window_is_revealed_once_the_wallpaper_painted_and_setup_is_decided() {
        let reveal = |painted, settled| Reveal { done: false, painted, settled, cap: None, backstop: None };
        assert!(reveal(true, true).due());
        assert!(!reveal(true, false).due() && !reveal(false, true).due());
        assert!(!Reveal { done: true, ..reveal(true, true) }.due());
    }

    #[test]
    fn a_failed_source_is_tried_again_until_it_fails_three_times_in_ten_minutes() {
        let (now, video) = (Instant::now(), MediaSrc::Video(PathBuf::from("C:/cache/wuwa/loop.mp4")));
        let still = MediaSrc::Image(peebify_ui::image::Source::File(PathBuf::from("C:/cache/wuwa/still.webp")));
        let mut failures = Failures::default();
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now));
        assert!(failures.skips(&video) && !failures.skips(&still));
        failures.retry(now + RETRY_AFTER);
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now + RETRY_AFTER));
        assert!(!failures.failed(video.clone(), now + RETRY_AFTER * 2));
        failures.retry(now + RETRY_AFTER * 3);
        assert!(failures.skips(&video));
        failures.retry(now + RECENT + RETRY_AFTER);
        assert!(!failures.skips(&video));
        failures.retry(now + RECENT * 2);
        assert!(failures.kept.is_empty());
    }

    #[test]
    fn the_wallpaper_waits_to_park_whenever_it_is_not_playing() {
        assert!(!unplayed(false, true, true));
        assert!(unplayed(true, true, true));
        assert!(unplayed(false, false, true));
        assert!(unplayed(false, true, false));
        assert_eq!(PARK_AFTER, Duration::from_secs(60));
    }

    #[test]
    fn the_wave_reaches_the_farthest_corner_and_fades_out_of_reach_after_its_window() {
        let wave = wave_at((30.0, 200.0), Duration::from_millis(100), (0.0, 0.0), (1280.0, 720.0), 3);
        let reach = (1250.0f32).hypot(520.0);
        assert_eq!(wave, Some(Wave { x: 30.0, y: 200.0, r: reach, at: 3 }));
        let banner = wave_at((30.0, 200.0), Duration::ZERO, (60.0, 40.0), (1280.0, 720.0), 3);
        assert_eq!(banner.map(|wave| (wave.x, wave.y)), Some((-30.0, 160.0)));
        assert_eq!(wave_at((30.0, 200.0), Duration::from_millis(1600), (0.0, 0.0), (1280.0, 720.0), 3), None);
    }

    #[test]
    fn a_full_wave_covers_every_device_pixel_of_the_window_at_every_scale() {
        for scale in [1.0f32, 1.25, 1.5, 1.75] {
            for (wide, tall) in [(1280.0f32, 800.0f32), (1921.0, 1201.0), (3840.0, 2091.0), (3840.0, 2160.0)] {
                let window = (wide / scale, tall / scale);
                for point in [(30.0, window.1 * 0.6), (30.0, window.1 - 40.0), (window.0 - 30.0, 30.0)] {
                    let wave = wave_at(point, Duration::ZERO, (0.0, 0.0), window, 1).unwrap();
                    let (cx, cy, r) = (wave.x * scale, wave.y * scale, wave.r * scale);
                    for (px, py) in [(0.5, 0.5), (wide - 0.5, 0.5), (0.5, tall - 0.5), (wide - 0.5, tall - 0.5)] {
                        let inside = r - (px - cx).hypot(py - cy);
                        assert!(inside > 0.25, "scale {scale}, {wide}x{tall} from {point:?}: ({px}, {py}) {inside}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_scrim_darkens_the_top_a_little_and_the_bottom_more() {
        let Fill::Linear { angle, stops } = scrim() else {
            panic!("the scrim is a linear gradient");
        };
        assert_eq!(
            (angle, stops.iter().map(|(at, color)| (*at, color.a)).collect::<Vec<_>>()),
            (180.0, vec![(0.0, 0.28), (0.3, 0.0), (1.0, 0.45)])
        );
    }
}
