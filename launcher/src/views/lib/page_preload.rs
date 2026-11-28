// ------------ Page Preload ------------
// Fetches and decodes what the pages show a little at a time, once the window is shown and while no game runs.
// Pages then open at their final size: launcher-wide reads first, then the picked game's, then the drawer's.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use peebify_ui::image::{self, ImageLook, Source};
use peebify_ui::window;

use super::custom_media::{icon_fallback, icon_src_for, MediaSrc};
use super::hooks::now_ms;
use super::install_preload::warm_install;
use super::ipc_shaders::get_shader_overview;
use super::launcher_hooks::{reads, refresh_remembered, warm_remembered, Remembered};
use super::remote_image;
use crate::views::app::{Cx, Screens};
use crate::views::components::gallery::media::tile_picture;
use crate::views::components::layout::sidebar;
use crate::views::components::settings::appearance_editors::artwork_pictures;
use crate::views::components::settings::home_preview;
use crate::views::components::settings::settings_page::{self, game_sources};
use crate::views::components::settings::about_credits;
use crate::views::data::games::{game, is_managed, GameId};
use crate::views::store::mods_store::{refresh, refresh_profiles};
use crate::views::store::{media_store, Changed, Stores};

const SETTLE: Duration = Duration::from_secs(2);
const GAP: Duration = Duration::from_millis(120);
const RETURN_CAP: Duration = Duration::from_millis(400);
const RETURN_POLL: Duration = Duration::from_millis(16);
const REWARM_AFTER_MS: f64 = 120_000.0;
const THUMB_FETCHES: usize = 4;
const RAIL: f32 = 60.0;
const PAGE_PADDING: f32 = 80.0;
const CONTENT_MAX: f32 = 1260.0;
const BANNER_ART: (f32, f32) = (0.62, 174.0);
const SCROLL_BAR: f32 = 6.0;
const GALLERY_TILES: usize = 24;
const GALLERY_COLUMN: (f32, f32) = (200.0, 12.0);
const HUB_THUMB: (f32, f32) = (64.0, 40.0);
const DRAWER_TILE: (f32, f32) = (190.0, 107.0);
const DRAWER_THUMBS: [(f32, f32); 2] = [(36.0, 36.0), HUB_THUMB];
const ICON_SIDES: [f32; 5] = [22.0, 24.0, 30.0, 36.0, 84.0];

type Step = Box<dyn FnOnce(&mut Cx<'_>)>;
pub type Shown = Rc<Cell<Option<Box<dyn FnOnce()>>>>;

#[derive(Default)]
struct Preload {
    run: u64,
    shown: bool,
    began: bool,
    ticking: bool,
    queue: VecDeque<(Option<u64>, Step)>,
    warmed_at: Option<f64>,
}

// ------------ Pictures ------------
// Pictures are decoded into the kit's cache at the size a page shows them, a video by its first frame.
// Every sidebar game's banner is warmed so picking another game shows its art on that same turn.

// Decodes a picture look into the kit's cache at the given area.
pub fn warm_look(cx: &mut Cx<'_>, look: &ImageLook, area: (f32, f32)) {
    image::warm(cx.ui, cx.window, look, area);
}

// Decodes a picture source into the kit's cache at the given area with its plain look.
pub fn warm_picture(cx: &mut Cx<'_>, source: Source, area: (f32, f32)) {
    warm_look(cx, &ImageLook::of(source), area);
}

// Gives the look to warm for a media source, a video by its first frame, or none for a gradient.
pub fn media_look(src: &MediaSrc) -> Option<ImageLook> {
    match src {
        MediaSrc::Image(source) => Some(ImageLook::of(source.clone())),
        MediaSrc::Video(path) => Some(ImageLook::of(Source::Frame { path: path.clone(), at_ms: 0 })),
        MediaSrc::Gradient { .. } => None,
    }
}

// Warms a media source at the given area, doing nothing for a gradient.
pub fn warm_media(cx: &mut Cx<'_>, src: &MediaSrc, area: (f32, f32)) {
    if let Some(look) = media_look(src) {
        warm_look(cx, &look, area);
    }
}

// Downloads a web picture and warms every look the caller builds from it once it arrives.
pub fn warm_remote(cx: &mut Cx<'_>, url: &str, looks: impl FnOnce(Source) -> Vec<(ImageLook, (f32, f32))> + 'static) {
    remote_image::fetch(cx, url, move |cx, _, source| {
        for (look, area) in source.map(looks).unwrap_or_default() {
            warm_look(cx, &look, area);
        }
    });
}

// Returns the width the pages lay out in, the window less the rail and page padding.
pub fn page_width(cx: &mut Cx<'_>) -> f32 {
    (window::client(cx.ui, cx.window).w - RAIL - PAGE_PADDING).max(0.0)
}

// Returns the Settings column width, the page width less the scroll bar and capped at the content maximum.
pub fn settings_column(cx: &mut Cx<'_>) -> f32 {
    (page_width(cx) - SCROLL_BAR).min(CONTENT_MAX)
}

// Returns the size the Games banner's art box will have in the Settings column.
pub fn banner_art(cx: &mut Cx<'_>) -> (f32, f32) {
    (settings_column(cx) * BANNER_ART.0, BANNER_ART.1)
}

// Warms every sidebar game's banner pictures at the art box size the layout will give.
pub fn warm_banners(cx: &mut Cx<'_>) {
    let art = banner_art(cx);
    warm_banners_at(cx, art);
}

// Warms the banner art, icon and animation first frame of every sidebar game and the one Settings shows.
pub fn warm_banners_at(cx: &mut Cx<'_>, art: (f32, f32)) {
    let mut listed = cx.stores.library.visible.clone();
    listed.push(cx.stores.session.settings_game);
    for id in listed {
        let (still, icon, moving) = game_sources(cx.stores, id, &[]);
        warm_media(cx, &still, art);
        warm_media(cx, &icon, (72.0, 72.0));
        if let Some(moving) = moving {
            warm_media(cx, &moving, art);
        }
    }
}

// Warms the Settings page pictures for its game: banner, icon, Appearance tab, game icons and credits.
fn settings_pictures(cx: &mut Cx<'_>) {
    let id = cx.stores.session.settings_game;
    let (art, icon) = settings_page::sources(cx, &[]);
    let banner = banner_art(cx);
    warm_media(cx, &art, banner);
    warm_media(cx, &icon, (72.0, 72.0));
    warm_appearance(cx);
    let mut listed = cx.stores.library.visible.clone();
    if listed.is_empty() {
        listed = GameId::ALL.to_vec();
    }
    listed.push(id);
    for shown in GameId::ALL {
        let Some(source) = icon_src_for(shown, &cx.stores.customization.game_icons) else {
            continue;
        };
        let sides: &[f32] = if listed.contains(&shown) { &ICON_SIDES } else { &ICON_SIDES[3..4] };
        for side in sides {
            warm_picture(cx, source.clone(), (*side, *side));
        }
    }
    about_credits::warm(cx);
}

// ------------ Appearance ------------
// The Appearance tab's pictures come from the same lists its Home preview and artwork cards draw by.
// Once warmed, they warm again whenever what they show changes, such as a wallpaper picked or reset.

type Pictures = Vec<(ImageLook, (f32, f32))>;

#[derive(Default)]
struct Appearance {
    warmed: Option<Pictures>,
}

// Lists the Appearance tab's pictures for the Settings game from its Home preview and artwork cards.
fn appearance_pictures(cx: &mut Cx<'_>) -> Pictures {
    let id = cx.stores.session.settings_game;
    let column = settings_column(cx);
    let mut pictures = home_preview::pictures(cx.stores, id);
    pictures.extend(artwork_pictures(cx.stores, id, column));
    pictures
}

// Warms the given Appearance pictures and remembers them as the ones last warmed.
fn warm_pictures(cx: &mut Cx<'_>, pictures: Pictures) {
    for (look, area) in &pictures {
        warm_look(cx, look, *area);
    }
    cx.ui.slot::<Appearance>().warmed = Some(pictures);
}

// Warms the Appearance tab's pictures for the game Settings shows.
pub fn warm_appearance(cx: &mut Cx<'_>) {
    let pictures = appearance_pictures(cx);
    warm_pictures(cx, pictures);
}

// Warms the Appearance pictures again when a change alters them, only after they were first warmed.
pub fn appearance_changed(cx: &mut Cx<'_>, changed: Changed) {
    let reads = Changed::CUSTOMIZATION | Changed::REMOTE | Changed::SETTINGS | Changed::SESSION | Changed::LIBRARY;
    if !changed.meets(reads) || cx.ui.slot::<Appearance>().warmed.is_none() {
        return;
    }
    let pictures = appearance_pictures(cx);
    if cx.ui.slot::<Appearance>().warmed.as_ref() != Some(&pictures) {
        warm_pictures(cx, pictures);
    }
}

// Works out the Gallery's tile size from the page width and warms the first capture tiles at it.
fn gallery_pictures(cx: &mut Cx<'_>) {
    let width = page_width(cx);
    let (least, gap) = GALLERY_COLUMN;
    let columns = ((width + gap) / (least + gap)).floor().max(1.0);
    let tile = (width - gap * (columns - 1.0)) / columns;
    capture_tiles(cx, (tile, tile * 9.0 / 16.0));
}

// Warms the capture tiles at the given size, waiting a moment first when the captures are not loaded yet.
fn capture_tiles(cx: &mut Cx<'_>, tile: (f32, f32)) {
    if !cx.stores.media.hydrated {
        cx.after(SETTLE, move |cx, _| warm_tiles(cx, tile));
        return;
    }
    warm_tiles(cx, tile);
}

// Warms the thumbnails of the first gallery captures at the given tile size.
fn warm_tiles(cx: &mut Cx<'_>, tile: (f32, f32)) {
    let items: Vec<_> = cx.stores.media.items.iter().take(GALLERY_TILES).cloned().collect();
    for item in items {
        if let Some(source) = tile_picture(cx.ui, &item) {
            warm_look(cx, &ImageLook { thumb: true, ..ImageLook::of(source) }, tile);
        }
    }
}

// ------------ Mod Thumbnails ------------
// The loaded mods' thumbnails are fetched a few at a time, each next one once one in flight lands; the main window's
// stop as soon as the warm-up pauses, the drawer's keep going.

#[derive(Default)]
struct Fetching {
    left: VecDeque<(String, bool)>,
    running: usize,
}

impl Fetching {
    // Takes the next thumbnails to fetch, starting only as many as keep the in-flight count at its cap.
    fn take(&mut self) -> Vec<(String, bool)> {
        let mut next = Vec::new();
        while self.running < THUMB_FETCHES {
            let Some(thumb) = self.left.pop_front() else {
                break;
            };
            self.running += 1;
            next.push(thumb);
        }
        next
    }

    // Notes that one thumbnail fetch in flight has landed.
    fn landed(&mut self) {
        self.running = self.running.saturating_sub(1);
    }
}

// Fetches and warms the loaded mods' thumbnails when they are the given game's, grayed if disabled.
fn hub_pictures(cx: &mut Cx<'_>, id: GameId, sides: &'static [(f32, f32)], gated: bool) {
    if cx.stores.mods.loaded_game.as_deref() != Some(id.as_str()) {
        return;
    }
    let left = cx
        .stores
        .mods
        .mods
        .iter()
        .filter_map(|entry| entry.thumbnail_url.clone().filter(|url| !url.is_empty()).map(|url| (url, !entry.enabled)))
        .collect();
    fetch_thumbs(cx, Rc::new(RefCell::new(Fetching { left, running: 0 })), sides, gated);
}

// Starts the next thumbnail fetches and chains more as each lands, stopping when a gated warm-up pauses.
fn fetch_thumbs(cx: &mut Cx<'_>, fetching: Rc<RefCell<Fetching>>, sides: &'static [(f32, f32)], gated: bool) {
    if gated && !open(cx) {
        return;
    }
    let next = fetching.borrow_mut().take();
    for (url, gray) in next {
        let fetching = fetching.clone();
        remote_image::fetch(cx, &url, move |cx, _, source| {
            if let Some(source) = source {
                for side in sides {
                    warm_look(cx, &ImageLook { gray, thumb: true, ..ImageLook::of(source.clone()) }, *side);
                }
            }
            fetching.borrow_mut().landed();
            fetch_thumbs(cx, fetching, sides, gated);
        });
    }
}

// ------------ Steps ------------
// What the launcher-wide pages read and show, and what one game's pages read and show.
// A fresh pass reads the remembered reads again over their kept answers.

type Read = fn(&mut Cx<'_>, &Remembered);

// Picks the read to run for a remembered call, a refresh on a fresh pass or a warm one otherwise.
fn remember(fresh: bool) -> Read {
    if fresh {
        refresh_remembered
    } else {
        warm_remembered
    }
}

// Builds the launcher-wide steps: overlay reads, captures, shaders, gallery, banners and installs.
fn launcher_steps(cx: &mut Cx<'_>, fresh: bool) -> Vec<Step> {
    let read = remember(fresh);
    let mut steps: Vec<Step> = vec![
        Box::new(move |cx| read(cx, &reads::overlay_config())),
        Box::new(move |cx| read(cx, &reads::overlay_loader_settings())),
        Box::new(move |cx| read(cx, &reads::overlay_status())),
        Box::new(|cx| {
            if !cx.stores.media.hydrated {
                media_store::load(cx);
            }
        }),
        Box::new(|cx| {
            if cx.stores.shaders.overview.is_some() {
                return;
            }
            let asked = now_ms();
            get_shader_overview(cx, false, move |cx, _, overview| {
                if let Some(overview) = overview.filter(|_| cx.stores.shaders.overview.is_none()) {
                    if cx.stores.shaders.set_overview(overview, asked) {
                        cx.stores.changed.insert(Changed::SHADERS);
                    }
                }
            });
        }),
        Box::new(gallery_pictures),
        Box::new(warm_banners),
    ];
    let games = &cx.stores.games;
    let waiting = install_candidates(&cx.stores.library.visible, |id| {
        games.installed.contains(&id) || games.pending_installs.contains_key(&id)
    });
    steps.extend(waiting.into_iter().map(|id| Box::new(move |cx: &mut Cx<'_>| warm_install(cx, id)) as Step));
    steps
}

// Lists the visible games not yet installed or being installed, whose install dialogs get warmed.
fn install_candidates(visible: &[GameId], taken: impl Fn(GameId) -> bool) -> Vec<GameId> {
    visible.iter().copied().filter(|id| !taken(*id)).collect()
}

// Builds one game's steps: its mods, settings reads and pictures, and its game-specific reads.
fn game_steps(cx: &mut Cx<'_>, id: GameId, fresh: bool) -> Vec<Step> {
    let shown = game(id);
    let installed = cx.stores.games.installed.contains(&id);
    let read = remember(fresh);
    let mut steps: Vec<Step> = vec![
        Box::new(move |cx| {
            if cx.stores.mods.loaded_game.as_deref() == Some(id.as_str()) {
                return;
            }
            refresh(cx, id.as_str());
            refresh_profiles(cx, id.as_str());
        }),
        Box::new(move |cx| read(cx, &reads::mods_status(id))),
        Box::new(move |cx| read(cx, &reads::game_config(id))),
        Box::new(move |cx| read(cx, &reads::steam_install(id))),
        Box::new(move |cx| read(cx, &reads::content_packs(id))),
        Box::new(settings_pictures),
    ];
    if shown.fps_unlock {
        steps.push(Box::new(move |cx| read(cx, &reads::fps_unlock(id))));
    }
    if shown.resource_quality_choice {
        steps.push(Box::new(move |cx| read(cx, &reads::resource_quality(id, true))));
    }
    if installed {
        steps.push(Box::new(move |cx| read(cx, &reads::install_path_health(id))));
        if is_managed(id) && shown.voice_pack_choice {
            steps.push(Box::new(move |cx| read(cx, &reads::applied_voice_packs(id))));
        }
    }
    steps.push(Box::new(move |cx| hub_pictures(cx, id, &[HUB_THUMB], true)));
    steps
}

// ------------ Running ------------
// Steps start a short while after the first show, a short gap apart, and never while saving power or a game runs.
// Only the newest game picked keeps its steps, and a later show warms again at most every two minutes.

// Tells whether warm-up steps may run: it has begun, power saving is off and no game is running.
fn open_for(stores: &Stores, began: bool) -> bool {
    began && !stores.ui.power_save && stores.games.running.is_empty()
}

// Tells whether warm-up steps may run right now for this window.
fn open(cx: &mut Cx<'_>) -> bool {
    let began = cx.ui.slot::<Preload>().began;
    open_for(cx.stores, began)
}

// Tells whether a show should warm again, which is true when never warmed or two minutes have passed.
fn rewarm_due(warmed_at: Option<f64>, now: f64) -> bool {
    warmed_at.is_none_or(|at| now - at >= REWARM_AFTER_MS)
}

// Starts the warm-up a short while after the first show, and rewarms later shows when it is due.
pub fn shown(cx: &mut Cx<'_>) {
    let preload = cx.ui.slot::<Preload>();
    if !std::mem::replace(&mut preload.shown, true) {
        cx.after(SETTLE, |cx, _| {
            cx.ui.slot::<Preload>().began = true;
            queue_all(cx, false);
        });
        return;
    }
    if preload.began && rewarm_due(preload.warmed_at, now_ms()) {
        queue_all(cx, true);
    }
}

// Queues the launcher-wide steps over earlier ones, then the active game's steps.
fn queue_all(cx: &mut Cx<'_>, fresh: bool) {
    cx.ui.slot::<Preload>().warmed_at = Some(now_ms());
    let steps = launcher_steps(cx, fresh);
    let preload = cx.ui.slot::<Preload>();
    preload.queue.retain(|(run, _)| run.is_some());
    preload.queue.extend(steps.into_iter().map(|step| (None, step)));
    let active = cx.stores.ui.active_game;
    queue_game(cx, active, fresh);
}

// Queues a game's steps as the newest run, dropping steps of any earlier game, and starts pumping.
fn queue_game(cx: &mut Cx<'_>, id: GameId, fresh: bool) {
    let steps = game_steps(cx, id, fresh);
    let preload = cx.ui.slot::<Preload>();
    preload.run += 1;
    let mine = preload.run;
    preload.queue.retain(|(run, _)| run.is_none_or(|run| run == mine));
    preload.queue.extend(steps.into_iter().map(|step| (Some(mine), step)));
    pump(cx);
}

// Queues the warm-up steps for a newly picked game.
pub fn game_changed(cx: &mut Cx<'_>, id: GameId) {
    queue_game(cx, id, false);
}

// Resumes the step queue when the window's power state or running games change.
pub fn resume(cx: &mut Cx<'_>, changed: Changed) {
    if changed.meets(Changed::UI | Changed::GAMES) {
        pump(cx);
    }
}

// Runs the next queued step after a short gap and keeps going while warm-up is allowed and steps remain.
fn pump(cx: &mut Cx<'_>) {
    let preload = cx.ui.slot::<Preload>();
    let idle = !preload.ticking && !preload.queue.is_empty();
    if !idle || !open(cx) {
        return;
    }
    cx.ui.slot::<Preload>().ticking = true;
    cx.after(GAP, |cx, _| {
        cx.ui.slot::<Preload>().ticking = false;
        if !open(cx) {
            return;
        }
        let preload = cx.ui.slot::<Preload>();
        let run = preload.run;
        if let Some((mine, step)) = preload.queue.pop_front() {
            if mine.is_none_or(|mine| mine == run) {
                step(cx);
            }
        }
        pump(cx);
    });
}

// ------------ Coming Back ------------
// After the graphics devices were let go, the wallpaper is decoded first and the show waits for it up to 400 ms.

// Shows the returning window, holding it until the wallpaper is decoded when its devices were let go.
pub fn returning(cx: &mut Cx<'_>, screens: &mut Screens, held: bool, show: Shown) {
    if held && waits(cx, screens) {
        if let Some(then) = show.take() {
            let until = cx.now + RETURN_CAP;
            hold(cx, screens, then, until);
        }
        return;
    }
    if let Some(then) = show.take() {
        then();
    }
    shown(cx);
}

// Tells whether the wallpaper's picture is not yet ready to draw at the window's scale.
fn waits(cx: &mut Cx<'_>, screens: &mut Screens) -> bool {
    let scale = window::scale(cx.ui, cx.window);
    screens.wallpaper_still().is_some_and(|still| !image::ready_now(&still, scale))
}

// Keeps decoding the wallpaper and sidebar icons until they are ready or the deadline passes, then shows.
fn hold(cx: &mut Cx<'_>, screens: &mut Screens, show: Box<dyn FnOnce()>, until: Instant) {
    if !waits(cx, screens) || peebify_ui::clock::now() >= until {
        show();
        shown(cx);
        return;
    }
    peebify_ui::devices::wanted(cx.ui);
    let client = window::client(cx.ui, cx.window);
    if let Some(still) = screens.wallpaper_still() {
        warm_look(cx, &still, (client.w, client.h));
    }
    for id in cx.stores.library.visible.clone() {
        if let Some(source) = icon_src_for(id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(id)) {
            warm_picture(cx, source, (sidebar::ICON, sidebar::ICON));
        }
    }
    cx.after(RETURN_POLL, move |cx, screens| hold(cx, screens, show, until));
}

// Warms the drawer's capture tiles and loaded mods' thumbnails a short while after it opens.
pub fn start_drawer(cx: &mut Cx<'_>) {
    cx.after(SETTLE, |cx, _| {
        if !cx.stores.media.hydrated {
            media_store::load(cx);
        }
        let steps: Vec<Step> = vec![
            Box::new(|cx| capture_tiles(cx, DRAWER_TILE)),
            Box::new(|cx| {
                let loaded = cx.stores.mods.loaded_game.as_deref().and_then(|game| game.parse::<GameId>().ok());
                if let Some(id) = loaded {
                    hub_pictures(cx, id, &DRAWER_THUMBS, false);
                }
            }),
        ];
        chain(cx, steps);
    });
}

// Runs the given steps one by one, each a short gap after the last, without any pause rules.
fn chain(cx: &mut Cx<'_>, mut steps: Vec<Step>) {
    if steps.is_empty() {
        return;
    }
    cx.after(GAP, move |cx, _| {
        let step = steps.remove(0);
        step(cx);
        chain(cx, steps);
    });
}

// ------------ Tests ------------
// Checks install warm-up candidates, the pauses for power saving and games, rewarm timing and thumbnail fetches.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sidebar_game_left_to_install_is_warmed_steam_ones_too() {
        let steam = GameId::ALL.into_iter().find(|id| !is_managed(*id));
        let mut visible = vec![GameId::Wuwa, GameId::Zzz];
        visible.extend(steam);
        let warmed = install_candidates(&visible, |id| id == GameId::Zzz);
        let mut wanted = vec![GameId::Wuwa];
        wanted.extend(steam);
        assert_eq!(warmed, wanted);
        assert!(install_candidates(&visible, |_| true).is_empty());
    }

    #[test]
    fn the_warm_up_waits_for_the_first_show_and_pauses_for_power_saving_and_games() {
        let mut stores = Stores::default();
        assert!(!open_for(&stores, false));
        assert!(open_for(&stores, true));
        stores.ui.power_save = true;
        assert!(!open_for(&stores, true));
        stores.ui.power_save = false;
        stores.games.running.push(GameId::Zzz);
        assert!(!open_for(&stores, true));
    }

    #[test]
    fn a_show_warms_again_only_two_minutes_after_the_last_warm_up() {
        assert!(rewarm_due(None, 0.0));
        assert!(!rewarm_due(Some(1_000.0), 1_000.0 + REWARM_AFTER_MS - 1.0));
        assert!(rewarm_due(Some(1_000.0), 1_000.0 + REWARM_AFTER_MS));
    }

    #[test]
    fn mod_thumbnails_are_fetched_a_few_at_a_time() {
        let left = (0..10).map(|n| (format!("https://a/{n}.png"), false)).collect();
        let mut fetching = Fetching { left, running: 0 };
        assert_eq!(fetching.take().len(), THUMB_FETCHES);
        assert!(fetching.take().is_empty(), "nothing more starts until one lands");
        fetching.landed();
        let next = fetching.take();
        assert_eq!(next, vec![(format!("https://a/{THUMB_FETCHES}.png"), false)]);
        for _ in 0..THUMB_FETCHES {
            fetching.landed();
        }
        assert_eq!(fetching.take().len(), THUMB_FETCHES);
        fetching.landed();
        assert_eq!(fetching.take().len(), 1);
        assert!(fetching.take().is_empty() && fetching.left.is_empty());
    }
}
