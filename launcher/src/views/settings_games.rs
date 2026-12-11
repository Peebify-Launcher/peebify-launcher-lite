// ------------ Games And Launcher Tabs ------------
// The Games tab in Settings with its banner, options, game list and storage, and the Launcher tab with its
// update rows and credits.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Phase, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Style,
};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::LineHeight;
use peebify_ui::{focus, scroll, window, Color, Rect};
use serde_json::{json, Value};

use crate::views::actions::{
    apply_quality, banner_art, check_quality, confirm_clean_up, fetch_remembered, is_active_job, job_active_blocker,
    load_mods_force_dx11, load_quality, load_steam, mods_force_dx11, pick_region, quality_label, quality_state, reads,
    recall, region_select, remember_answer, set_quality, set_steam, warm_banners, warm_banners_at, warm_picture,
    GameActions, QualityState,
};
use crate::views::app::{Cx, Screens};
use crate::views::assets::{
    self, aim, crossed, css_curve, icon_fallback, icon_src_for, key_target, preview_order, rest_offset, shift_for,
    step_of, wallpaper_for, DragPhase as Lift, Held, MediaSrc, Slot, ALERT_TRIANGLE, APP_WINDOW, ARROW_UP_RIGHT,
    BRAND_DISCORD, BRAND_GITHUB, CALENDAR_CLOCK, CHECK, CHEVRONS_UP, CIRCLE_DASHED, CPU, DOWNLOAD, EASE_OUT_SOFT,
    EASE_STANDARD, EXTERNAL_LINK, EYE_OFF, FOLDER_INPUT, FOLDER_SEARCH, GAMEPAD_2, GLOBE, GRIP_VERTICAL, HARD_DRIVE,
    HISTORY, HOVER_MS, IMAGES, KEY_HINT, LANGUAGES, LAYERS, LIFT_SCALE, LIST_CHECKS, LOG_OUT, MONITOR, PACKAGE, PLAY,
    PLUS, POWER, REFRESH_CW, ROCKET, ROTATE_CCW, SCROLL_TEXT, SETTLE_MS, SHIELD_CHECK, SHIFT_MS, SLIDERS_HORIZONTAL,
    SWAP_MS, TERMINAL_SQUARE, TRASH_2, VOLUME_2, WRENCH, X, ZAP,
};
use crate::views::data::{
    base_of, game, is_managed, region, supports_quick_repair, GameId, Setting, SettingsCategory, GRAPHICS_APIS,
    PEEBIFY_DISCORD_URL, PEEBIFY_SITE_URL, SCSKILLER_URL, UPDATES_GROUP, XXMI_URL,
};
use crate::views::ipc::{
    applied_voice_packs, content_packs, default_graphics_api, download_enqueue, game_config, get_game_storage,
    install_path_health, open_external, open_game_folder, open_screenshot_folder, set_config_value, set_content_packs,
    set_custom_launcher, ContentPack, ContentPackList, GameConfig, GameStorage as Storage, GameUpdatePrefs,
    InstallPathHealth, MediaSlice, RemoteMedia, SteamInstall, UpdatePhase, UpdateSchedule, DEFAULT_VOICE_PACK,
    RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};
use crate::views::layout::{announce_moved, game_switch_wave, start_game_switch_wave, PARK_AFTER};
use crate::views::menus::{Hint, HintProps, Placement, Select, SelectProps};
use crate::views::settings::{absolute, everyone, ExpanderProps, Groups, SettingsExpander};
use crate::views::store::{
    self, move_to, restart_for_update, seen, set_active_game, set_graphics_api, set_preview, set_settings_cat,
    set_settings_game, set_view, set_voice_pack, show_shaders_game, Changed, LauncherUpdateStore, Stores, View,
};
use crate::views::text::{fmt_bytes, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, ActionButton,
    BoxProps, ButtonProps, CardProps, CrossfadeMedia, CrossfadeProps, GroupBox, GroupLabel, GroupProps, Icon, Ink,
    LabelProps, MediaOut, SegmentProps, SegmentedControl, SettingCard, SettingsGroup, Size, Toggle, ToggleProps, Wave,
};
use crate::views::{
    art_mask, black, white, InputLook, Recipe, AMBER_300, EMERALD_300, ON_ACCENT, RADIUS_TILE, RADIUS_UI, RED_300,
    TEXT_INPUT,
};

// ------------ Games Tab ------------
// The per-game part of Settings, Games: the banner on top, the region, updates, repair, folders and removal,
// the voice packs, then the launch options with their Advanced extras and the danger zone.

// ------------ Game Banner ------------
// The header of the Games tab: the selected game's icon, name and artwork, changing together when another game is
// picked, and the game's animated wallpaper playing in the art while the tab is seen.

const BANNER_RADIUS: f32 = 11.0;
const FOCUS: (f32, f32) = (0.72, 0.28);

// ------------ Looks And Sources ------------
// The glass card and shade (the About banner wears them too), the still art, the icon and the animation.
// A picture that fails to load is skipped for the next one, and the animation is the video Home would play.

// Returns the banner's rounded glass card, which the About banner wears too.
pub fn banner_look() -> Content {
    Content::Glass(GlassLook { radius: Corners::all(BANNER_RADIUS), ..super::glass(Recipe::BannerArt) })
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
fn banner_icon(src: MediaSrc) -> CrossfadeProps {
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
        let icon_media = CrossfadeMedia::plant(cx, face, banner_icon(icon_src));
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
        self.icon.set(cx, banner_icon(face));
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
        let own = cx.scene().and_then(|scene| scene.bounds(self.art_box))?;
        let client = window::client(cx.ui, cx.window);
        game_switch_wave(cx.ui, cx.now, own, (client.w, client.h))
    }

    // Draws the game's name and whether Peebify or the game's own launcher manages it.
    fn name(&mut self, cx: &mut Cx, id: GameId) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let shown = game(id);
        scene.set_access(self.node, Access::new(Role::Region, shown.name));
        let mut name = label(shown.name, super::display(28.0, 600), white(1.0));
        (name.line_height, name.tracking_em, name.trim) = (LineHeight::Times(1.15), -0.01, Trim::Ellipsis);
        scene.set_content(self.name, Content::Text(name));
        let key = if is_managed(id) {
            "maintenance.selectedGame.managedByPeebify"
        } else {
            "maintenance.selectedGame.managedByOwn"
        };
        let mut line = label(&t(key), super::sans(13.0, 400), white(0.7));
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

// ------------ Game Maintenance ------------
// The per-game part of Settings, Games: the region on top, updates, repair, folders and removal, the voice packs. The
// launch options and the danger zone below them follow in Game Launch Options.

// Returns a card icon of the given shape at the settings card size.
fn icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns plain button settings with the given label, enabled or not.
fn button(label: String, disabled: bool) -> ButtonProps {
    ButtonProps { label, disabled, ..ButtonProps::default() }
}

// Returns the game name argument the translated strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name.to_string()))]
}

// Marks the games as changed so the page redraws with a fresh answer.
fn heard(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::GAMES);
}

const PATH_MEASURE: f32 = 56.0;

// Measures the width of one digit in the path font, never under one pixel.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", super::tailwind_mono(11.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ The Game's Config ------------
// Auto update, launch arguments and the custom launcher, remembered per game: the page opens with the last answer and
// takes the fresh one; a change is written into the remembered answer as well as saved.

// Returns the game's remembered config, or nothing until it has been read.
pub fn config_of(cx: &mut Cx<'_>, id: GameId) -> Option<GameConfig> {
    let values = recall(cx.ui, &reads::game_config(id))?.get("values")?.as_object()?.clone();
    Some(game_config(id, &values))
}

// Builds the game's config in the shape the config read answers with.
fn config_value(id: GameId, config: &GameConfig) -> Value {
    let key = |field: &str| format!("games.{}.{field}", id.as_str());
    let mut values = serde_json::Map::new();
    values.insert(key("autoUpdate"), json!(config.prefs.auto_update));
    values.insert(key("autoUpdateOnStartup"), json!(config.prefs.auto_update_on_startup));
    values.insert(key("autoUpdateSchedule"), json!(config.prefs.auto_update_schedule.as_str()));
    values.insert(key("launchArgs"), json!(config.launch_args));
    values.insert(key("customLauncher"), json!(config.custom_launcher));
    values.insert(key("customLauncherArgs"), json!(config.custom_launcher_args));
    values.insert(key("launchViaSteam"), json!(config.launch_via_steam));
    values.insert(key("launchEnv"), json!(config.launch_env));
    values.insert(key("beforeLaunch"), json!(config.before_launch));
    values.insert(key("afterExit"), json!(config.after_exit));
    values.insert(key("highPriority"), json!(config.high_priority));
    values.insert(key("resolution"), json!(config.resolution));
    values.insert(key("borderless"), json!(config.borderless));
    values.insert(key("serverRegion"), json!(config.server_region));
    values.insert(key("overlay"), json!(config.overlay));
    json!({ "success": true, "values": values })
}

// Applies a change to the game's remembered config and redraws, doing nothing until it is known.
pub fn remember_config(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut GameConfig)) {
    let Some(mut config) = config_of(cx, id) else {
        return;
    };
    change(&mut config);
    remember_answer(cx.ui, &reads::game_config(id), config_value(id, &config));
    heard(cx);
}

// ------------ What The Rows Know ------------
// One read of the game's state per update, shared with the launch options.

pub struct Facts {
    pub actions: GameActions,
    pub custom_launcher: String,
    pub mods_force_dx11: bool,
    pub quality: QualityState,
    pub server_region: String,
    prefs: Option<GameUpdatePrefs>,
    health: Option<InstallPathHealth>,
    voices: Option<Vec<String>>,
}

// Gathers what the rows need to know about the game in one read per update.
fn facts(cx: &mut Cx<'_>, id: GameId) -> Facts {
    let actions = GameActions::of(cx, id);
    let config = config_of(cx, id);
    let quality = quality_state(cx, id, actions.installed, true, None);
    let health = actions
        .installed
        .then(|| recall(cx.ui, &reads::install_path_health(id)).map(|raw| install_path_health(Some(raw))))
        .flatten();
    let voices = voices_wanted(&actions)
        .then(|| recall(cx.ui, &reads::applied_voice_packs(id)).and_then(|raw| applied_voice_packs(Some(raw))))
        .flatten();
    Facts {
        custom_launcher: config.as_ref().map(|config| config.custom_launcher.clone()).unwrap_or_default(),
        mods_force_dx11: mods_force_dx11(cx.ui, id),
        quality,
        server_region: config.as_ref().map(|config| config.server_region.clone()).unwrap_or_default(),
        prefs: config.map(|config| config.prefs),
        health,
        voices,
        actions,
    }
}

// Tells whether to read the applied voice packs: installed, managed, offering them and idle.
fn voices_wanted(actions: &GameActions) -> bool {
    actions.installed && actions.managed && actions.game.voice_pack_choice && !actions.job_active
}

const SCHEDULES: [(UpdateSchedule, &str, Option<&str>); 3] = [
    (UpdateSchedule::Off, "maintenance.schedule.never", None),
    (UpdateSchedule::Daily, "maintenance.schedule.daily", Some("maintenance.autoUpdateSummary.dailyCheck")),
    (UpdateSchedule::Weekly, "maintenance.schedule.weekly", Some("maintenance.autoUpdateSummary.weeklyCheck")),
];

// Returns the auto update row's summary of what it checks and when, or why it is unavailable.
fn auto_update_summary(installed: bool, managed: bool, prefs: Option<&GameUpdatePrefs>) -> String {
    let Some(prefs) = prefs.filter(|_| installed && managed) else {
        return match (installed, managed) {
            (false, _) => t("maintenance.autoUpdateSummary.installFirst"),
            (true, false) => t("maintenance.autoUpdateSummary.ownLauncher"),
            (true, true) => "\u{a0}".to_string(),
        };
    };
    if !prefs.auto_update {
        return t("maintenance.autoUpdateSummary.off");
    }
    let check =
        SCHEDULES.iter().find(|(value, ..)| *value == prefs.auto_update_schedule).and_then(|(.., check)| *check);
    let parts: Vec<String> = [
        prefs.auto_update_on_startup.then(|| t("maintenance.autoUpdateSummary.checksOnStartup")),
        check.filter(|_| prefs.auto_update_schedule != UpdateSchedule::Off).map(t),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        t("maintenance.autoUpdateSummary.on")
    } else {
        parts.join(" · ")
    }
}

// Returns why the game cannot be moved right now, or nothing when it can.
fn move_blocker(facts: &Facts) -> Option<String> {
    let actions = &facts.actions;
    if actions.job_active {
        Some(job_active_blocker())
    } else if actions.running && actions.installed && !actions.steam_copy {
        Some(tv("maintenance.closeGameFirst", &named(actions.game.name)))
    } else {
        None
    }
}

// Returns the repair row's quick, full and clean up buttons, quick only when the game supports it.
fn repair_controls(id: GameId, off: bool) -> Vec<Control> {
    let mut controls = Vec::new();
    if supports_quick_repair(id) {
        let tip = Some(t("maintenance.repair.quickTip"));
        controls.push(Control::Button { id: "quick", props: button(t("maintenance.repair.quick"), off), tip });
    }
    let tip = Some(t("maintenance.repair.fullTip"));
    controls.push(Control::Button { id: "full", props: button(t("maintenance.repair.full"), off), tip });
    let tip = Some(t("maintenance.repair.cleanUpTip"));
    controls.push(Control::Button { id: "cleanup", props: button(t("maintenance.repair.cleanUp"), off), tip });
    controls
}

// Returns the install folder's problem message when it is missing, too deep or not writable.
fn path_problem(health: Option<&InstallPathHealth>) -> Option<String> {
    health
        .filter(|health| health.missing || health.too_deep || health.not_writable)
        .map(|health| health.message.clone())
}

// ------------ Voice Packs ------------
// The spoken languages to install, for games that offer them; a new pick downloads now if installed.
// The answer is remembered per game, a game known to offer packs shows a loading row, and a failed read offers Retry.

#[derive(Default)]
struct Packs {
    game: Option<GameId>,
    seq: u64,
    packs: Option<Vec<ContentPack>>,
    loading: bool,
    failed: bool,
    busy: bool,
    support: HashMap<GameId, bool>,
}

// Returns the game's remembered content pack list unless that read failed.
fn known_packs(cx: &mut Cx<'_>, id: GameId) -> Option<ContentPackList> {
    let list = recall(cx.ui, &reads::content_packs(id)).map(|raw| content_packs(Some(raw)));
    list.filter(|list| !list.error)
}

// Shows the remembered packs at once and reads them again, ignoring answers to older reads.
fn load_packs(cx: &mut Cx<'_>, id: GameId) {
    let known = known_packs(cx, id);
    let packs = cx.ui.slot::<Packs>();
    packs.seq += 1;
    let seq = packs.seq;
    packs.game = Some(id);
    packs.packs = known.as_ref().filter(|known| known.supported).map(|known| known.packs.clone());
    packs.loading = known.is_none();
    packs.failed = false;
    heard(cx);
    fetch_remembered(cx, &reads::content_packs(id), move |cx, _, raw| {
        let read = content_packs(raw.as_ref());
        let packs = cx.ui.slot::<Packs>();
        if packs.seq != seq {
            return;
        }
        packs.support.insert(id, read.supported);
        packs.packs = (read.supported && !read.error).then_some(read.packs);
        (packs.failed, packs.loading) = (read.error, false);
        heard(cx);
    });
}

// Writes a pack in the shape the content pack read answers with.
fn pack_value(pack: &ContentPack) -> Value {
    let (tag, language, selected) = (&pack.tag, &pack.language, pack.selected);
    json!({ "tag": tag, "language": language, "bytes": pack.bytes, "files": pack.files, "selected": selected })
}

// Returns the chosen pack tags, or nothing when every pack is chosen.
fn chosen_tags(next: &[ContentPack]) -> Option<Vec<String>> {
    let chosen: Vec<String> = next.iter().filter(|pack| pack.selected).map(|pack| pack.tag.clone()).collect();
    (chosen.len() != next.len()).then_some(chosen)
}

// Saves a new pack choice right away, remembering it on success and restoring the old one on failure.
fn apply_packs(cx: &mut Cx<'_>, id: GameId, next: Vec<ContentPack>) {
    let packs = cx.ui.slot::<Packs>();
    let previous = packs.packs.replace(next.clone());
    packs.busy = true;
    heard(cx);
    set_content_packs(cx, id, chosen_tags(&next), move |cx, _, saved| {
        if saved {
            let packs: Vec<Value> = next.iter().map(pack_value).collect();
            let answer = json!({ "supported": true, "packs": packs });
            remember_answer(cx.ui, &reads::content_packs(id), answer);
        }
        let packs = cx.ui.slot::<Packs>();
        if !saved && packs.game == Some(id) {
            packs.packs = previous;
        }
        packs.busy = false;
        heard(cx);
    });
}

// Returns how many packs are chosen out of all and their total size, or that none are.
fn pack_summary(packs: &[ContentPack]) -> String {
    let selected: Vec<&ContentPack> = packs.iter().filter(|pack| pack.selected).collect();
    if selected.is_empty() {
        return t("settings.voicePacks.noneSelected");
    }
    let total: f64 = selected.iter().map(|pack| pack.bytes).sum();
    let vars = [
        ("selected", Arg::Number(selected.len() as f64)),
        ("total", Arg::Number(packs.len() as f64)),
        ("size", Arg::Text(fmt_bytes(total))),
    ];
    tv("settings.voicePacks.selectedSummary", &vars)
}

// Returns a pack's size and file count, with its tag when it has a language name.
fn pack_details(pack: &ContentPack) -> String {
    let (size, count) = (Arg::Text(fmt_bytes(pack.bytes)), Arg::Number(pack.files));
    match pack.language {
        Some(_) => tv(
            "settings.voicePacks.packDetailsTagged",
            &[("tag", Arg::Text(pack.tag.clone())), ("size", size), ("count", count)],
        ),
        None => tv("settings.voicePacks.packDetails", &[("size", size), ("count", count)]),
    }
}

struct PackList {
    expander: SettingsExpander,
    select_all: ActionButton,
    rows: Vec<(String, CardRow)>,
}

struct VoicePacks {
    slot: NodeId,
    card: CardRow,
    list: Option<PackList>,
}

impl VoicePacks {
    // Shows the loading or Retry card, or the pack list with Select all and one switch per pack.
    fn update(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let state = cx.ui.slot::<Packs>();
        let (loading, failed, busy) = (state.loading, state.failed, state.busy);
        let known = state.support.get(&id).copied().unwrap_or(false);
        let packs = state.packs.clone().filter(|packs| !packs.is_empty() && !loading && !failed);
        let card = |description: &str| CardProps {
            title: t("common.voicePacks"),
            description: Some(t(description)),
            icon: icon(LANGUAGES),
            ..CardProps::default()
        };
        let shown = match (loading, failed) {
            (true, _) => known.then(|| (card("settings.voicePacks.loading"), Vec::new())),
            (false, true) => {
                let retry = ButtonProps {
                    icon: Some(Icon { shape: REFRESH_CW, size: 13.0, spin: false }),
                    ..button(t("common.retry"), false)
                };
                Some((
                    card("settings.voicePacks.loadFailed"),
                    vec![Control::Button { id: "retry", props: retry, tip: None }],
                ))
            }
            _ => None,
        };
        self.card.set(cx, shown);
        let Some(packs) = packs else {
            if let Some(list) = self.list.take() {
                list.expander.remove(cx);
            }
            return;
        };
        let props = ExpanderProps {
            icon: Icon { shape: LANGUAGES, size: 18.0, spin: false },
            title: t("common.voicePacks"),
            summary: Some(pack_summary(&packs)),
            description: Some(t("settings.voicePacks.description")),
            disabled: false,
            open: None,
        };
        let list = match self.list.as_mut() {
            Some(list) => {
                list.expander.set(cx, props);
                list
            }
            None => {
                let expander = SettingsExpander::plant(cx, self.slot, props);
                let select_all = ActionButton::plant(cx, expander.control, ButtonProps::default());
                self.list.insert(PackList { expander, select_all, rows: Vec::new() })
            }
        };
        let all = packs.iter().all(|pack| pack.selected);
        let select = ButtonProps {
            icon: Some(Icon { shape: LIST_CHECKS, size: 13.0, spin: false }),
            ..button(t("settings.voicePacks.selectAll"), busy || all)
        };
        list.select_all.set(cx, select);
        if packs.iter().map(|pack| &pack.tag).ne(list.rows.iter().map(|(tag, _)| tag)) {
            for (_, row) in list.rows.drain(..) {
                row.remove(cx);
            }
            for pack in &packs {
                list.rows.push((pack.tag.clone(), CardRow::plant(cx, list.expander.body)));
            }
        }
        for ((_, row), pack) in list.rows.iter_mut().zip(&packs) {
            let name = pack.language.clone().unwrap_or_else(|| pack.tag.clone());
            let toggle =
                ToggleProps { checked: pack.selected, disabled: busy, aria: Some(name.clone()), compact: false };
            let card = CardProps {
                title: name,
                description: Some(pack_details(pack)),
                icon: icon(VOLUME_2),
                ..CardProps::default()
            };
            row.set(cx, Some((card, vec![Control::Toggle { id: "pack", props: toggle }])));
        }
    }

    // Handles Retry, Select all and pack switches, saving the new choice.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if self.card.event(cx, event) == Some(Picked::Pressed("retry")) {
            load_packs(cx, id);
            return true;
        }
        let Some(list) = self.list.as_mut() else {
            return false;
        };
        let packs = cx.ui.slot::<Packs>().packs.clone().unwrap_or_default();
        if list.select_all.event(cx, event).is_some() {
            let next = packs.into_iter().map(|pack| ContentPack { selected: true, ..pack }).collect();
            apply_packs(cx, id, next);
            return true;
        }
        let toggled = list.rows.iter_mut().find_map(|(tag, row)| match row.event(cx, event) {
            Some(Picked::Toggled(_, on)) => Some((tag.clone(), on)),
            _ => None,
        });
        if let Some((tag, on)) = toggled {
            let next =
                packs.into_iter().map(|pack| if pack.tag == tag { ContentPack { selected: on, ..pack } } else { pack });
            apply_packs(cx, id, next.collect());
            return true;
        }
        list.expander.event(cx, event).is_some()
    }
}

// ------------ The Region Group ------------
// Which of the game's entries its sidebar place shows, Global or a ready region, above the game's other settings. It
// shows only for a game with a ready region, and waits with the reason while the shown entry runs or has a job.

// Returns the region card for the shown entry, with the reason in place of its line while it is busy, or nothing.
fn region_card(stores: &Stores, actions: &GameActions) -> Option<(CardProps, Vec<Control>)> {
    let blocker = actions.uninstall_blocker.clone();
    let props = region_select(stores, actions.id, blocker.is_some())?;
    let card = CardProps {
        title: t("maintenance.region.title"),
        description: Some(blocker.unwrap_or_else(|| t("maintenance.region.description"))),
        icon: icon(GLOBE),
        ..CardProps::default()
    };
    Some((card, vec![Control::Select { id: "region", props }]))
}

pub struct GameRegion {
    node: NodeId,
    group: SettingsGroup,
    row: CardRow,
    game: Option<GameId>,
    shown: Option<bool>,
}

impl GameRegion {
    // Tells the page which store changes the region group follows.
    pub fn reads() -> Changed {
        Changed::SESSION | Changed::LIBRARY | Changed::GAMES | Changed::QUEUE | Changed::LANGUAGE
    }

    // Builds the region group with its one card, hidden until the game has a ready region.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameRegion {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { display: Display::None, direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let row = CardRow::plant(cx, group.body.node);
        let mut part = GameRegion { node, group, row, game: None, shown: None };
        part.update(cx, Changed::NONE);
        part
    }

    // Shows the region card for the game the page is on, reading the ready regions again for another game.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        if self.game.map(base_of) != Some(base_of(id)) {
            store::load_regions(cx);
        }
        self.game = Some(id);
        let actions = GameActions::of(cx, id);
        let card = region_card(cx.stores, &actions);
        let shown = card.is_some();
        self.row.set(cx, card);
        if self.shown == Some(shown) {
            return;
        }
        self.shown = Some(shown);
        if let Some(scene) = cx.scene() {
            let display = if shown { Display::Flex } else { Display::None };
            scene.set_style(self.node, Style { display, direction: Direction::Column, ..flow() });
        }
    }

    // Switches the game's sidebar place to the picked entry.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        match self.row.event(cx, event) {
            Some(Picked::Chosen("region", value)) => {
                pick_region(cx, &value);
                true
            }
            picked => picked.is_some(),
        }
    }

    // Removes the card, the group and the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.row.remove(cx);
        self.group.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Maintenance Group ------------

struct Location {
    row: CardRow,
    path: Option<(Hint, NodeId)>,
}

pub struct GameMaintenance {
    pub node: NodeId,
    group: SettingsGroup,
    auto: SettingsExpander,
    auto_toggle: Toggle,
    startup: CardRow,
    schedule: CardRow,
    repair: CardRow,
    location: Location,
    voice: CardRow,
    packs: VoicePacks,
    launch: LaunchOptions,
    asked: Option<(GameId, bool, bool, bool)>,
}

impl GameMaintenance {
    // Tells the page which store changes the maintenance part follows.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::GAMES
            | Changed::QUEUE
            | Changed::MODS
            | Changed::CUSTOMIZATION
            | Changed::LANGUAGE
           
    }

    // Builds the Maintenance group, the voice packs and the launch options below them.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameMaintenance {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 28.0), ..flow() });
                node
            }
            None => parent,
        };
        let group = SettingsGroup::plant(cx, node, GroupProps::default());
        let body = group.body.node;
        let empty = Icon { shape: REFRESH_CW, size: 18.0, spin: false };
        let props = ExpanderProps {
            icon: empty,
            title: String::new(),
            summary: None,
            description: None,
            disabled: false,
            open: None,
        };
        let auto = SettingsExpander::plant(cx, body, props);
        let auto_toggle = Toggle::plant(cx, auto.control, ToggleProps::default());
        let startup = CardRow::plant(cx, auto.body);
        let schedule = CardRow::plant(cx, auto.body);
        let repair = CardRow::plant(cx, body);
        let location = Location { row: CardRow::plant(cx, body), path: None };
        let voice = CardRow::plant(cx, body);
        let slot = CardRow::plant(cx, body).slot;
        let packs = VoicePacks { slot, card: CardRow::plant(cx, slot), list: None };
        let launch = LaunchOptions::plant(cx, node);
        let mut part = GameMaintenance {
            node,
            group,
            auto,
            auto_toggle,
            startup,
            schedule,
            repair,
            location,
            voice,
            packs,
            launch,
            asked: None,
        };
        part.update(cx, Changed::NONE);
        part
    }

    // Reads again only what changed for the game since the last update, or everything for a new game.
    fn ask(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        let asked = (id, actions.installed, actions.job_active, voices_wanted(actions));
        let Some(was) = self.asked.replace(asked) else {
            return self.ask_all(cx, actions);
        };
        if was.0 != id {
            return self.ask_all(cx, actions);
        }
        if (was.1, was.2) != (asked.1, asked.2) {
            if actions.installed {
                fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| heard(cx));
            }
            load_quality(cx, id, true);
        }
        if was.1 != asked.1 {
            load_steam(cx, id);
        }
        if was.3 != asked.3 && asked.3 {
            fetch_remembered(cx, &reads::applied_voice_packs(id), |cx, _, _| heard(cx));
        }
    }

    // Reads everything the rows need for the game: config, path health, packs, quality and Steam.
    fn ask_all(&mut self, cx: &mut Cx<'_>, actions: &GameActions) {
        let id = actions.id;
        fetch_remembered(cx, &reads::game_config(id), |cx, _, _| heard(cx));
        if actions.installed {
            fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| heard(cx));
        }
        if voices_wanted(actions) {
            fetch_remembered(cx, &reads::applied_voice_packs(id), |cx, _, _| heard(cx));
        }
        load_quality(cx, id, true);
        load_steam(cx, id);
        load_mods_force_dx11(cx, id);
        load_packs(cx, id);
    }

    // Reads what the game needs, then refreshes the maintenance rows, voice packs and launch options.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let actions = GameActions::of(cx, id);
        self.ask(cx, &actions);
        let facts = facts(cx, id);
        self.update_maintenance(cx, &facts);
        self.packs.update(cx, id);
        self.launch.update(cx, &facts);
    }

    // Refreshes the auto update switch and its startup and schedule rows, then the other maintenance rows.
    fn update_maintenance(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let (game, installed) = (actions.game, actions.installed);
        let maintainable = installed && actions.managed;
        let ready = facts.prefs.is_some();
        let prefs = facts.prefs.clone().unwrap_or(GameUpdatePrefs {
            auto_update: false,
            auto_update_on_startup: false,
            auto_update_schedule: UpdateSchedule::Off,
        });
        self.group.set(cx, GroupProps { label: Some(t("maintenance.groups.maintenance")), ..GroupProps::default() });
        let props = ExpanderProps {
            icon: Icon { shape: REFRESH_CW, size: 18.0, spin: false },
            title: tv("maintenance.autoUpdate.title", &named(game.name)),
            summary: Some(auto_update_summary(installed, actions.managed, facts.prefs.as_ref())),
            description: Some(t("maintenance.autoUpdate.description")),
            disabled: !maintainable,
            open: None,
        };
        self.auto.set(cx, props);
        let auto = ToggleProps {
            checked: prefs.auto_update && maintainable,
            disabled: !maintainable || !ready,
            aria: Some(t("maintenance.autoUpdate.ariaLabel")),
            compact: false,
        };
        self.auto_toggle.set(cx, auto);
        let off = !prefs.auto_update || !ready;
        let startup = ToggleProps {
            checked: prefs.auto_update_on_startup,
            disabled: off,
            aria: Some(t("maintenance.checkOnStartup.title")),
            compact: false,
        };
        let card = |title: &str, description: &str, shape| CardProps {
            title: t(title),
            description: Some(t(description)),
            icon: icon(shape),
            disabled: off,
            ..CardProps::default()
        };
        let startup_card = card("maintenance.checkOnStartup.title", "maintenance.checkOnStartup.description", POWER);
        self.startup.set(cx, Some((startup_card, vec![Control::Toggle { id: "startup", props: startup }])));
        let options = SCHEDULES.iter().map(|(value, key, _)| (value.as_str().to_string(), t(key))).collect();
        let segments = SegmentProps {
            options,
            value: prefs.auto_update_schedule.as_str().to_string(),
            aria: Some(t("maintenance.scheduledCheck.title")),
            ..SegmentProps::default()
        };
        let schedule_card =
            card("maintenance.scheduledCheck.title", "maintenance.scheduledCheck.description", CALENDAR_CLOCK);
        self.schedule.set(cx, Some((schedule_card, vec![Control::Segments { id: "schedule", props: segments }])));
        self.update_repair(cx, facts, maintainable);
        self.update_location(cx, facts);
        self.update_voice(cx, facts);
    }

    // Refreshes the repair row, with its buttons off while a job runs or the game is not managed.
    fn update_repair(&mut self, cx: &mut Cx<'_>, facts: &Facts, maintainable: bool) {
        let job = facts.actions.job_active;
        let off = !maintainable || job;
        let description = if maintainable && job { job_active_blocker() } else { t("maintenance.repair.description") };
        let controls = repair_controls(facts.actions.id, off);
        let card = CardProps {
            title: t("maintenance.repair.title"),
            description: Some(description),
            icon: icon(WRENCH),
            disabled: !maintainable,
            ..CardProps::default()
        };
        self.repair.set(cx, Some((card, controls)));
    }

    // Refreshes the location row with any blocker or path problem and the install path under it.
    fn update_location(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let blocker = move_blocker(facts);
        let problem = path_problem(facts.health.as_ref());
        let fallback = if actions.installed && actions.steam_copy {
            t("maintenance.location.steamCopy")
        } else {
            t("maintenance.location.description")
        };
        let description = blocker.clone().or(problem.clone()).unwrap_or(fallback);
        let missing = facts.health.as_ref().is_some_and(|health| health.missing);
        let off = !actions.installed || actions.steam_copy || blocker.is_some() || missing;
        let controls = vec![
            Control::Button { id: "move", props: button(t("maintenance.location.move"), off), tip: None },
            Control::Button {
                id: "locate",
                props: button(t("maintenance.location.locate"), actions.job_active),
                tip: None,
            },
        ];
        let card = CardProps {
            title: t("maintenance.location.title"),
            description: Some(description),
            icon: icon(FOLDER_INPUT),
            danger: problem.is_some() && blocker.is_none(),
            ..CardProps::default()
        };
        self.location.row.set(cx, Some((card, controls)));
        let path = facts.health.as_ref().map(|health| health.path.clone());
        let path = path.filter(|path| actions.installed && !path.is_empty());
        let detail = self.location.row.card.as_ref().map(|card| card.detail);
        let (Some(path), Some(detail)) = (path, detail) else {
            if let Some((hint, _)) = self.location.path.take() {
                hint.remove(cx);
            }
            return;
        };
        let room = PATH_MEASURE * measure_of(cx);
        let tip = HintProps { tip: Some(path.clone()), placement: Placement::Bottom, wrap: None };
        let text = match self.location.path.as_mut() {
            Some((hint, text)) => {
                hint.set(cx, tip);
                *text
            }
            None => {
                let hint = Hint::plant(cx, detail, tip);
                let Some(scene) = cx.scene() else {
                    return;
                };
                let text = scene.add(hint.node, plain_text());
                scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(hint.node, Style { margin, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                self.location.path = Some((hint, text));
                text
            }
        };
        if let Some(scene) = cx.scene() {
            let mut look = label(&path, super::tailwind_mono(11.5, 400), white(0.55));
            look.trim = Trim::Ellipsis;
            scene.set_content(text, Content::Text(look));
            let (max, min) = ((Dim::Px(room), Dim::Auto), (Dim::Px(0.0), Dim::Auto));
            scene.set_style(text, Style { max, min, ..flow() });
        }
    }

    // Refreshes the voice language row, offering Apply now when the installed voice differs.
    fn update_voice(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let id = actions.id;
        let shown = actions.game.voice_pack_choice.then(|| {
            let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
            let pending = facts
                .voices
                .as_ref()
                .is_some_and(|voices| !voices.is_empty() && !voices.iter().any(|v| v == voice.as_str()));
            let mut controls = Vec::new();
            if pending {
                let busy = actions.job_active || actions.running;
                controls.push(Control::Button {
                    id: "voiceApply",
                    props: button(t("maintenance.voiceLanguage.applyNow"), busy),
                    tip: None,
                });
            }
            let options =
                VOICE_PACK_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
            let segments = SegmentProps {
                options,
                value: voice.as_str().to_string(),
                aria: Some(t("maintenance.voiceLanguage.title")),
                ..SegmentProps::default()
            };
            controls.push(Control::Segments { id: "voice", props: segments });
            let key =
                if pending { "maintenance.voiceLanguage.pending" } else { "maintenance.voiceLanguage.description" };
            let card = CardProps {
                title: t("maintenance.voiceLanguage.title"),
                description: Some(t(key)),
                icon: icon(LANGUAGES),
                disabled: !actions.installed,
                ..CardProps::default()
            };
            (card, controls)
        });
        self.voice.set(cx, shown);
    }

    // Carries out a used maintenance control, then passes the event to the voice packs and launch options.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(on) = self.auto_toggle.event(cx, event) {
            self.update_pref(cx, id, "autoUpdate", json!(on), |prefs| prefs.auto_update = on);
            return true;
        }
        if let Some(Picked::Toggled(_, on)) = self.startup.event(cx, event) {
            self.update_pref(cx, id, "autoUpdateOnStartup", json!(on), |prefs| prefs.auto_update_on_startup = on);
            return true;
        }
        if let Some(Picked::Segment(_, value)) = self.schedule.event(cx, event) {
            if let Ok(schedule) = value.parse::<UpdateSchedule>() {
                let wire = json!(schedule.as_str());
                self.update_pref(cx, id, "autoUpdateSchedule", wire, |prefs| prefs.auto_update_schedule = schedule);
            }
            return true;
        }
        if self.auto.event(cx, event).is_some() {
            return true;
        }
        let actions = GameActions::of(cx, id);
        let picked = [&mut self.repair, &mut self.location.row, &mut self.voice]
            .into_iter()
            .find_map(|row| row.event(cx, event));
        if let Some(picked) = picked {
            match picked {
                Picked::Pressed("quick") => actions.quick_repair(cx),
                Picked::Pressed("full") => actions.confirm_full_repair(cx),
                Picked::Pressed("cleanup") => confirm_clean_up(cx, id),
                Picked::Pressed("move") => actions.confirm_move(cx),
                Picked::Pressed("locate") => actions.locate(cx),
                Picked::Pressed("voiceApply") => apply_voice(cx, id),
                Picked::Segment("voice", value) => {
                    if let Ok(language) = value.parse() {
                        set_voice_pack(cx, id, language);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if let Some((hint, _)) = self.location.path.as_mut() {
            hint.event(cx, event);
        }
        if self.packs.event(cx, event, id) {
            return true;
        }
        let facts = facts(cx, id);
        self.launch.event(cx, event, &facts)
    }

    // Saves one auto update setting for the game and writes it into the remembered config.
    fn update_pref(
        &mut self,
        cx: &mut Cx<'_>,
        id: GameId,
        key: &str,
        value: Value,
        change: impl FnOnce(&mut GameUpdatePrefs),
    ) {
        if config_of(cx, id).is_none() {
            return;
        }
        remember_config(cx, id, |config| change(&mut config.prefs));
        set_config_value(cx, &format!("games.{}.{key}", id.as_str()), value, |_, _, _| {});
    }

    // Removes every row, hint, expander and the launch options with the part itself.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.startup, self.schedule, self.repair, self.location.row, self.voice, self.packs.card] {
            row.remove(cx);
        }
        if let Some((hint, _)) = self.location.path {
            hint.remove(cx);
        }
        self.auto.remove(cx);
        if let Some(list) = self.packs.list {
            for (_, row) in list.rows {
                row.remove(cx);
            }
            list.expander.remove(cx);
        }
        self.launch.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Queues a download of the chosen voice pack and tells the user it is being applied.
fn apply_voice(cx: &mut Cx<'_>, id: GameId) {
    let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
    let language = VOICE_PACK_OPTIONS
        .iter()
        .find(|option| option.value == voice)
        .map_or_else(|| voice.as_str().to_string(), |o| o.label());
    let queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let title = tv("maintenance.voicePack.applyingTitle", &[("language", Arg::Text(language))]);
        store::job_working(cx.stores, id, title, t("maintenance.voicePack.applyingText"));
    });
    download_enqueue(cx, id, Some(queued));
}

// ------------ Game Launch Options ------------
// The "Launch options" and "Danger zone" groups of Settings, Games: DirectX, download quality and server, Steam, launch
// arguments, a custom launcher, the Advanced extras, and uninstalling. Also the card and text rows the parts draw with.

const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const ARGS_WIDTH: f32 = 220.0;

// ------------ Card Rows ------------
// A setting card that comes and goes in its own slot, so it keeps its place in the box, with a row of controls:
// buttons (each with an optional tip), segments, dropdowns and switches. Each control has an id; the event says which.

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Button { id: &'static str, props: ButtonProps, tip: Option<String> },
    Segments { id: &'static str, props: SegmentProps },
    Select { id: &'static str, props: SelectProps },
    Toggle { id: &'static str, props: ToggleProps },
}

impl Control {
    // Returns the control's id and kind, so a change of kind or tip plants it again.
    fn key(&self) -> (&'static str, u8) {
        match self {
            Control::Button { id, tip, .. } => (id, if tip.is_some() { 1 } else { 0 }),
            Control::Segments { id, .. } => (id, 2),
            Control::Toggle { id, .. } => (id, 3),
            Control::Select { id, .. } => (id, 4),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Pressed(&'static str),
    Segment(&'static str, String),
    Chosen(&'static str, String),
    Toggled(&'static str, bool),
}

enum Planted {
    Button(Option<Hint>, ActionButton),
    Segments(SegmentedControl),
    Select(Select),
    Toggle(Toggle),
}

pub struct CardRow {
    pub slot: NodeId,
    pub card: Option<SettingCard>,
    planted: Vec<((&'static str, u8), Planted)>,
}

impl CardRow {
    // Adds the empty slot a setting card comes and goes in, keeping its place in the box.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> CardRow {
        let slot = match cx.scene() {
            Some(scene) => {
                let slot = scene.add(parent, Content::Group);
                scene.set_style(slot, Style { direction: Direction::Column, ..flow() });
                slot
            }
            None => parent,
        };
        CardRow { slot, card: None, planted: Vec::new() }
    }

    // Shows the card with its controls, planting them again only when their kinds change, or removes it.
    pub fn set(&mut self, cx: &mut Cx<'_>, shown: Option<(CardProps, Vec<Control>)>) {
        let Some((props, controls)) = shown else {
            self.unplant(cx);
            if let Some(card) = self.card.take() {
                card.remove(cx);
            }
            return;
        };
        let card = match self.card.as_mut() {
            Some(card) => {
                card.set(cx, props);
                card
            }
            None => self.card.insert(SettingCard::plant(cx, self.slot, props)),
        };
        let control = card.control;
        if controls.iter().map(Control::key).ne(self.planted.iter().map(|(key, _)| *key)) {
            self.unplant(cx);
            for wanted in &controls {
                let planted = match wanted {
                    Control::Button { props, tip, .. } => match tip {
                        Some(tip) => {
                            let shown =
                                HintProps { tip: Some(tip.clone()), placement: Placement::Bottom, wrap: None };
                            let mut hint = Hint::plant(cx, control, shown);
                            let button = ActionButton::plant(cx, hint.node, props.clone());
                            hint.focus_with(button.node);
                            Planted::Button(Some(hint), button)
                        }
                        None => Planted::Button(None, ActionButton::plant(cx, control, props.clone())),
                    },
                    Control::Segments { props, .. } => {
                        Planted::Segments(SegmentedControl::plant(cx, control, props.clone()))
                    }
                    Control::Select { props, .. } => Planted::Select(Select::plant(cx, control, props.clone())),
                    Control::Toggle { props, .. } => Planted::Toggle(Toggle::plant(cx, control, props.clone())),
                };
                self.planted.push((wanted.key(), planted));
            }
        }
        for ((_, planted), wanted) in self.planted.iter_mut().zip(controls) {
            match (planted, wanted) {
                (Planted::Button(hint, button), Control::Button { props, tip, .. }) => {
                    if let Some(hint) = hint.as_mut() {
                        hint.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: None });
                    }
                    button.set(cx, props);
                }
                (Planted::Segments(segments), Control::Segments { props, .. }) => segments.set(cx, props),
                (Planted::Select(select), Control::Select { props, .. }) => select.set(cx, props),
                (Planted::Toggle(toggle), Control::Toggle { props, .. }) => toggle.set(cx, props),
                _ => {}
            }
        }
    }

    // Removes the card and its controls.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.set(cx, None);
    }

    // Removes every control from the card, leaving the card itself.
    fn unplant(&mut self, cx: &mut Cx<'_>) {
        for (_, planted) in self.planted.drain(..) {
            match planted {
                Planted::Button(hint, button) => match hint {
                    Some(hint) => hint.remove(cx),
                    None => button.remove(cx),
                },
                Planted::Segments(segments) => segments.remove(cx),
                Planted::Select(select) => select.remove(cx),
                Planted::Toggle(toggle) => toggle.remove(cx),
            }
        }
    }

    // Returns which control was pressed, switched or set to a new segment or option, or nothing.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<Picked> {
        for ((id, _), planted) in &mut self.planted {
            match planted {
                Planted::Button(hint, button) => {
                    if let Some(hint) = hint.as_mut() {
                        hint.event(cx, event);
                    }
                    if button.event(cx, event).is_some() {
                        return Some(Picked::Pressed(id));
                    }
                }
                Planted::Segments(segments) => {
                    if let Some(value) = segments.event(cx, event) {
                        return Some(Picked::Segment(id, value));
                    }
                }
                Planted::Select(select) => {
                    if let Some(value) = select.event(cx, event) {
                        return Some(Picked::Chosen(id, value));
                    }
                }
                Planted::Toggle(toggle) => {
                    if let Some(on) = toggle.event(cx, event) {
                        return Some(Picked::Toggled(id, on));
                    }
                }
            }
        }
        None
    }
}

// ------------ Text Rows ------------
// A card with a one-line box 220 px wide, saved to its config key when it loses the focus or on Enter (never
// mid-composition). The launch arguments box is dimmed while a custom launcher takes over.

// Returns the text box's frame, outlined in the focus color while focused.
fn args_frame(look: InputLook, focused: bool) -> BoxLook {
    plate(look.fill, Some((if focused { look.focused } else { look.border }, false)), look.radius)
}

// Returns the text field's look with the given placeholder: its text, caret and selection colors.
fn args_look(placeholder: String) -> FieldLook {
    FieldLook {
        text: label("", super::sans(12.5, 400), TEXT_INPUT.text),
        placeholder,
        placeholder_color: TEXT_INPUT.placeholder,
        caret: TEXT_INPUT.text,
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

pub(super) struct TextRow {
    pub(super) row: CardRow,
    key: &'static str,
    placeholder: &'static str,
    read: fn(&GameConfig) -> String,
    write: fn(&mut GameConfig, String),
    frame: Option<(NodeId, NodeId)>,
    loaded: Option<GameId>,
    saved: String,
    focused: bool,
    worded: String,
    wide: bool,
}

impl TextRow {
    // Adds an empty text row for a game config key, with the strings key of its placeholder.
    pub(super) fn plant(
        cx: &mut Cx<'_>,
        parent: NodeId,
        key: &'static str,
        placeholder: &'static str,
        read: fn(&GameConfig) -> String,
        write: fn(&mut GameConfig, String),
    ) -> TextRow {
        let row = CardRow::plant(cx, parent);
        let (frame, loaded, saved, focused, worded) = (None, None, String::new(), false, String::new());
        TextRow { row, key, placeholder, read, write, frame, loaded, saved, focused, worded, wide: false }
    }

    // Lets the box take the card's spare width instead of its fixed one.
    pub(super) fn widen(mut self) -> TextRow {
        self.wide = true;
        self
    }

    // Shows the card and its box, loading the game's saved text when the game changes, or removes them.
    pub(super) fn dress(&mut self, cx: &mut Cx<'_>, props: Option<CardProps>, disabled: bool, id: GameId) {
        let Some(props) = props else {
            self.row.set(cx, None);
            (self.frame, self.loaded, self.focused) = (None, None, false);
            self.saved.clear();
            return;
        };
        let title = props.title.clone();
        self.row.set(cx, Some((props, Vec::new())));
        let control = self.row.card.as_ref().map(|card| card.control);
        let read = self.read;
        let saved = config_of(cx, id).map(|config| read(&config));
        let (Some(control), Some(scene)) = (control, cx.scene()) else {
            return;
        };
        let (placeholder, wide) = (t(self.placeholder), self.wide);
        let (frame, input) = *self.frame.get_or_insert_with(|| {
            let frame = scene.add(control, Content::Box(args_frame(TEXT_INPUT, false)));
            let padding = Edges { top: 9.0, right: 13.0, bottom: 9.0, left: 13.0 };
            let (width, grow) = if wide { (Dim::Auto, 1.0) } else { (Dim::Px(ARGS_WIDTH), 0.0) };
            let min = (Dim::Px(ARGS_WIDTH), Dim::Auto);
            scene.set_style(frame, Style { size: (width, Dim::Auto), min, padding, shrink: 0.0, grow, ..flow() });
            if wide {
                let spread = Style { align: Align::Center, grow: 1.0, shrink: 0.0, ..flow() };
                scene.set_style(control, spread);
            }
            let input = scene.add(frame, Content::Field(args_look(placeholder.clone())));
            let size = (Dim::Auto, Dim::Px(18.75));
            scene.set_style(input, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), size, ..flow() });
            (frame, input)
        });
        let cursor = if disabled { Cursor::NotAllowed } else { Cursor::Text };
        scene.set_input(frame, Input { hit: Hit::Box, cursor, disabled, ..Input::default() });
        scene.set_input(input, Input { disabled, ..field::INPUT });
        if placeholder != self.worded {
            self.worded = placeholder.clone();
            scene.set_content(input, Content::Field(args_look(placeholder)));
        }
        scene.set_access(input, Access::new(Role::TextInput, &title));
        if self.loaded == Some(id) {
            return;
        }
        match saved {
            Some(saved) => {
                field::set_value(scene, input, &saved);
                (self.saved, self.loaded) = (saved, Some(id));
            }
            None if self.loaded.is_some() => {
                field::set_value(scene, input, "");
                (self.saved, self.loaded) = (String::new(), None);
            }
            None => {}
        }
    }

    // Saves the text on Enter or when the box loses focus, never mid-composition, unless unchanged.
    pub(super) fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        let Some((frame, input)) = self.frame else {
            return false;
        };
        let save = match event {
            Event::Submit { node } if *node == input => true,
            Event::Focus { node, .. } => {
                let focused = *node == Some(input);
                let left = self.focused && !focused;
                self.focused = focused;
                if let Some(scene) = cx.scene() {
                    scene.set_content(frame, Content::Box(args_frame(TEXT_INPUT, focused)));
                }
                left
            }
            Event::Click { node, .. } if *node == frame => {
                if let Some(scene) = cx.scene() {
                    peebify_ui::focus::focus(scene, Some(input), false);
                }
                return true;
            }
            _ => false,
        };
        if !save {
            return false;
        }
        let Some(scene) = cx.scene() else {
            return false;
        };
        if field::composing(scene, input) {
            return false;
        }
        let trimmed = field::value(scene, input).trim().to_string();
        if trimmed == self.saved {
            return false;
        }
        self.saved = trimmed.clone();
        let (write, kept) = (self.write, trimmed.clone());
        remember_config(cx, id, move |config| write(config, kept));
        set_config_value(cx, &format!("games.{}.{}", id.as_str(), self.key), json!(trimmed), |_, _, _| {});
        matches!(event, Event::Submit { .. })
    }
}

// ------------ The Groups ------------

pub struct LaunchOptions {
    launch: SettingsGroup,
    danger: SettingsGroup,
    directx: CardRow,
    quality: CardRow,
    server: CardRow,
    steam: CardRow,
    args: TextRow,
    program: Program,
    advanced: Advanced,
    uninstall: CardRow,
}

// Returns the quality row's description: custom launcher, Steam locked, pending change or the sizes.
fn quality_description(facts: &Facts, quality: &QualityState, custom: bool) -> String {
    let name = facts.actions.game.name;
    let label = quality_label(quality.quality);
    if custom {
        return t("maintenance.customLauncherOverrides");
    }
    if quality.steam_locked {
        let locked = [("game", Arg::Text(name.to_string())), ("quality", Arg::Text(label.clone()))];
        let mut text = tv("maintenance.resourceQuality.steamLocked", &locked);
        if quality.pending {
            text.push(' ');
            text.push_str(&tv("maintenance.resourceQuality.steamMissing", &[("quality", Arg::Text(label))]));
        }
        return text;
    }
    if quality.pending {
        let vars = [("installed", Arg::Text(quality.installed_label.clone())), ("quality", Arg::Text(label))];
        return tv("maintenance.resourceQuality.pending", &vars);
    }
    let key = if facts.actions.installed {
        "maintenance.resourceQuality.description"
    } else {
        "maintenance.resourceQuality.descriptionNotInstalled"
    };
    t(key) + &quality_sizes(quality)
}

// Returns the install size of each quality the game reports, or an empty string when unknown.
pub fn quality_sizes(quality: &QualityState) -> String {
    let Some(sizes) = quality.sizes.as_ref() else {
        return String::new();
    };
    let parts: Vec<String> = RESOURCE_QUALITY_OPTIONS
        .iter()
        .filter_map(|option| {
            let size = sizes.get(&option.value)?;
            let vars = [
                ("quality", Arg::Text(quality_label(option.value))),
                ("size", Arg::Text(fmt_bytes(size.install_bytes))),
            ];
            Some(tv("maintenance.qualitySize", &vars))
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" {}.", parts.join(" · "))
    }
}

// Returns the download server card of an entry that offers more than one server, locked once anything is installed.
fn server_card(facts: &Facts, busy: bool) -> Option<(CardProps, Vec<Control>)> {
    let servers = region(facts.actions.id).map(|entry| entry.servers).filter(|servers| !servers.is_empty())?;
    let locked = facts.actions.installed || facts.actions.partial;
    let chosen = servers.iter().find(|(server, _)| *server == facts.server_region).unwrap_or(&servers[0]).0;
    let segments = SegmentProps {
        options: servers.iter().map(|(server, key)| (server.to_string(), t(key))).collect(),
        value: chosen.to_string(),
        disabled: locked || busy,
        aria: Some(t("maintenance.serverRegion.title")),
        ..SegmentProps::default()
    };
    let key = if locked { "maintenance.serverRegion.locked" } else { "maintenance.serverRegion.description" };
    let card = CardProps {
        title: t("maintenance.serverRegion.title"),
        description: Some(t(key)),
        icon: icon(GLOBE),
        ..CardProps::default()
    };
    Some((card, vec![Control::Segments { id: "server", props: segments }]))
}

impl LaunchOptions {
    // Builds the Launch options and Danger zone groups with an empty slot for each card.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> LaunchOptions {
        let launch = SettingsGroup::plant(cx, parent, GroupProps::default());
        let body = launch.body.node;
        let directx = CardRow::plant(cx, body);
        let quality = CardRow::plant(cx, body);
        let server = CardRow::plant(cx, body);
        let steam = CardRow::plant(cx, body);
        let (read, write): (fn(&GameConfig) -> String, fn(&mut GameConfig, String)) =
            (|config| config.launch_args.clone(), |config, text| config.launch_args = text);
        let args = TextRow::plant(cx, body, "launchArgs", "maintenance.launchArgs.placeholder", read, write);
        let program = Program::plant(cx, body);
        let advanced = Advanced::plant(cx, body);
        let danger = SettingsGroup::plant(cx, parent, GroupProps::default());
        let uninstall = CardRow::plant(cx, danger.body.node);
        LaunchOptions { launch, danger, directx, quality, server, steam, args, program, advanced, uninstall }
    }

    // Refreshes the DirectX, quality, server, Steam, arguments and custom launcher cards for the game.
    pub fn update(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let id = facts.actions.id;
        let shown = facts.actions.game;
        let installed = facts.actions.installed;
        let custom = !facts.custom_launcher.is_empty();
        let busy = facts.actions.job_active || facts.actions.running;
        let label = Some(t("maintenance.groups.launchOptions"));
        self.launch.set(cx, GroupProps { label, ..GroupProps::default() });
        let directx = shown.graphics_api_choice.then(|| {
            let description = if custom {
                t("maintenance.customLauncherOverrides")
            } else if facts.mods_force_dx11 {
                tv("maintenance.directx.modsForceDx11", &named(shown.name))
            } else {
                t("maintenance.directx.description")
            };
            let api =
                cx.stores.customization.graphics_api.get(&id).copied().unwrap_or_else(|| default_graphics_api(id));
            let value = if facts.mods_force_dx11 { "dx11" } else { api.as_str() };
            let options =
                GRAPHICS_APIS.iter().map(|(api, name)| (api.as_str().to_string(), name.to_string())).collect();
            let segments = SegmentProps {
                options,
                value: value.to_string(),
                aria: Some(t("maintenance.directx.ariaLabel")),
                ..SegmentProps::default()
            };
            let card = CardProps {
                title: "DirectX".to_string(),
                description: Some(description),
                icon: icon(CPU),
                disabled: !installed || facts.mods_force_dx11 || custom,
                ..CardProps::default()
            };
            (card, vec![Control::Segments { id: "api", props: segments }])
        });
        self.directx.set(cx, directx);
        let quality = shown.resource_quality_choice.then(|| {
            let state = &facts.quality;
            let mut controls = Vec::new();
            if state.pending {
                let props = button(t("maintenance.voiceLanguage.applyNow"), busy);
                controls.push(Control::Button { id: "apply", props, tip: None });
            }
            if installed {
                let props = button(t("maintenance.resourceQuality.checkButton"), busy || state.checking);
                controls.push(Control::Button {
                    id: "check",
                    props,
                    tip: Some(t("maintenance.resourceQuality.checkTip")),
                });
            }
            let options = RESOURCE_QUALITY_OPTIONS
                .iter()
                .map(|option| (option.value.as_str().to_string(), option.label()))
                .collect();
            let segments = SegmentProps {
                options,
                value: state.quality.as_str().to_string(),
                disabled: state.steam_locked,
                aria: Some(t("maintenance.resourceQuality.title")),
                ..SegmentProps::default()
            };
            controls.push(Control::Segments { id: "quality", props: segments });
            let card = CardProps {
                title: t("maintenance.resourceQuality.title"),
                description: Some(quality_description(facts, state, custom)),
                icon: icon(LAYERS),
                disabled: custom,
                ..CardProps::default()
            };
            (card, controls)
        });
        self.quality.set(cx, quality);
        self.server.set(cx, server_card(facts, busy));
        let steam = facts.actions.steam.as_ref().filter(|steam| steam.is_steam_install).map(|steam| {
            let key = if steam.steam_found { "maintenance.steam.found" } else { "maintenance.steam.notFound" };
            let toggle = ToggleProps {
                checked: steam.launch_via_steam && steam.steam_found,
                disabled: !steam.steam_found,
                aria: Some(t("maintenance.steam.title")),
                compact: false,
            };
            let card = CardProps {
                title: t("maintenance.steam.title"),
                description: Some(tv(key, &named(shown.name))),
                icon: icon(GAMEPAD_2),
                disabled: !steam.steam_found,
                ..CardProps::default()
            };
            (card, vec![Control::Toggle { id: "steam", props: toggle }])
        });
        self.steam.set(cx, steam);
        let args_key =
            if custom { "maintenance.customLauncherOverrides" } else { "maintenance.launchArgs.description" };
        let args = CardProps {
            title: t("maintenance.launchArgs.title"),
            description: Some(t(args_key)),
            icon: icon(TERMINAL_SQUARE),
            disabled: custom,
            ..CardProps::default()
        };
        self.args.dress(cx, Some(args), custom, id);
        self.program.update(cx, id, &facts.custom_launcher);
        self.advanced.update(cx, id, custom);
        self.update_danger(cx, facts);
    }

    // Refreshes the uninstall card, switching to discard for a partial install and showing any blocker.
    fn update_danger(&mut self, cx: &mut Cx<'_>, facts: &Facts) {
        let actions = &facts.actions;
        let label = Some(t("maintenance.groups.dangerZone"));
        self.danger.set(cx, GroupProps { label, ..GroupProps::default() });
        let blocker = actions.uninstall_blocker.clone().filter(|_| actions.installed || actions.partial);
        let description = blocker.clone().unwrap_or_else(|| {
            t(match (actions.partial, actions.steam_copy) {
                (true, _) => "maintenance.uninstall.partial",
                (false, true) => "maintenance.uninstall.steamCopy",
                (false, false) => "maintenance.uninstall.description",
            })
        });
        let (title, word) = if actions.partial {
            ("maintenance.uninstall.discardTitle", "maintenance.uninstall.discard")
        } else {
            ("maintenance.uninstall.uninstallTitle", "common.uninstall")
        };
        let card = CardProps {
            title: t(title),
            description: Some(description),
            icon: icon(TRASH_2),
            ..CardProps::default()
        };
        let disabled = (!actions.installed && !actions.partial) || actions.uninstall_blocker.is_some();
        let props = button(t(word), disabled);
        self.uninstall.set(cx, Some((card, vec![Control::Button { id: "uninstall", props, tip: None }])));
    }

    // Carries out a used control, such as saving DirectX, quality, Steam, a launcher or uninstalling.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event, facts: &Facts) -> bool {
        let id = facts.actions.id;
        if self.args.event(cx, event, id) || self.program.event(cx, event, id) || self.advanced.event(cx, event, id) {
            return true;
        }
        let rows = [&mut self.directx, &mut self.quality, &mut self.server, &mut self.steam];
        let picked = rows.into_iter().chain([&mut self.uninstall]).find_map(|row| row.event(cx, event));
        let Some(picked) = picked else {
            return false;
        };
        match picked {
            Picked::Segment("api", value) => {
                if let Some((api, _)) = GRAPHICS_APIS.iter().find(|(api, _)| api.as_str() == value) {
                    set_graphics_api(cx, id, *api);
                }
            }
            Picked::Segment("quality", value) => {
                if let Ok(quality) = value.parse() {
                    set_quality(cx, id, quality, true);
                }
            }
            Picked::Segment("server", value) => {
                let key = format!("games.{}.serverRegion", id.as_str());
                set_config_value(cx, &key, json!(value.clone()), move |cx, _, saved| {
                    if saved {
                        remember_config(cx, id, |config| config.server_region = value);
                    }
                });
            }
            Picked::Pressed("apply") => apply_quality(cx, id, true),
            Picked::Pressed("check") => check_quality(cx, id, true),
            Picked::Toggled("steam", on) => {
                if let Some(steam) = facts.actions.steam.clone() {
                    set_steam(cx, id, SteamInstall { launch_via_steam: on, ..steam });
                }
                let key = format!("games.{}.launchViaSteam", id.as_str());
                set_config_value(cx, &key, json!(on), move |cx, _, _| load_quality(cx, id, true));
            }
            Picked::Pressed("uninstall") => facts.actions.confirm_uninstall(cx),
            _ => return false,
        }
        true
    }

    // Removes every card row and both groups.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.directx, self.quality, self.server, self.steam, self.args.row, self.uninstall] {
            row.remove(cx);
        }
        self.program.remove(cx);
        self.advanced.remove(cx);
        self.launch.remove(cx);
        self.danger.remove(cx);
    }
}

// ------------ Another Program ------------
// The card that hands the start to another program: Choose… alone until one is picked, then the program's name and
// folder under the title and a nested row for the arguments it is started with, such as a switch that skips its window.

struct Program {
    row: CardRow,
    chip: Option<(Hint, NodeId, NodeId)>,
    args: TextRow,
}

impl Program {
    // Builds the program card and the empty arguments row under it.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Program {
        let row = CardRow::plant(cx, parent);
        let (read, write): (fn(&GameConfig) -> String, fn(&mut GameConfig, String)) =
            (|config| config.custom_launcher_args.clone(), |config, text| config.custom_launcher_args = text);
        let placeholder = "maintenance.customLauncher.argsPlaceholder";
        let args = TextRow::plant(cx, parent, "customLauncherArgs", placeholder, read, write).widen();
        Program { row, chip: None, args }
    }

    // Refreshes the card for the chosen program, or shows the bare card with Choose… when there is none.
    fn update(&mut self, cx: &mut Cx<'_>, id: GameId, path: &str) {
        let chosen = !path.is_empty();
        let card = CardProps {
            title: t("maintenance.customLauncher.title"),
            description: (!chosen).then(|| t("maintenance.customLauncher.description")),
            icon: icon(ROCKET),
            ..CardProps::default()
        };
        let pick = if chosen { "maintenance.customLauncher.change" } else { "maintenance.customLauncher.choose" };
        let mut controls = vec![Control::Button { id: "choose", props: button(t(pick), false), tip: None }];
        if chosen {
            let clear = t("maintenance.customLauncher.clear");
            let cross = Some(Icon { shape: X, size: 16.0, spin: false });
            let props = ButtonProps { icon: cross, aria: Some(clear.clone()), ..ButtonProps::default() };
            controls.push(Control::Button { id: "clear", props, tip: Some(clear) });
        }
        self.row.set(cx, Some((card, controls)));
        self.show_chip(cx, chosen.then_some(path));
        let args = chosen.then(|| CardProps {
            title: t("maintenance.customLauncher.argsTitle"),
            description: Some(t("maintenance.customLauncher.argsDescription")),
            nested: true,
            ..CardProps::default()
        });
        self.args.dress(cx, args, false, id);
    }

    // Shows the program's name and folder under the card's title, with the full path on hover, or takes them away.
    fn show_chip(&mut self, cx: &mut Cx<'_>, path: Option<&str>) {
        let detail = self.row.card.as_ref().map(|card| card.detail);
        let (Some(path), Some(detail)) = (path, detail) else {
            if let Some((hint, _, _)) = self.chip.take() {
                hint.remove(cx);
            }
            return;
        };
        let room = PATH_MEASURE * measure_of(cx);
        let tip = HintProps { tip: Some(path.to_string()), placement: Placement::Bottom, wrap: None };
        let (name, folder) = match self.chip.as_mut() {
            Some((hint, name, folder)) => {
                hint.set(cx, tip);
                (*name, *folder)
            }
            None => {
                let hint = Hint::plant(cx, detail, tip);
                let Some(scene) = cx.scene() else {
                    return;
                };
                let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
                let shrinks = (Dim::Px(0.0), Dim::Auto);
                scene.set_style(hint.node, Style { margin, align_self: Some(Align::Start), min: shrinks, ..flow() });
                let look = plate(white(0.05), Some((white(0.1), false)), RADIUS_TILE);
                let chip = scene.add(hint.node, Content::Box(look));
                let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 10.0 };
                scene.set_style(chip, Style { align: Align::Center, gap: (8.0, 0.0), padding, min: shrinks, ..flow() });
                plant_icon(scene, chip, Icon { shape: APP_WINDOW, size: 14.0, spin: false }, white(0.6));
                let name = scene.add(chip, plain_text());
                scene.set_style(name, Style { shrink: 0.0, ..flow() });
                let folder = scene.add(chip, plain_text());
                for text in [name, folder] {
                    scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                }
                self.chip = Some((hint, name, folder));
                (name, folder)
            }
        };
        let file = std::path::Path::new(path);
        let file_name = file.file_name().map_or_else(|| path.to_string(), |name| name.to_string_lossy().into_owned());
        let parent = file.parent().map(|parent| parent.display().to_string()).unwrap_or_default();
        if let Some(scene) = cx.scene() {
            scene.set_content(name, Content::Text(label(&file_name, super::sans(12.5, 500), white(0.9))));
            let mut look = label(&parent, super::tailwind_mono(11.5, 400), white(0.45));
            look.trim = Trim::Ellipsis;
            scene.set_content(folder, Content::Text(look));
            let (max, min) = ((Dim::Px(room), Dim::Auto), (Dim::Px(0.0), Dim::Auto));
            scene.set_style(folder, Style { max, min, ..flow() });
        }
    }

    // Saves the arguments or carries out Choose… and Clear, telling whether it took the event.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        if let Some((hint, _, _)) = self.chip.as_mut() {
            hint.event(cx, event);
        }
        if self.args.event(cx, event, id) {
            return true;
        }
        let Some(Picked::Pressed(which @ ("choose" | "clear"))) = self.row.event(cx, event) else {
            return false;
        };
        set_custom_launcher(cx, id, which == "choose", move |cx, _, path| {
            if let Some(path) = path {
                remember_config(cx, id, |config| config.custom_launcher = path.clone());
            }
        });
        true
    }

    // Removes the card, its chip and the arguments row.
    fn remove(mut self, cx: &mut Cx<'_>) {
        self.show_chip(cx, None);
        self.row.remove(cx);
        self.args.row.remove(cx);
    }
}

// ------------ Advanced Launch Options ------------
// The folded Advanced row under Launch options: environment values, commands before the start and after the exit,
// a higher priority, the in-game overlay, and for Unity games a window size and a borderless window.

pub struct Advanced {
    expander: SettingsExpander,
    env: TextRow,
    before: TextRow,
    after: TextRow,
    priority: CardRow,
    overlay: CardRow,
    size: TextRow,
    borderless: CardRow,
}

// Returns a card with the translated title and description, dimmed when asked.
fn card(title: &str, description: &str, shape: &'static [&'static str], disabled: bool) -> CardProps {
    let description = Some(t(description));
    CardProps { title: t(title), description, icon: icon(shape), disabled, ..CardProps::default() }
}

// Returns the expander's head for the game, naming the window rows only for a Unity game.
fn head(unity: bool) -> ExpanderProps {
    let summary = if unity { "maintenance.advanced.summaryWindow" } else { "maintenance.advanced.summary" };
    ExpanderProps {
        icon: Icon { shape: SLIDERS_HORIZONTAL, size: 18.0, spin: false },
        title: t("maintenance.advanced.title"),
        summary: Some(t(summary)),
        description: Some(t(summary)),
        disabled: false,
        open: None,
    }
}

// Returns a switch's settings, off and inert until the game's config is known.
fn switch(checked: bool, ready: bool, aria: &str) -> ToggleProps {
    ToggleProps { checked, disabled: !ready, aria: Some(t(aria)), compact: false }
}

impl Advanced {
    // Builds the folded Advanced row with an empty slot for each of its cards.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Advanced {
        let expander = SettingsExpander::plant(cx, parent, head(false));
        let body = expander.body;
        let env = TextRow::plant(
            cx,
            body,
            "launchEnv",
            "maintenance.advanced.env.placeholder",
            |config| config.launch_env.clone(),
            |config, value| config.launch_env = value,
        );
        let before = TextRow::plant(
            cx,
            body,
            "beforeLaunch",
            "maintenance.advanced.before.placeholder",
            |config| config.before_launch.clone(),
            |config, value| config.before_launch = value,
        );
        let after = TextRow::plant(
            cx,
            body,
            "afterExit",
            "maintenance.advanced.after.placeholder",
            |config| config.after_exit.clone(),
            |config, value| config.after_exit = value,
        );
        let priority = CardRow::plant(cx, body);
        let overlay = CardRow::plant(cx, body);
        let size = TextRow::plant(
            cx,
            body,
            "resolution",
            "maintenance.advanced.size.placeholder",
            |config| config.resolution.clone(),
            |config, value| config.resolution = value,
        );
        let borderless = CardRow::plant(cx, body);
        Advanced { expander, env, before, after, priority, overlay, size, borderless }
    }

    // Refreshes the cards for the game, showing the window rows only for a Unity game.
    pub fn update(&mut self, cx: &mut Cx<'_>, id: GameId, custom: bool) {
        let unity = game(id).unity;
        self.expander.set(cx, head(unity));
        let config = config_of(cx, id);
        let ready = config.is_some();
        let config = config.unwrap_or_default();
        let env = card("maintenance.advanced.env.title", "maintenance.advanced.env.description", SCROLL_TEXT, false);
        self.env.dress(cx, Some(env), false, id);
        let before =
            card("maintenance.advanced.before.title", "maintenance.advanced.before.description", PLAY, false);
        self.before.dress(cx, Some(before), false, id);
        let after = card("maintenance.advanced.after.title", "maintenance.advanced.after.description", LOG_OUT, false);
        self.after.dress(cx, Some(after), false, id);
        let (title, description) = ("maintenance.advanced.priority.title", "maintenance.advanced.priority.description");
        let priority = card(title, description, CHEVRONS_UP, false);
        let toggle = switch(config.high_priority, ready, "maintenance.advanced.priority.title");
        self.priority.set(cx, Some((priority, vec![Control::Toggle { id: "priority", props: toggle }])));
        let (title, description) = ("maintenance.advanced.overlay.title", "maintenance.advanced.overlay.description");
        let overlay = card(title, description, LAYERS, false);
        let toggle = switch(config.overlay, ready, title);
        self.overlay.set(cx, Some((overlay, vec![Control::Toggle { id: "overlay", props: toggle }])));
        let window = |title: &str, description: &str, shape| {
            let description = if custom { "maintenance.customLauncherOverrides" } else { description };
            card(title, description, shape, custom)
        };
        let size = unity
            .then(|| window("maintenance.advanced.size.title", "maintenance.advanced.size.description", MONITOR));
        self.size.dress(cx, size, custom, id);
        let borderless = unity.then(|| {
            let props = window(
                "maintenance.advanced.borderless.title",
                "maintenance.advanced.borderless.description",
                APP_WINDOW,
            );
            let toggle = switch(config.borderless, ready && !custom, "maintenance.advanced.borderless.title");
            (props, vec![Control::Toggle { id: "borderless", props: toggle }])
        });
        self.borderless.set(cx, borderless);
    }

    // Saves a changed box or switch, telling whether it took the event.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
        self.expander.event(cx, event);
        if [&mut self.env, &mut self.before, &mut self.after, &mut self.size]
            .into_iter()
            .any(|row| row.event(cx, event, id))
        {
            return true;
        }
        let toggles = [&mut self.priority, &mut self.overlay, &mut self.borderless];
        let picked = toggles.into_iter().find_map(|row| row.event(cx, event));
        let (key, on) = match picked {
            Some(Picked::Toggled("priority", on)) => ("highPriority", on),
            Some(Picked::Toggled("overlay", on)) => ("overlay", on),
            Some(Picked::Toggled("borderless", on)) => ("borderless", on),
            _ => return false,
        };
        remember_config(cx, id, |config| match key {
            "highPriority" => config.high_priority = on,
            "overlay" => config.overlay = on,
            _ => config.borderless = on,
        });
        set_config_value(cx, &format!("games.{}.{key}", id.as_str()), json!(on), |_, _, _| {});
        true
    }

    // Removes every card and the expander.
    pub fn remove(self, cx: &mut Cx<'_>) {
        let rows = [self.env.row, self.before.row, self.after.row, self.priority, self.overlay, self.size.row];
        for row in rows.into_iter().chain([self.borderless]) {
            row.remove(cx);
        }
        self.expander.remove(cx);
    }
}

// ------------ Library And Storage ------------
// The Games tab's game list (which games show in the sidebar and in what order) and its Storage section (what
// the selected game, its mods, shaders and captures use on disk).

// ------------ Library Panel ------------
// The game list on the Games settings tab. Choose which games show in the sidebar, drag to reorder them, and see
// which are installed.

const SOURCE: &str = "library-panel";
const INSTALLED: Color = Color { a: 0.8, ..EMERALD_300 };
const UNFINISHED: Color = Color { a: 0.8, ..AMBER_300 };
const HELD_SHADOW: Shadow = Shadow { dx: 0.0, dy: 14.0, blur: 32.0, spread: 0.0, color: black(0.45), inset: false };
const HIDE_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const PRESS_HIDDEN: f32 = 0.99;

// Returns the eased motion the other rows shift with while one is held.
fn shift() -> Motion {
    css_curve(EASE_OUT_SOFT, SHIFT_MS)
}

// Returns the timed glide rows use when their place in the list changes.
fn swap_glide() -> Option<Motion> {
    Some(Motion::Timed(Timed { curve: EASE_OUT_SOFT, ms: SWAP_MS }))
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Plants a 36 px game icon at the given opacity that ignores the pointer, empty when there is none.
fn plant_image(scene: &mut Scene, parent: NodeId, source: Option<Source>, opacity: f32) -> NodeId {
    let node = scene.add(parent, source.map_or(Content::Group, |source| Content::Image(icon_look(source))));
    scene.set_style(node, Style { size: (Dim::Px(36.0), Dim::Px(36.0)), shrink: 0.0, ..flow() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    scene.set(node, Property::Opacity, opacity);
    node
}

// ------------ Install State ------------
// The small line under a game's name: installed in green, an unfinished install in amber, else not installed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallState {
    Installed,
    Unfinished,
    Missing,
}

// Tells whether the game is installed, has an unfinished install or is not installed.
fn install_state(stores: &Stores, id: GameId) -> InstallState {
    if stores.games.installed.contains(&id) {
        InstallState::Installed
    } else if stores.games.pending_installs.contains_key(&id) {
        InstallState::Unfinished
    } else {
        InstallState::Missing
    }
}

// Returns the tone, icon and text key for an install state.
fn state_look(state: InstallState) -> (Color, &'static [&'static str], &'static str) {
    match state {
        InstallState::Installed => (INSTALLED, CHECK, "settings.library.installed"),
        InstallState::Unfinished => (UNFINISHED, CIRCLE_DASHED, "settings.library.installUnfinished"),
        InstallState::Missing => (white(0.55), CIRCLE_DASHED, "settings.library.notInstalled"),
    }
}

struct StateLine {
    node: NodeId,
    icon: NodeId,
    text: NodeId,
    drawn: Option<(InstallState, String)>,
}

impl StateLine {
    // Plants an empty install state line.
    fn plant(scene: &mut Scene, parent: NodeId) -> StateLine {
        let node = scene.add(parent, Content::Group);
        let margin = Edges { top: Dim::Px(1.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(node, Style { align: Align::Center, gap: (4.0, 0.0), margin, ..flow() });
        let icon = scene.add(node, Content::Group);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        StateLine { node, icon, text, drawn: None }
    }

    // Draws the install state's icon and words, doing nothing when they are already shown.
    fn dress(&mut self, scene: &mut Scene, state: InstallState) {
        let (tone, shape, key) = state_look(state);
        let words = t(key);
        if self.drawn.as_ref() == Some(&(state, words.clone())) {
            return;
        }
        scene.remove(self.icon);
        self.icon = plant_icon(scene, self.node, Icon { shape, size: 11.0, spin: false }, tone);
        scene.reorder(self.icon, 0);
        scene.set_content(self.text, Content::Text(label(&words, super::sans(11.0, 400), tone)));
        self.drawn = Some((state, words));
    }
}

// ------------ Rows In The Sidebar ------------
// A draggable row with a grip, a button that picks the game, and a hide button that rests on the last game shown.
// Picking another game notes its icon's centre for the game-switch wave, as the rail does.

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    on: bool,
    held: bool,
    last: bool,
    described: bool,
    name: String,
    tip: String,
    state: InstallState,
}

struct ShownRow {
    id: GameId,
    wrap: NodeId,
    grip: NodeId,
    select: NodeId,
    image: NodeId,
    source: Option<Source>,
    name: NodeId,
    state: StateLine,
    hint: Hint,
    hide: NodeId,
    hide_icon: NodeId,
    laid: Option<Rect>,
    look: Option<RowLook>,
    hide_hovered: bool,
}

// Returns a row's layout style, gliding to new places only when asked.
fn row_style(glide: bool) -> Style {
    let glide = if glide { swap_glide() } else { None };
    Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(10.0), shrink: 0.0, glide, ..flow() }
}

// Returns a row's box for its picked, held and hovered state, with a shadow while held.
fn row_box(on: bool, held: bool, hovered: bool) -> BoxLook {
    let (fill, border) = match (held, on, hovered) {
        (true, _, _) => (white(0.1), white(0.25)),
        (false, true, _) => (white(0.1), white(0.45)),
        (false, false, true) => (white(0.06), white(0.2)),
        (false, false, false) => (white(0.04), white(0.08)),
    };
    let mut look = plate(fill, Some((border, false)), RADIUS_UI);
    if held {
        look.shadows = vec![HELD_SHADOW];
    }
    look
}

impl ShownRow {
    // Plants a sidebar row with its grip, icon, name, install line and hide button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<ShownRow> {
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        let scene = cx.scene()?;
        let wrap = scene.add(parent, Content::Box(row_box(false, false, false)));
        scene.set_style(wrap, row_style(true));
        scene.set_input(wrap, Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() });
        scene.watch_size(wrap, true);
        let grip = plant_icon(scene, wrap, Icon { shape: GRIP_VERTICAL, size: 15.0, spin: false }, white(1.0));
        scene.set_input(grip, Input { hit: Hit::None, ..Input::default() });
        scene.set(grip, Property::Opacity, 0.25);
        let select = scene.add(wrap, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(select, Style { align: Align::Center, gap: (10.0, 0.0), grow: 1.0, min, ..flow() });
        let input = Input { drag: true, cursor: Cursor::Grab, ..pressable(Focus::Stop, false) };
        scene.set_input(select, input);
        let image = plant_image(scene, select, source.clone(), 1.0);
        let column = scene.add(select, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        scene.set_input(column, Input { hit: Hit::None, ..Input::default() });
        let name = scene.add(column, plain_text());
        scene.set_style(name, Style { min, ..flow() });
        let state = StateLine::plant(scene, column);
        let hint = Hint::plant(cx, wrap, HintProps::default());
        let scene = cx.scene()?;
        let hide = scene.add(hint.node, Content::Box(plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE)));
        scene.set_style(hide, Style { padding: Edges::all(7.0), ..flow() });
        let hide_icon = plant_icon(scene, hide, Icon { shape: EYE_OFF, size: 14.0, spin: false }, white(1.0));
        scene.set_input(hide_icon, Input { hit: Hit::None, ..Input::default() });
        let mut row = ShownRow {
            id,
            wrap,
            grip,
            select,
            image,
            source,
            name,
            state,
            hint,
            hide,
            hide_icon,
            laid: None,
            look: None,
            hide_hovered: false,
        };
        row.hint.focus_with(hide);
        Some(row)
    }

    // Updates the row's icon, box, cursor, words, tooltip and hide button, skipping an unchanged look.
    fn dress(&mut self, cx: &mut Cx<'_>, look: RowLook) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        if self.look.as_ref() == Some(&look) && source == self.source {
            return;
        }
        let tip = HintProps { tip: Some(look.tip.clone()), placement: Placement::Bottom, wrap: None };
        self.hint.set(cx, tip);
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(source) = source.clone() {
                scene.set_content(self.image, Content::Image(icon_look(source)));
            }
            self.source = source;
        }
        let rest = row_box(look.on, look.held, false);
        let hover = if look.on || look.held { rest.clone() } else { row_box(false, false, true) };
        scene.set_content(self.wrap, Content::Box(rest.clone()));
        scene.set_states(self.wrap, lit(&rest, hover, None));
        let cursor = if look.held { Cursor::Grabbing } else { Cursor::Grab };
        scene.set_input(self.wrap, Input { hit: Hit::Box, cursor, drag: true, ..Input::default() });
        let input = Input { drag: true, cursor, ..pressable(Focus::Stop, false) };
        scene.set_input(self.select, input);
        scene.animate(self.grip, &[(Property::Opacity, if look.held { 0.6 } else { 0.25 })], motion_css());
        let access = Access {
            current: look.on,
            description: look.described.then(|| t(KEY_HINT)),
            ..Access::new(Role::Button, &look.name)
        };
        scene.set_access(self.select, access);
        let mut name = label(&look.name, super::sans(13.0, 500), white(if look.on { 1.0 } else { 0.8 }));
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        self.state.dress(scene, look.state);
        let removing = tv("settings.library.removeFromSidebar", &named(&look.name));
        scene.set_input(self.hide, pressable(Focus::Stop, look.last));
        scene.set_access(self.hide, Access::new(Role::Button, &removing));
        scene.set(self.hide, Property::Opacity, if look.last { 0.4 } else { 1.0 });
        self.look = Some(look);
        self.shade(scene);
    }

    // Draws the hide button's border and icon for its hover, staying at rest on the last game.
    fn shade(&self, scene: &mut Scene) {
        let last = self.look.as_ref().is_some_and(|look| look.last);
        let hovered = self.hide_hovered && !last;
        let border = if hovered { white(0.25) } else { white(0.1) };
        scene.set_content(self.hide, Content::Box(plate(white(0.0), Some((border, false)), RADIUS_TILE)));
        ink_to(scene, self.hide_icon, HIDE_INK, hovered);
    }

    // Removes the row and its tooltip.
    fn remove(self, cx: &mut Cx<'_>) {
        let wrap = self.wrap;
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(wrap);
        }
    }
}

// Returns the hover-length motion the grip fades with.
fn motion_css() -> Motion {
    crate::views::assets::css(crate::views::assets::HOVER_MS)
}

// ------------ Rows Not In The Sidebar ------------
// A hidden game is one button: its dimmed icon, name and install state, and a plus that puts it back.

struct HiddenRow {
    id: GameId,
    node: NodeId,
    image: NodeId,
    source: Option<Source>,
    name: NodeId,
    state: StateLine,
}

impl HiddenRow {
    // Plants a row for a game not in the sidebar, with a dimmed icon and a plus.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<HiddenRow> {
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        let scene = cx.scene()?;
        let rest = plate(white(0.03), Some((white(0.08), false)), RADIUS_UI);
        let hover = plate(white(0.06), Some((white(0.2), false)), RADIUS_UI);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let style = Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(10.0), shrink: 0.0, ..flow() };
        scene.set_style(node, style);
        scene.set_states(node, lit(&rest, hover, Some(PRESS_HIDDEN)));
        scene.set_input(node, pressable(Focus::Stop, false));
        let spacer = scene.add(node, Content::Group);
        scene.set_style(spacer, Style { size: (Dim::Px(15.0), Dim::Auto), shrink: 0.0, ..flow() });
        let image = plant_image(scene, node, source.clone(), 0.55);
        let column = scene.add(node, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(column, Style { direction: Direction::Column, grow: 1.0, min, ..flow() });
        scene.set_input(column, Input { hit: Hit::None, ..Input::default() });
        let name = scene.add(column, plain_text());
        scene.set_style(name, Style { min, ..flow() });
        let state = StateLine::plant(scene, column);
        let plus = scene.add(node, Content::Box(plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE)));
        scene.set_style(plus, Style { padding: Edges::all(7.0), shrink: 0.0, ..flow() });
        scene.set_input(plus, Input { hit: Hit::None, ..Input::default() });
        plant_icon(scene, plus, Icon { shape: PLUS, size: 14.0, spin: false }, white(0.5));
        Some(HiddenRow { id, node, image, source, name, state })
    }

    // Updates the hidden row's icon, name and install state.
    fn dress(&mut self, cx: &mut Cx<'_>) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        let state = install_state(cx.stores, self.id);
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(source) = source.clone() {
                scene.set_content(self.image, Content::Image(icon_look(source)));
            }
            self.source = source;
        }
        let name = game(self.id).name;
        let mut text = label(name, super::sans(13.0, 500), white(0.7));
        text.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(text));
        scene.set_access(self.node, Access::new(Role::Button, name));
        self.state.dress(scene, state);
    }
}

// ------------ Dragging ------------
// A press on a row that moves 4 px picks it up; the rest is in assets.rs, as on the rail. The page may scroll under
// a held row, so the pull counts how far the list itself moved.

struct Drag {
    id: GameId,
    start: f32,
    moved: bool,
    slots: Vec<Slot>,
    list_at: f32,
    held: Option<Held>,
    previewed: Option<usize>,
    settle: Option<u32>,
}

// ------------ The Panel ------------

pub struct LibraryPanel {
    pub node: NodeId,
    heading: GroupLabel,
    list: NodeId,
    rows: Vec<ShownRow>,
    hidden_block: NodeId,
    hidden_heading: GroupLabel,
    hidden_list: NodeId,
    hidden: Vec<HiddenRow>,
    drag: Option<Drag>,
    suppress_click: bool,
    reglide: Option<u32>,
}

// Returns the sidebar order, following another list's drag preview but never its own.
fn visible_order(stores: &Stores) -> Vec<GameId> {
    match &stores.library.preview {
        Some(preview) if preview.source != SOURCE => preview.order.clone(),
        _ => stores.library.visible.clone(),
    }
}

// Returns the main games not in the sidebar in any region, in table order; showing one adds its main entry.
fn hidden_games(visible: &[GameId]) -> Vec<GameId> {
    GameId::BASE.into_iter().filter(|id| !visible.iter().any(|shown| base_of(*shown) == *id)).collect()
}

impl LibraryPanel {
    // Returns the stores whose changes redraw the panel.
    pub fn reads() -> Changed {
        Changed::LIBRARY
            | Changed::GAMES
            | Changed::UI
            | Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::LANGUAGE
           
    }

    // Plants the panel with its sidebar list and the block of hidden games, then fills them.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> LibraryPanel {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let column = |gap: f32| Style { direction: Direction::Column, gap: (0.0, gap), ..flow() };
        let (list, hidden_block) = match cx.scene() {
            Some(scene) => {
                let list = scene.add(node, Content::Group);
                scene.set_style(list, column(8.0));
                let block = scene.add(node, Content::Group);
                let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(block, Style { margin, ..column(0.0) });
                (list, block)
            }
            None => (node, node),
        };
        let hidden_heading = GroupLabel::plant(cx, hidden_block, LabelProps::default());
        let hidden_list = match cx.scene() {
            Some(scene) => {
                let list = scene.add(hidden_block, Content::Group);
                scene.set_style(list, column(8.0));
                list
            }
            None => hidden_block,
        };
        let mut panel = LibraryPanel {
            node,
            heading,
            list,
            rows: Vec::new(),
            hidden_block,
            hidden_heading,
            hidden_list,
            hidden: Vec::new(),
            drag: None,
            suppress_click: false,
            reglide: None,
        };
        panel.update(cx, Changed::NONE);
        panel
    }

    // Redraws the heading with its count and brings both lists in line with the sidebar order.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let order = visible_order(cx.stores);
        let total = GameId::BASE.len();
        let vars = [("shown", Arg::Number(order.len() as f64)), ("total", Arg::Number(total as f64))];
        let hint = Some(tv("settings.library.visibleCount", &vars));
        self.heading.set(cx, LabelProps { label: t("settings.library.inSidebar"), hint, compact: false });
        self.sync_rows(cx, &order);
        self.sync_hidden(cx, &order);
    }

    // Removes, adds and reorders the sidebar rows to match the order and dresses each one.
    fn sync_rows(&mut self, cx: &mut Cx<'_>, order: &[GameId]) {
        let gone: Vec<usize> = (0..self.rows.len()).rev().filter(|at| !order.contains(&self.rows[*at].id)).collect();
        for at in gone {
            self.rows.remove(at).remove(cx);
        }
        let before: Vec<GameId> = self.rows.iter().map(|row| row.id).collect();
        for id in order {
            if !self.rows.iter().any(|row| row.id == *id) {
                if let Some(row) = ShownRow::plant(cx, self.list, *id) {
                    self.rows.push(row);
                }
            }
        }
        self.rows.sort_by_key(|row| order.iter().position(|id| *id == row.id));
        let moved = before.iter().ne(order.iter());
        let selected = cx.stores.session.settings_game;
        let held = self.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id);
        let (last, described) = (order.len() <= 1, order.len() > 1);
        for (index, row) in self.rows.iter_mut().enumerate() {
            let name = game(row.id).name.to_string();
            let tip = if last {
                t("settings.library.keepOne")
            } else {
                tv("settings.library.removeFromSidebar", &named(&name))
            };
            let state = install_state(cx.stores, row.id);
            let look =
                RowLook { on: row.id == selected, held: held == Some(row.id), last, described, name, tip, state };
            row.dress(cx, look);
            if let (true, Some(scene)) = (moved, cx.scene()) {
                scene.reorder(row.wrap, index);
            }
        }
    }

    // Plants the hidden rows again when the hidden set changes and hides the block when it is empty.
    fn sync_hidden(&mut self, cx: &mut Cx<'_>, order: &[GameId]) {
        let wanted = hidden_games(order);
        if wanted.iter().ne(self.hidden.iter().map(|row| &row.id)) {
            for row in self.hidden.drain(..) {
                if let Some(scene) = cx.scene() {
                    scene.remove(row.node);
                }
            }
            for id in &wanted {
                if let Some(row) = HiddenRow::plant(cx, self.hidden_list, *id) {
                    self.hidden.push(row);
                }
            }
        }
        for row in &mut self.hidden {
            row.dress(cx);
        }
        self.hidden_heading.set(cx, LabelProps { label: t("settings.library.notInSidebar"), ..LabelProps::default() });
        if let Some(scene) = cx.scene() {
            let display = if wanted.is_empty() { Display::None } else { Display::Flex };
            let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
            let style = Style { display, direction: Direction::Column, margin, ..flow() };
            scene.set_style(self.hidden_block, style);
        }
    }

    // Handles row sizes, drag, keyboard moves, hover, picking, hiding and showing games.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        match event {
            Event::Sized { node, rect } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.wrap == *node) {
                    row.laid = Some(*rect);
                    return true;
                }
            }
            Event::Timer(id) if self.reglide == Some(*id) => {
                self.reglide = None;
                if let Some(scene) = cx.scene() {
                    for row in &self.rows {
                        scene.set_style(row.wrap, row_style(true));
                    }
                }
                return true;
            }
            Event::Timer(id) if self.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) => {
                self.land(cx);
                return true;
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = self.rows.iter().position(|row| row.wrap == *node || row.select == *node) {
                    self.dragged(cx, at, *phase, *y);
                    return true;
                }
            }
            Event::Key(key) => {
                let focused = cx.scene().and_then(|scene| focus::focused(scene));
                let at = self.rows.iter().position(|row| Some(row.select) == focused);
                if let (Some(at), None) = (at, self.drag.as_ref()) {
                    if let Some(to) = key_target(key, at, self.rows.len()) {
                        self.keyed(cx, at, to);
                        return true;
                    }
                }
            }
            Event::Hover { node, on } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.hide == *node) {
                    row.hide_hovered = *on;
                    if let Some(scene) = cx.scene() {
                        row.shade(scene);
                    }
                }
            }
            _ => {}
        }
        let mut took = false;
        let mut picked = None;
        let mut hidden = None;
        for row in &mut self.rows {
            took |= row.hint.event(cx, event);
            if activated(cx, row.select, event) {
                picked = Some((row.id, row.image));
            }
            let last = row.look.as_ref().is_some_and(|look| look.last);
            if !last && activated(cx, row.hide, event) {
                hidden = Some(row.id);
            }
        }
        if let Some((id, image)) = picked {
            if std::mem::take(&mut self.suppress_click) && matches!(event, Event::Click { .. }) {
                return true;
            }
            if id != cx.stores.session.settings_game {
                if let Some(rect) = cx.scene().and_then(|scene| scene.bounds(image)) {
                    let now = cx.now;
                    start_game_switch_wave(cx.ui, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, now);
                }
            }
            set_settings_game(cx.stores, id);
            if id != cx.stores.ui.active_game {
                set_active_game(cx, id);
            }
            return true;
        }
        if let Some(id) = hidden {
            store::hide(cx, id);
            return true;
        }
        let shown = self.hidden.iter().find(|row| activated(cx, row.node, event)).map(|row| row.id);
        if let Some(id) = shown {
            store::show(cx, id);
            return true;
        }
        took
    }

    // Clears a drag preview still in progress and removes the panel.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        if self.drag.is_some() {
            set_preview(cx, SOURCE, None);
        }
        for row in self.rows.drain(..) {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Moves the focused row's game to a new place and announces the move.
    fn keyed(&mut self, cx: &mut Cx<'_>, at: usize, to: usize) {
        let id = self.rows[at].id;
        let total = self.rows.len();
        move_to(cx, id, to);
        announce_moved(cx, "settings.library.moved", id, to, total);
    }

    // Returns the list's top on screen, or zero before it is laid out.
    fn list_top(&self, cx: &mut Cx<'_>) -> f32 {
        cx.scene().and_then(|scene| scene.bounds(self.list)).map_or(0.0, |rect| rect.y)
    }

    // Starts, moves or drops a row drag, ignoring a drag when fewer than two rows are shown.
    fn dragged(&mut self, cx: &mut Cx<'_>, at: usize, phase: Phase, y: f32) {
        match phase {
            Phase::Start => {
                if self.rows.len() < 2 {
                    return;
                }
                if self.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                self.suppress_click = false;
                let list_at = self.list_top(cx);
                let id = self.rows[at].id;
                self.drag = Some(Drag {
                    id,
                    start: y,
                    moved: false,
                    slots: Vec::new(),
                    list_at,
                    held: None,
                    previewed: None,
                    settle: None,
                });
            }
            Phase::Move => self.pulled(cx, y),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Lifts the row once the pointer moves far enough, then shifts the others and previews the new order.
    fn pulled(&mut self, cx: &mut Cx<'_>, y: f32) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.settle.is_none()) else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slots: Option<Vec<Slot>> = self
                .rows
                .iter()
                .map(|row| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h }))
                .collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.drag = None;
                return;
            };
            drag.slots = slots;
            drag.moved = true;
            self.suppress_click = true;
        }
        let list = self.list;
        if let Some(scene) = cx.scene() {
            if let Some(scroller) = scroll::nearest(scene, list) {
                scroll::edge_scroll(scene, scroller, y);
            }
        }
        let list_now = self.list_top(cx);
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(from) = self.rows.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let scrolled = drag.list_at - list_now;
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        let changed = drag.previewed != Some(to);
        drag.previewed = Some(to);
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                if index == from {
                    scene.set(row.wrap, Property::OffsetY, offset);
                    scene.set(row.wrap, Property::Scale, LIFT_SCALE);
                } else {
                    scene.animate(row.wrap, &[(Property::OffsetY, shift_for(&held, index))], shift());
                }
            }
        }
        let ids: Vec<GameId> = self.rows.iter().map(|row| row.id).collect();
        if changed {
            set_preview(cx, SOURCE, preview_order(&ids, from, to));
        }
        self.relook(cx);
    }

    // Lets a held row settle into its new place, or lands it at once with reduced motion.
    fn dropped(&mut self, cx: &mut Cx<'_>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.drag = None;
            return;
        };
        if motion::reduced() {
            self.land(cx);
            return;
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
        if let (Some(row), Some(scene)) = (self.rows.get(held.from), cx.scene()) {
            scene.animate(row.wrap, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.drag.as_mut() {
            drag.settle = Some(timer);
        }
    }

    // Ends the drag, saving the new order when the row moved, and clears the preview.
    fn land(&mut self, cx: &mut Cx<'_>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let held = drag.held.filter(|held| held.to != held.from);
        if let Some(scene) = cx.scene() {
            for row in &self.rows {
                if held.is_some() {
                    scene.set_style(row.wrap, row_style(false));
                }
                scene.set(row.wrap, Property::OffsetY, 0.0);
                scene.set(row.wrap, Property::Scale, 1.0);
            }
        }
        if let Some(held) = held {
            move_to(cx, drag.id, held.to);
            self.reglide = Some(cx.timer(Duration::ZERO));
        }
        set_preview(cx, SOURCE, None);
        self.relook(cx);
    }

    // Dresses the rows again for the current order.
    fn relook(&mut self, cx: &mut Cx<'_>) {
        let order = visible_order(cx.stores);
        self.sync_rows(cx, &order);
    }
}

// ------------ Game Storage ------------
// The Storage section on the Games settings tab: how much disk the selected game, its mods, its shaders and its
// captures use, and the files in its folder that Peebify didn't install.

const MODS_TONE: Color = Color { r: 0xc0, g: 0x84, b: 0xfc, a: 1.0 };
const SHADERS_TONE: Color = Color { r: 0x38, g: 0xbd, b: 0xf8, a: 1.0 };
const MEDIA_TONE: Color = Color { r: 0xff, g: 0xa7, b: 0x26, a: 1.0 };
const OTHER_TONE: Color = Color { r: 148, g: 163, b: 184, a: 0.55 };
const FREE_TONE: Color = white(0.07);
const RESCAN_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const BAR: f32 = 8.0;

// ------------ Measuring ------------
// A scan walks the whole install, so one game is measured at a time and the result kept for the session.
// Settings measures every installed game in the background on opening, and a finished scan marks the games bit.

type Next = Box<dyn FnOnce(&mut Cx<'_>)>;

#[derive(Default)]
struct Scans {
    cache: HashMap<GameId, Storage>,
    inflight: HashSet<GameId>,
    waiting: HashMap<GameId, Vec<Next>>,
}

// Measures a game's storage unless a scan is already running, then runs whatever waited on it.
fn scan(cx: &mut Cx<'_>, id: GameId, next: Option<Next>) {
    let scans = cx.ui.slot::<Scans>();
    if let Some(next) = next {
        scans.waiting.entry(id).or_default().push(next);
    }
    if !scans.inflight.insert(id) {
        return;
    }
    cx.stores.changed.insert(Changed::GAMES);
    get_game_storage(cx, id, move |cx, _, storage| {
        let scans = cx.ui.slot::<Scans>();
        scans.inflight.remove(&id);
        if let Some(storage) = storage {
            scans.cache.insert(id, storage);
        }
        let waiting = scans.waiting.remove(&id).unwrap_or_default();
        cx.stores.changed.insert(Changed::GAMES);
        for next in waiting {
            next(cx);
        }
    });
}

// Tells whether a download or other job is running for the game.
fn job_running(stores: &Stores, id: GameId) -> bool {
    stores.queue.jobs.iter().any(|job| job.game_id == id.as_str() && is_active_job(job))
}

// Tells whether a game needs measuring: installed, not yet measured and no job running.
fn needs_scan(cached: bool, job: bool, installed: bool) -> bool {
    !cached && !job && installed
}

// Measures the listed games one after another in the background, skipping those that need no scan.
pub fn preload(cx: &mut Cx<'_>, ids: &[GameId]) {
    let mut rest = ids.to_vec();
    while !rest.is_empty() {
        let id = rest.remove(0);
        let cached = cx.ui.slot::<Scans>().cache.contains_key(&id);
        if needs_scan(cached, job_running(cx.stores, id), cx.stores.games.installed.contains(&id)) {
            scan(cx, id, Some(Box::new(move |cx: &mut Cx<'_>| preload(cx, &rest))));
            return;
        }
    }
}

// ------------ The Numbers ------------
// Game files take the game's playtime color; the rest come from the same palette. The bar spans the drive when its
// size is known (the game's parts, then what else uses the drive, then free space), else the game's parts alone.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Game,
    Mods,
    Shaders,
    Media,
}

const PARTS: [Part; 4] = [Part::Game, Part::Mods, Part::Shaders, Part::Media];

// Returns the name a storage part goes by in the rows and legend.
fn part_label(part: Part) -> String {
    t(match part {
        Part::Game => "settings.storage.gameFiles",
        Part::Mods => "settings.storage.mods",
        Part::Shaders => "settings.storage.shaders",
        Part::Media => "settings.storage.media",
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Totals {
    game: f64,
    mods: f64,
    shaders: f64,
    media: f64,
    total: f64,
    used: f64,
    used_width: f64,
    disk_known: bool,
}

impl Totals {
    // Adds up the game's parts and works out how much of the drive the bar's used part covers.
    fn of(shown: Option<&Storage>) -> Totals {
        let Some(shown) = shown else {
            return Totals::default();
        };
        let mods = shown.mods.as_ref().map_or(0.0, |mods| mods.bytes);
        let shaders = shown.shaders.as_ref().map_or(0.0, |shaders| shaders.bytes + shaders.cache_bytes);
        let (game, media) = (shown.game_bytes, shown.media.bytes);
        let total = game + mods + shaders + media;
        let (drive, free) = (shown.total.unwrap_or(0.0), shown.free.unwrap_or(0.0));
        let disk_known = shown.total.is_some() && shown.free.is_some() && drive > 0.0;
        let used = if disk_known { total.max(drive - free) } else { total };
        let used_width = match (used > 0.0, disk_known) {
            (false, _) => 0.0,
            (true, true) => used / drive * 100.0,
            (true, false) => 100.0,
        };
        Totals { game, mods, shaders, media, total, used, used_width, disk_known }
    }

    // Returns the bytes one part takes.
    fn bytes(&self, part: Part) -> f64 {
        match part {
            Part::Game => self.game,
            Part::Mods => self.mods,
            Part::Shaders => self.shaders,
            Part::Media => self.media,
        }
    }

    // Returns one part's share of the used part in percent, or zero when nothing is used.
    fn share(&self, part: Part) -> f64 {
        if self.used > 0.0 {
            self.bytes(part) / self.used * 100.0
        } else {
            0.0
        }
    }
}

// Returns the translated line for the key with its count filled in.
fn counted(key: &str, count: f64) -> String {
    tv(key, &[("count", Arg::Number(count))])
}

// Returns how many screenshots and clips the game has, or a blank line before the scan.
fn media_text(shown: Option<&Storage>) -> String {
    let Some(media) = shown.map(|shown| &shown.media) else {
        return " ".to_string();
    };
    if media.screenshots + media.clips == 0.0 {
        return t("settings.storage.noMedia");
    }
    let shots = (media.screenshots > 0.0).then(|| counted("settings.storage.screenshots", media.screenshots));
    let clips = (media.clips > 0.0).then(|| counted("settings.storage.clips", media.clips));
    [shots, clips].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

// Returns how many mods are installed or that mods are unsupported, blank before the scan.
fn mods_text(shown: Option<&Storage>, name: &str) -> String {
    match shown.map(|shown| shown.mods.as_ref()) {
        None => " ".to_string(),
        Some(None) => tv("settings.storage.modsUnsupported", &named(name)),
        Some(Some(mods)) if mods.installed == 0.0 => t("settings.storage.noMods"),
        Some(Some(mods)) => counted("settings.storage.modCount", mods.installed),
    }
}

// Returns how the shader bytes split into saved and compiled, or a blank line without shaders.
fn shaders_text(shown: Option<&Storage>, totals: &Totals) -> String {
    let Some(shaders) = shown.and_then(|shown| shown.shaders.as_ref()) else {
        return " ".to_string();
    };
    if totals.shaders == 0.0 {
        return t("settings.storage.noShaders");
    }
    let key = if shaders.windows_bytes > 0.0 {
        "settings.storage.shadersPartsWindows"
    } else {
        "settings.storage.shadersParts"
    };
    let parts =
        [("saved", Arg::Text(fmt_bytes(shaders.bytes))), ("compiled", Arg::Text(fmt_bytes(shaders.cache_bytes)))];
    tv(key, &parts)
}

// Returns how many files Peebify did not install and their bytes, or nothing when there are none.
fn unknown_files(shown: Option<&Storage>) -> Option<(f64, f64)> {
    let shown = shown?;
    shown.unknown_files.filter(|files| *files > 0.0).map(|files| (files, shown.unknown_bytes.unwrap_or(0.0)))
}

// Returns the row look for the files Peebify did not install, with their count, size and Open.
fn unknown_look((files, bytes): (f64, f64)) -> StorageRowLook {
    let vars = [("count", Arg::Number(files)), ("size", Arg::Text(fmt_bytes(bytes)))];
    StorageRowLook {
        title: t("settings.storage.unknown"),
        description: t("settings.storage.unknownText"),
        mono: false,
        size: Some(tv("settings.storage.unknownSize", &vars)),
        button: open_label(),
    }
}

// Returns the bar's spoken breakdown of every part and the free space, unknown when the drive is.
fn breakdown(totals: &Totals, free: f64) -> String {
    let free = if totals.disk_known { fmt_bytes(free) } else { "?".to_string() };
    let vars = [
        ("game", Arg::Text(fmt_bytes(totals.game))),
        ("mods", Arg::Text(fmt_bytes(totals.mods))),
        ("shaders", Arg::Text(fmt_bytes(totals.shaders))),
        ("media", Arg::Text(fmt_bytes(totals.media))),
        ("free", Arg::Text(free)),
    ];
    tv("settings.storage.breakdown", &vars)
}

// ------------ Rows ------------
// One line of the box: an icon tile, a title over a one-line description (the path in the monospaced face), and on
// the right the size and a button.

#[derive(Clone, Debug, PartialEq)]
struct StorageRowLook {
    title: String,
    description: String,
    mono: bool,
    size: Option<String>,
    button: Option<ButtonProps>,
}

struct Row {
    node: NodeId,
    title: NodeId,
    description: NodeId,
    size: Option<(NodeId, NodeId)>,
    right: NodeId,
    button: Option<ActionButton>,
    look: Option<StorageRowLook>,
}

impl Row {
    // Adds a storage row with its icon tile, title, description and an empty right side.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, icon: &'static [&'static str]) -> Option<Row> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        let padding = Edges { top: 14.0, right: 20.0, bottom: 14.0, left: 20.0 };
        let line = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(node, line);
        let left = scene.add(node, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(left, Style { align: Align::Center, gap: (12.0, 0.0), min, ..flow() });
        let tile = scene.add(left, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let side = (Dim::Px(36.0), Dim::Px(36.0));
        let middle = Align::Center;
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        plant_icon(scene, tile, Icon { shape: icon, size: 16.0, spin: false }, white(0.7));
        let column = scene.add(left, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        let title = scene.add(column, plain_text());
        scene.set_style(title, flow());
        let description = scene.add(column, plain_text());
        let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(description, Style { margin, min, ..flow() });
        let right = scene.add(node, Content::Group);
        scene.set_style(right, Style { align: Align::Center, gap: (14.0, 0.0), shrink: 0.0, ..flow() });
        Some(Row { node, title, description, size: None, right, button: None, look: None })
    }

    // Shows the row's texts, size and button, doing nothing when the look is unchanged.
    fn set(&mut self, cx: &mut Cx<'_>, look: StorageRowLook) {
        if self.look.as_ref() == Some(&look) {
            return;
        }
        match (&look.button, self.button.as_mut()) {
            (Some(props), Some(button)) => button.set(cx, props.clone()),
            (Some(props), None) => self.button = Some(ActionButton::plant(cx, self.right, props.clone())),
            (None, _) => {
                if let Some(button) = self.button.take() {
                    button.remove(cx);
                }
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.title, Content::Text(label(&look.title, super::sans(14.0, 500), white(1.0))));
        let font = if look.mono { super::tailwind_mono(11.5, 400) } else { super::sans(12.5, 400) };
        let mut line = label(&look.description, font, white(0.55));
        (line.line_height, line.trim) = (super::LEADING_SNUG, Trim::Ellipsis);
        scene.set_content(self.description, Content::Text(line));
        match (&look.size, self.size) {
            (Some(size), at) => {
                let (node, words) = at.unwrap_or_else(|| {
                    let node = scene.insert(self.right, 0, Content::Group);
                    let min = (Dim::Px(64.0), Dim::Auto);
                    scene.set_style(node, Style { min, justify: Align::End, shrink: 0.0, ..flow() });
                    let words = scene.add(node, plain_text());
                    scene.set_style(words, flow());
                    (node, words)
                });
                let mut text = label(size, super::sans(13.0, 500), white(1.0));
                text.tabular = true;
                scene.set_content(words, Content::Text(text));
                self.size = Some((node, words));
            }
            (None, Some((node, _))) => {
                scene.remove(node);
                self.size = None;
            }
            (None, None) => {}
        }
        self.look = Some(look);
    }

    // Tells whether the row's button was pressed.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.button.as_mut().is_some_and(|button| button.event(cx, event).is_some())
    }

    // Removes the number box from the scene.
    fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Returns the Open button for a row.
fn open_label() -> Option<ButtonProps> {
    Some(ButtonProps { label: t("common.open"), ..ButtonProps::default() })
}

// Returns the Manage button for a row, enabled or not.
fn manage(disabled: bool) -> Option<ButtonProps> {
    Some(ButtonProps { label: t("settings.storage.manage"), disabled, ..ButtonProps::default() })
}

// ------------ The Bar ------------
// The used part (game pieces with 2 px gaps, at least 4 px each, then the rest of the drive) over the free track.
// A change after the first glides every width, least width and gap over 300 ms, one step per frame.

const GLIDE_MS: f32 = 300.0;

type Sizes = [f32; 13];

// Returns how far through the bar's glide the given moment is, from zero to one and beyond.
fn glided(since: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(since).as_secs_f32() * 1000.0 / GLIDE_MS
}

// Returns the bar's used width and each piece's width, least width and gap for the totals.
fn sizes_of(totals: &Totals) -> Sizes {
    let mut sizes = [0.0; 13];
    sizes[0] = totals.used_width as f32;
    for (at, part) in PARTS.into_iter().enumerate() {
        let shown = totals.bytes(part) > 0.0;
        sizes[1 + at] = totals.share(part) as f32;
        (sizes[5 + at], sizes[9 + at]) = if shown { (4.0, 2.0) } else { (0.0, 0.0) };
    }
    sizes
}

struct Bar {
    track: NodeId,
    used: NodeId,
    pieces: [NodeId; 4],
    other: NodeId,
    legend: NodeId,
    keys: Vec<NodeId>,
    drawn: Option<(Vec<(Color, String, bool)>, Vec<f64>, Color, bool, String)>,
    from: Sizes,
    to: Sizes,
    since: Option<Instant>,
}

impl Bar {
    // Returns the bar's sizes at the given moment of its glide, or its target when not gliding.
    fn at(&self, now: Instant) -> Sizes {
        let Some(since) = self.since else {
            return self.to;
        };
        let eased = EASE_STANDARD.y(glided(since, now));
        std::array::from_fn(|at| self.from[at] + (self.to[at] - self.from[at]) * eased)
    }

    // Applies the used width and each piece's width, least width and gap to the bar.
    fn lay(&self, scene: &mut Scene, sizes: &Sizes) {
        let full = Dim::Pct(100.0);
        scene.set_style(self.used, Style { size: (Dim::Pct(sizes[0]), full), shrink: 0.0, ..flow() });
        for (at, piece) in self.pieces.iter().enumerate() {
            let margin = Edges { right: Dim::Px(sizes[9 + at]), ..Edges::all(Dim::Px(0.0)) };
            let min = (Dim::Px(sizes[5 + at]), Dim::Auto);
            let size = (Dim::Pct(sizes[1 + at]), full);
            scene.set_style(*piece, Style { size, min, margin, shrink: 0.0, ..flow() });
        }
    }

    // Sets the bar's new sizes, at once the first time or with reduced motion, else gliding to them.
    fn glide(&mut self, scene: &mut Scene, sizes: Sizes, now: Instant) {
        if self.drawn.is_none() || peebify_ui::motion::reduced() {
            (self.from, self.to, self.since) = (sizes, sizes, None);
            self.lay(scene, &sizes);
        } else if sizes != self.to {
            (self.from, self.to, self.since) = (self.at(now), sizes, Some(now));
        }
    }

    // Lays the bar out for this frame and tells whether its glide is still running.
    fn step(&mut self, scene: Option<&mut Scene>, now: Instant) -> bool {
        if self.since.is_none_or(|since| glided(since, now) >= 1.0) {
            self.since = None;
        }
        let sizes = self.at(now);
        if let Some(scene) = scene {
            self.lay(scene, &sizes);
        }
        self.since.is_some()
    }

    // Adds the empty bar track, its pieces and the legend row under it.
    fn plant(scene: &mut Scene, parent: NodeId) -> Bar {
        let round = Corners::all(BAR / 2.0);
        let track = scene.add(parent, Content::Box(BoxLook { radius: round, ..plate(FREE_TONE, None, 0.0) }));
        let margin = Edges { top: Dim::Px(14.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(BAR)), margin, ..flow() });
        scene.set_clip(track, Clip::Rounded(round));
        let used = scene.add(track, Content::Group);
        scene.set_clip(used, Clip::Rounded(round));
        let pieces = PARTS.map(|_| scene.add(used, plain_box()));
        let other = scene.add(used, Content::Box(BoxLook { radius: round, ..plate(OTHER_TONE, None, 0.0) }));
        let legend = scene.add(parent, Content::Group);
        let margin = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(legend, Style { wrap: true, gap: (18.0, 6.0), margin, ..flow() });
        let flat = [0.0; 13];
        Bar { track, used, pieces, other, legend, keys: Vec::new(), drawn: None, from: flat, to: flat, since: None }
    }

    // Colors the bar's pieces, glides it to the new totals and rebuilds the legend when its keys change.
    fn dress(
        &mut self,
        scene: &mut Scene,
        (tones, totals): ([Color; 4], &Totals),
        keys: Vec<(Color, String, bool)>,
        name: String,
        now: Instant,
    ) {
        let widths: Vec<f64> = PARTS.iter().map(|part| totals.share(*part)).collect();
        let drawn = (keys.clone(), widths.clone(), tones[0], totals.disk_known, name.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        scene.set_access(self.track, Access::new(Role::Image, &name));
        let round = Corners::all(BAR / 2.0);
        for (piece, tone) in self.pieces.iter().zip(tones) {
            scene.set_content(*piece, Content::Box(BoxLook { radius: round, ..plate(tone, None, 0.0) }));
        }
        self.glide(scene, sizes_of(totals), now);
        let other = if totals.disk_known {
            Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() }
        } else {
            Style { size: (Dim::Px(0.0), Dim::Auto), shrink: 0.0, ..flow() }
        };
        scene.set_style(self.other, other);
        if self.drawn.as_ref().map(|drawn| &drawn.0) != Some(&keys) {
            for key in self.keys.drain(..) {
                scene.remove(key);
            }
            for (tone, text, ringed) in &keys {
                self.keys.push(legend_key(scene, self.legend, *tone, text, *ringed));
            }
        }
        self.drawn = Some(drawn);
    }
}

// Adds a legend key with its small colored square, ringed for free space, and its label.
fn legend_key(scene: &mut Scene, parent: NodeId, tone: Color, text: &str, ringed: bool) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
    let ring = ringed.then_some((white(0.2), false));
    let square = scene.add(node, Content::Box(plate(tone, ring, 2.0)));
    scene.set_style(square, Style { size: (Dim::Px(8.0), Dim::Px(8.0)), shrink: 0.0, ..flow() });
    let words = scene.add(node, Content::Text(label(text, super::sans(11.5, 400), white(0.6))));
    scene.set_style(words, flow());
    node
}

// ------------ The Rescan Button ------------
// A link-like button beside the heading whose arrows spin while a scan runs; it rests while one runs or a job does.

struct Rescan {
    node: NodeId,
    ink: NodeId,
    icon: NodeId,
    text: NodeId,
    drawn: Option<(bool, bool, String)>,
    hovered: bool,
}

impl Rescan {
    // Adds the empty rescan button beside the heading.
    fn plant(scene: &mut Scene, parent: NodeId) -> Rescan {
        let node = scene.add(parent, plain_box());
        let margin = Edges { top: Dim::Px(-4.0), bottom: Dim::Px(-4.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { top: 4.0, right: 8.0, bottom: 4.0, left: 8.0 };
        scene.set_style(node, Style { margin, padding, shrink: 0.0, ..flow() });
        let ink = scene.add(node, Content::Group);
        scene.set_style(ink, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        let icon = scene.add(ink, Content::Group);
        let text = scene.add(ink, plain_text());
        scene.set_style(text, flow());
        Rescan { node, ink, icon, text, drawn: None, hovered: false }
    }

    // Draws the rescan button, spinning its arrows while scanning and resting while disabled.
    fn dress(&mut self, scene: &mut Scene, scanning: bool, disabled: bool) {
        let words = t("settings.storage.rescan");
        let drawn = (scanning, disabled, words.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        if self.drawn.as_ref().map(|drawn| drawn.0) != Some(scanning) {
            scene.remove(self.icon);
            let icon = Icon { shape: REFRESH_CW, size: 13.0, spin: scanning && !peebify_ui::motion::reduced() };
            self.icon = plant_icon(scene, self.ink, icon, white(1.0));
            scene.reorder(self.icon, 0);
        }
        scene.set_content(self.text, Content::Text(label(&words, super::sans(12.0, 500), white(1.0))));
        let rest = plate(white(0.0), None, RADIUS_TILE);
        let hover = if disabled { rest.clone() } else { plate(white(0.06), None, RADIUS_TILE) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, None));
        let input = pressable(Focus::Stop, disabled);
        scene.set_input(self.node, Input { cursor: if disabled { Cursor::Default } else { Cursor::Pointer }, ..input });
        scene.set_access(self.node, Access::new(Role::Button, &words));
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Brightens the rescan button while hovered unless it is disabled.
    fn shade(&self, scene: &mut Scene) {
        let disabled = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        ink_to(scene, self.ink, RESCAN_INK, self.hovered && !disabled);
    }
}

// ------------ Section ------------

struct Shown {
    header: NodeId,
    rescan: Rescan,
    group: GroupBox,
    total: NodeId,
    used_by: NodeId,
    free: Option<NodeId>,
    head_row: NodeId,
    bar: Bar,
    files: Row,
    unknown: Option<Row>,
    mods: Row,
    shaders: Option<Row>,
    media: Row,
}

struct Empty {
    heading: GroupLabel,
    group: GroupBox,
    row: Row,
}

enum Body {
    Shown(Box<Shown>),
    Empty(Empty),
    None,
}

pub struct GameStorage {
    pub node: NodeId,
    body: Body,
    tick: u32,
    asked: Option<(GameId, bool, bool, u32)>,
}

// Returns the game picked in Settings.
fn game_of(cx: &Cx<'_>) -> GameId {
    cx.stores.session.settings_game
}

impl GameStorage {
    // Tells the page which store changes the storage section follows.
    pub fn reads() -> Changed {
        Changed::SESSION | Changed::GAMES | Changed::QUEUE | Changed::CUSTOMIZATION | Changed::LANGUAGE
    }

    // Adds the storage section and fills it for the picked game.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameStorage {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let mut storage = GameStorage { node, body: Body::None, tick: 0, asked: None };
        storage.update(cx, Changed::NONE);
        storage
    }

    // Scans the picked game when needed and shows its storage, or a nothing installed row.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = game_of(cx);
        let installed = cx.stores.games.installed.contains(&id);
        let job = job_running(cx.stores, id);
        let asked = (id, installed, job, self.tick);
        if self.asked != Some(asked) {
            self.asked = Some(asked);
            if installed && !job {
                scan(cx, id, None);
            }
        }
        match (&self.body, installed) {
            (Body::Shown(_), true) | (Body::Empty(_), false) => {}
            _ => {
                self.clear(cx);
                self.body = if installed { self.plant_shown(cx) } else { self.plant_empty(cx) };
            }
        }
        let name = game(id).name;
        let scans = cx.ui.slot::<Scans>();
        let (shown, scanning) = (scans.cache.get(&id).cloned(), scans.inflight.contains(&id) && !job);
        let tone = cx.stores.customization.game_color(id.as_str());
        match &mut self.body {
            Body::Shown(body) => body.dress(cx, name, shown.as_ref(), scanning, job, tone),
            Body::Empty(body) => {
                body.heading.set(cx, LabelProps { label: t("settings.storage.title"), ..LabelProps::default() });
                let description = tv("settings.storage.nothingText", &named(name));
                let look = StorageRowLook {
                    title: t("settings.storage.nothingTitle"),
                    description,
                    mono: false,
                    size: None,
                    button: None,
                };
                body.row.set(cx, look);
            }
            Body::None => {}
        }
    }

    // Steps the bar's glide each frame and handles rescan and each row's button.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let Body::Shown(body) = &mut self.body else {
            return false;
        };
        if let Event::Frame(now) = event {
            if body.bar.since.is_some() && !body.bar.step(cx.scene(), *now) {
                cx.frames(false);
            }
            return false;
        }
        let id = game_of(cx);
        if let Event::Hover { node, on } = event {
            if *node == body.rescan.node {
                body.rescan.hovered = *on;
                if let Some(scene) = cx.scene() {
                    body.rescan.shade(scene);
                }
            }
        }
        let rescan_off = body.rescan.drawn.as_ref().is_none_or(|drawn| drawn.1);
        if !rescan_off && activated(cx, body.rescan.node, event) {
            self.tick = self.tick.wrapping_add(1);
            self.update(cx, Changed::NONE);
            return true;
        }
        if body.files.event(cx, event) || body.unknown.as_mut().is_some_and(|row| row.event(cx, event)) {
            open_game_folder(cx, id);
            return true;
        }
        if body.mods.event(cx, event) {
            if cx.stores.ui.active_game != id {
                set_active_game(cx, id);
            }
            set_view(cx, View::Mods);
            return true;
        }
        if body.shaders.as_mut().is_some_and(|row| row.event(cx, event)) {
            show_shaders_game(cx.stores, id.as_str());
            set_settings_cat(cx.stores, SettingsCategory::Shaders);
            return true;
        }
        if body.media.event(cx, event) {
            open_screenshot_folder(cx, id);
            return true;
        }
        false
    }

    // Removes the section and everything in it.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.clear(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Removes the shown or empty body, stopping frames if the bar was gliding.
    fn clear(&mut self, cx: &mut Cx<'_>) {
        match std::mem::replace(&mut self.body, Body::None) {
            Body::Shown(body) => {
                let header = body.header;
                if body.bar.since.is_some() {
                    cx.frames(false);
                }
                body.group.remove(cx);
                if let Some(scene) = cx.scene() {
                    scene.remove(header);
                }
            }
            Body::Empty(body) => {
                body.heading.remove(cx);
                body.group.remove(cx);
            }
            Body::None => {}
        }
    }

    // Builds the heading, box and single row shown while the game is not installed.
    fn plant_empty(&mut self, cx: &mut Cx<'_>) -> Body {
        let heading = GroupLabel::plant(cx, self.node, LabelProps::default());
        let group = GroupBox::plant(cx, self.node, BoxProps::default());
        match Row::plant(cx, group.node, HARD_DRIVE) {
            Some(row) => Body::Empty(Empty { heading, group, row }),
            None => Body::None,
        }
    }

    // Builds the heading with rescan, the total and bar, and the game files, mods and media rows.
    fn plant_shown(&mut self, cx: &mut Cx<'_>) -> Body {
        let Some(scene) = cx.scene() else {
            return Body::None;
        };
        let header = scene.add(self.node, Content::Group);
        let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
        let head = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), margin, padding, ..flow() };
        scene.set_style(header, head);
        let mut title = label(&t("settings.storage.title"), super::sans(12.0, 600), white(0.55));
        (title.upper, title.tracking_em) = (true, 0.07);
        let heading = scene.add(header, Content::Text(title));
        scene.set_style(heading, flow());
        scene.set_access(heading, Access::new(Role::Heading(3), &t("settings.storage.title")));
        let rescan = Rescan::plant(scene, header);
        let group = GroupBox::plant(cx, self.node, BoxProps::default());
        let Some(scene) = cx.scene() else {
            return Body::None;
        };
        let summary = scene.add(group.node, Content::Group);
        let padding = Edges { top: 18.0, right: 20.0, bottom: 16.0, left: 20.0 };
        scene.set_style(summary, Style { direction: Direction::Column, padding, ..flow() });
        let head_row = scene.add(summary, Content::Group);
        let wrap = Style { wrap: true, align: Align::End, justify: Align::Between, gap: (24.0, 8.0), ..flow() };
        scene.set_style(head_row, wrap);
        let left = scene.add(head_row, Content::Group);
        scene.set_style(left, Style { direction: Direction::Column, ..flow() });
        let total = scene.add(left, plain_text());
        scene.set_style(total, flow());
        let used_by = scene.add(left, plain_text());
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(used_by, Style { margin, ..flow() });
        let bar = Bar::plant(scene, summary);
        let rows = [HARD_DRIVE, PACKAGE].map(|icon| Row::plant(cx, group.node, icon));
        let media = Row::plant(cx, group.node, IMAGES);
        let ([Some(files), Some(mods)], Some(media)) = (rows, media) else {
            return Body::None;
        };
        let shown = Shown {
            header,
            rescan,
            group,
            total,
            used_by,
            free: None,
            head_row,
            bar,
            files,
            unknown: None,
            mods,
            shaders: None,
            media,
        };
        Body::Shown(Box::new(shown))
    }
}

impl Shown {
    // Fills the section from the scan: rows, total, used by line, free space, bar and legend.
    fn dress(&mut self, cx: &mut Cx<'_>, name: &str, shown: Option<&Storage>, scanning: bool, job: bool, tone: Color) {
        let totals = Totals::of(shown);
        let unknown = unknown_files(shown);
        match (unknown, self.unknown.is_some()) {
            (Some(_), false) => {
                self.unknown = Row::plant(cx, self.group.node, FOLDER_SEARCH);
                if let (Some(row), Some(scene)) = (self.unknown.as_ref(), cx.scene()) {
                    scene.reorder(row.node, 2);
                }
            }
            (None, true) => {
                if let Some(row) = self.unknown.take() {
                    row.remove(cx);
                }
            }
            _ => {}
        }
        let has_shaders = shown.is_some_and(|shown| shown.shaders.is_some());
        match (has_shaders, self.shaders.is_some()) {
            (true, false) => {
                self.shaders = Row::plant(cx, self.group.node, ZAP);
                if let (Some(row), Some(scene)) = (self.shaders.as_ref(), cx.scene()) {
                    scene.reorder(row.node, 3 + usize::from(self.unknown.is_some()));
                }
            }
            (false, true) => {
                if let Some(row) = self.shaders.take() {
                    row.remove(cx);
                }
            }
            _ => {}
        }
        let gap = " ".to_string();
        let path = shown.map(|shown| shown.game_path.clone()).filter(|path| !path.is_empty()).unwrap_or(gap);
        let size = |bytes: f64| shown.map(|_| fmt_bytes(bytes));
        self.files.set(
            cx,
            StorageRowLook {
                title: part_label(Part::Game),
                description: path,
                mono: true,
                size: Some(size(totals.game).unwrap_or_default()),
                button: open_label(),
            },
        );
        if let (Some(row), Some(unknown)) = (self.unknown.as_mut(), unknown) {
            row.set(cx, unknown_look(unknown));
        }
        let mods_size = shown.and_then(|shown| shown.mods.as_ref()).map(|_| fmt_bytes(totals.mods));
        let mods_look = StorageRowLook {
            title: part_label(Part::Mods),
            description: mods_text(shown, name),
            mono: false,
            size: Some(mods_size.unwrap_or_default()),
            button: manage(!shown.is_some_and(|shown| shown.mods.is_some())),
        };
        self.mods.set(cx, mods_look);
        if let Some(row) = self.shaders.as_mut() {
            let look = StorageRowLook {
                title: part_label(Part::Shaders),
                description: shaders_text(shown, &totals),
                mono: false,
                size: Some(fmt_bytes(totals.shaders)),
                button: manage(false),
            };
            row.set(cx, look);
        }
        let media_look = StorageRowLook {
            title: part_label(Part::Media),
            description: media_text(shown),
            mono: false,
            size: Some(size(totals.media).unwrap_or_default()),
            button: open_label(),
        };
        self.media.set(cx, media_look);
        let now = cx.now;
        let Some(scene) = cx.scene() else {
            return;
        };
        self.rescan.dress(scene, scanning, scanning || job);
        let figure = shown.map_or_else(|| " ".to_string(), |_| fmt_bytes(totals.total));
        let mut big = label(&figure, super::display(26.0, 600), white(1.0));
        (big.line_height, big.tracking_em, big.tabular) = (LineHeight::Times(1.1), -0.01, true);
        scene.set_content(self.total, Content::Text(big));
        let drive = shown.map(|shown| shown.drive.as_str()).filter(|drive| !drive.is_empty());
        let used_by = match drive {
            Some(drive) => tv(
                "settings.storage.usedByOn",
                &[("game", Arg::Text(name.to_string())), ("drive", Arg::Text(drive.to_string()))],
            ),
            None => tv("settings.storage.usedBy", &named(name)),
        };
        let mut line = label(&used_by, super::sans(12.5, 400), white(0.55));
        line.line_height = super::LEADING_SNUG;
        scene.set_content(self.used_by, Content::Text(line));
        let free = shown.and_then(|shown| shown.free.zip(shown.total));
        match (free, self.free) {
            (Some((free, total)), at) => {
                let node = at.unwrap_or_else(|| scene.add(self.head_row, plain_text()));
                let vars = [("free", Arg::Text(fmt_bytes(free))), ("total", Arg::Text(fmt_bytes(total)))];
                let mut text = label(&tv("settings.storage.freeOf", &vars), super::sans(12.5, 400), white(0.7));
                (text.line_height, text.tabular) = (super::LEADING_SNUG, true);
                scene.set_content(node, Content::Text(text));
                scene.set_style(node, flow());
                self.free = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.free = None;
            }
            (None, None) => {}
        }
        let tones = [tone, MODS_TONE, SHADERS_TONE, MEDIA_TONE];
        let mut keys: Vec<(Color, String, bool)> = PARTS
            .iter()
            .zip(tones)
            .filter(|(part, _)| **part != Part::Shaders || has_shaders)
            .map(|(part, tone)| (tone, part_label(*part), false))
            .collect();
        if totals.disk_known {
            keys.push((OTHER_TONE, t("settings.storage.other"), false));
            keys.push((FREE_TONE, t("settings.storage.free"), true));
        }
        let left = shown.and_then(|shown| shown.free).unwrap_or(0.0);
        let words = breakdown(&totals, left);
        let was = self.bar.since.is_some();
        self.bar.dress(scene, (tones, &totals), keys, words, now);
        scene.set(self.bar.used, Property::Opacity, if shown.is_some() { 1.0 } else { 0.0 });
        let moving = self.bar.since.is_some();
        if moving != was {
            cx.frames(moving);
        }
    }
}

// ------------ Launcher Tab ------------
// The Launcher tab in Settings: the launcher's banner with its update status, the update rows, the credits and the
// troubleshooting rows.

const CREDITS_NARROW: f32 = 760.0;

// ------------ Update Status ------------
// Up to date (or checks turned off), an update or a rollback downloaded and ready, or the last attempt failed; with
// the line under the version and the buttons the banner offers for each.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Off,
    Available,
    Rollback,
    Error,
}

// Returns the update status the tab shows: an error, a rollback, an update, up to date or checks off.
pub fn view_status(store: &LauncherUpdateStore, checks_on: bool) -> Status {
    if store.status == UpdatePhase::Error {
        return Status::Error;
    }
    match (&store.offer, checks_on) {
        (Some(offer), _) if offer.is_downgrade => Status::Rollback,
        (Some(_), _) => Status::Available,
        (None, true) => Status::Idle,
        (None, false) => Status::Off,
    }
}

// Returns the icon, words and tone of the line under the version for the status.
pub fn status_line(status: Status, version: &str) -> (&'static [&'static str], String, Color) {
    let v = || [("version", Arg::Text(version.to_string()))];
    match status {
        Status::Idle => (SHIELD_CHECK, t("launcherUpdate.upToDate"), white(0.7)),
        Status::Off => (REFRESH_CW, t("launcherUpdate.checksOff"), white(0.7)),
        Status::Available => (DOWNLOAD, tv("launcherUpdate.available", &v()), white(1.0)),
        Status::Rollback => (HISTORY, tv("launcherUpdate.rollback", &v()), white(0.7)),
        Status::Error => (ALERT_TRIANGLE, t("launcherUpdate.failed"), RED_300),
    }
}

// Returns the main button for the status: restart, roll back, try again or check now.
fn action_props(status: Status, store: &LauncherUpdateStore) -> ButtonProps {
    let (label, icon, disabled) = match status {
        Status::Available => (t("launcherUpdate.restartNow"), ROTATE_CCW, store.installing),
        Status::Rollback => (t("launcherUpdate.rollBack"), HISTORY, store.installing),
        Status::Error => (t("launcherUpdate.tryAgain"), ROTATE_CCW, store.checking || store.installing),
        Status::Idle | Status::Off if store.checking => (t("common.checking"), REFRESH_CW, true),
        Status::Idle | Status::Off => (t("launcherUpdate.checkNow"), REFRESH_CW, false),
    };
    let icon = Some(Icon { shape: icon, size: 15.0, spin: false });
    ButtonProps { label, size: Size::Sm, icon, disabled, ..ButtonProps::default() }
}

// Returns the What's new button when an update or rollback has a release page, else nothing.
fn notes_props(status: Status, store: &LauncherUpdateStore) -> Option<ButtonProps> {
    let page = store.offer.as_ref().map(|offer| offer.info.url.as_str()).filter(|url| !url.is_empty());
    (matches!(status, Status::Available | Status::Rollback) && page.is_some()).then(|| ButtonProps {
        label: t("launcherUpdate.whatsNew"),
        size: Size::Sm,
        icon: Some(Icon { shape: EXTERNAL_LINK, size: 15.0, spin: false }),
        ..ButtonProps::default()
    })
}

// ------------ The Tab ------------

pub struct LauncherTab {
    hero: AboutHero,
    updates: Groups,
    credits: Option<AboutCredits>,
    rest: Groups,
    line: NodeId,
    icon: Option<(Status, NodeId)>,
    text: NodeId,
    error: NodeId,
    action: Option<(Status, ActionButton)>,
    notes: Option<ActionButton>,
}

impl LauncherTab {
    // Returns the store changes the Launcher tab redraws for.
    pub fn reads() -> Changed {
        Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::UI | Changed::LANGUAGE
    }

    // Plants the banner, update rows, credits and remaining rows into the column.
    pub fn plant(cx: &mut Cx, column: NodeId, settings: &'static [Setting], width: f32) -> Option<LauncherTab> {
        store::hydrate_update(cx, |_, _| {});
        let hero = AboutHero::plant(cx, column)?;
        let scene = cx.scene()?;
        let line = scene.add(hero.status, Content::Group);
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { align: Align::Center, gap: (7.0, 0.0), margin, ..flow() });
        let text = scene.add(line, plain_text());
        scene.set_style(text, flow());
        let error = scene.add(hero.status, plain_text());
        let updates = Groups::plant(cx, column, settings, |name| name == Some(UPDATES_GROUP), None);
        let credits = AboutCredits::plant(cx, column, width <= CREDITS_NARROW);
        let rest = Groups::plant(cx, column, settings, |name| name != Some(UPDATES_GROUP), None);
        let mut tab =
            LauncherTab { hero, updates, credits, rest, line, icon: None, text, error, action: None, notes: None };
        tab.dress(cx);
        Some(tab)
    }

    // Redraws the banner, update status, credits and rows for what the turn changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Self::reads()) {
            self.hero.update(cx);
            self.dress(cx);
        }
        if let (true, Some(credits)) = (changed.meets(AboutCredits::reads()), self.credits.as_mut()) {
            credits.update(cx);
        }
        self.updates.update(cx, changed);
        self.rest.update(cx, changed);
    }

    // Switches the credits to their narrow layout when the width drops to 760 px or less.
    pub fn fit(&mut self, cx: &mut Cx, width: f32) {
        if let Some(credits) = self.credits.as_mut() {
            credits.fit(cx, width <= CREDITS_NARROW);
        }
    }

    // Runs the update button or opens the release notes, else hands the event to the banner, rows and credits.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        if let Some((status, button)) = self.action.as_mut() {
            if button.event(cx, event).is_some() {
                match status {
                    Status::Available | Status::Rollback => restart_for_update(cx),
                    Status::Error => store::retry(cx),
                    Status::Idle | Status::Off => store::check_now(cx),
                }
                return true;
            }
        }
        if self.notes.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            let page = cx.stores.launcher_update.offer.as_ref().map(|offer| offer.info.url.clone());
            if let Some(page) = page.filter(|page| !page.is_empty()) {
                open_external(cx, &page);
            }
            return true;
        }
        took |= self.hero.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.updates.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.credits.as_mut().is_some_and(|credits| credits.event(cx, event));
        if took && !all {
            return true;
        }
        took | self.rest.event(cx, event)
    }

    // Removes the tab's buttons, rows and banner from the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some((_, button)) = self.action {
            button.remove(cx);
        }
        if let Some(button) = self.notes {
            button.remove(cx);
        }
        self.updates.remove(cx);
        self.rest.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.hero.node);
        }
    }

    // Writes the status line, error text and buttons for the current update state.
    fn dress(&mut self, cx: &mut Cx) {
        let checks_on = cx.stores.settings.value("checkForUpdates") != "false";
        let store = &cx.stores.launcher_update;
        let status = view_status(store, checks_on);
        let version = store.offer.as_ref().map(|offer| offer.info.version.clone()).unwrap_or_default();
        let (shape, words, tone) = status_line(status, &version);
        let failure = (status == Status::Error).then(|| store.error.clone()).filter(|error| !error.is_empty());
        let wanted = action_props(status, store);
        let notes = notes_props(status, store);
        match self.action.as_mut() {
            Some((shown, button)) if *shown == status => button.set(cx, wanted),
            _ => {
                if let Some((_, button)) = self.action.take() {
                    button.remove(cx);
                }
                let button = ActionButton::plant(cx, self.hero.actions, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.action = Some((status, button));
            }
        }
        match (notes, self.notes.as_mut()) {
            (Some(props), Some(button)) => button.set(cx, props),
            (Some(props), None) => {
                let button = ActionButton::plant(cx, self.hero.actions, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 1);
                }
                self.notes = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.notes.take() {
                    button.remove(cx);
                }
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if self.icon.is_none_or(|(shown, _)| shown != status) {
            if let Some((_, old)) = self.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.line, Icon { shape, size: 14.0, spin: false }, tone);
            scene.reorder(icon, 0);
            self.icon = Some((status, icon));
        }
        let mut look = label(&words, super::sans(12.5, 400), tone);
        look.line_height = super::LEADING_SNUG;
        scene.set_content(self.text, Content::Text(look));
        let mut error = label(failure.as_deref().unwrap_or_default(), super::sans(12.0, 400), RED_300);
        error.wrap = Some(100_000.0);
        scene.set_content(self.error, Content::Text(error));
        let display = if failure.is_some() { Display::Flex } else { Display::None };
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.error, Style { display, margin, direction: Direction::Column, ..flow() });
    }
}

// ------------ About Credits ------------
// The top of the Launcher tab: the launcher's name, version, update line and links, then who made Peebify, XXMI and
// SCSKiller, each with a GitHub avatar and a Profile button.

pub const BRAND: &str = "Peebify Launcher";
const CARD_RADIUS: f32 = 11.0;
const PRESS: f32 = 0.97;
const ASIDE_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

struct Person {
    name: &'static str,
    github: &'static str,
    avatar: &'static str,
}

const DEVELOPER: Person = Person { name: "Acheuy", github: "Cheu3172", avatar: "/icons/credits/acheuy.webp" };
const CONTRIBUTORS: [Person; 2] = [
    Person { name: "Blackwolf", github: "blackwolf660", avatar: "/icons/credits/blackwolf.webp" },
    Person { name: "mrflashstudio", github: "mrflashstudio", avatar: "/icons/credits/mrflashstudio.webp" },
];
const XXMI_MAKERS: [Person; 2] = [
    Person { name: "SpectrumQT", github: "SpectrumQT", avatar: "/icons/credits/spectrumqt.webp" },
    Person { name: "leotorrez", github: "leotorrez", avatar: "/icons/credits/leotorrez.webp" },
];
const SCSKILLER_MAKERS: [Person; 1] =
    [Person { name: "BlueHeisenberg", github: "BlueHeisenberg", avatar: "/icons/credits/blueheisenberg.webp" }];

// ------------ Warming ------------
// The banner art, the launcher's icon and every avatar, decoded ahead at the sizes the tab draws them.
// Settings warms them each time it opens, so newer pages' pictures never push them out of the cache first.

// Decodes the tab's banner art, app icon and every maker's avatar ahead at their drawn sizes.
pub fn warm(cx: &mut Cx<'_>) {
    if let Some(source) = assets::source("/icons/about-banner.avif") {
        let art = banner_art(cx);
        warm_picture(cx, source, art);
    }
    if let Some(source) = assets::source("/icons/app.png") {
        warm_picture(cx, source, (60.0, 60.0));
    }
    let people = [DEVELOPER].into_iter().chain(CONTRIBUTORS).chain(XXMI_MAKERS).chain(SCSKILLER_MAKERS);
    for source in people.filter_map(|person| assets::source(person.avatar)) {
        warm_picture(cx, source, (48.0, 48.0));
    }
}

// Returns a brand mark icon filled solid in the given color.
fn mark(shape: &'static [&'static str], color: Color) -> Content {
    let fill = Some(Fill::Solid(color));
    Content::Path(PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill,
        round: false,
        fixed_stroke: false,
    })
}

// Gives a node a fixed square size that never shrinks.
fn sized(scene: &mut Scene, node: NodeId, side: f32) {
    scene.set_style(node, Style { size: (Dim::Px(side), Dim::Px(side)), shrink: 0.0, ..flow() });
}

// Returns the name's first letter in upper case, or an empty string for an empty name.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

// Builds a shadow cast outside a box.
const fn drop(dx: f32, dy: f32, blur: f32, spread: f32, color: Color) -> Shadow {
    Shadow { dx, dy, blur, spread, color, inset: false }
}

const LIFT: Shadow = drop(0.0, 8.0, 20.0, -8.0, black(0.7));

// Adds a thin ring over the parent's edge that lets clicks pass through.
pub fn halo(scene: &mut Scene, parent: NodeId, radius: f32, color: Color) -> NodeId {
    let shadows = vec![drop(0.0, 0.0, 0.0, 1.0, color)];
    let look = BoxLook { radius: Corners::all(radius), shadows, ..BoxLook::default() };
    let node = scene.add(parent, Content::Box(look));
    let filled = Edges::all(Dim::Px(0.0));
    scene.set_style(node, Style { position: Position::Absolute, inset: filled, ..Style::default() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// ------------ Link Buttons ------------
// The accent buttons of the banner: Discord with its mark, the website with a globe. They press in, and on hover a
// black veil over the whole button dims the gradient, the mark and the label together, as `brightness-95` does.

const DIM: Color = black(0.05);

struct LinkButton {
    node: NodeId,
    text: NodeId,
    veil: NodeId,
    url: &'static str,
    key: &'static str,
}

impl LinkButton {
    // Adds an accent banner button with its icon, label and hidden hover veil.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        icon: Content,
        side: f32,
        key: &'static str,
        url: &'static str,
    ) -> LinkButton {
        let rest = BoxLook { fill: super::accent_grad(), radius: Corners::all(RADIUS_UI), ..BoxLook::default() };
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 14.0 };
        let style =
            Style { align: Align::Center, gap: (8.0, 0.0), padding, size: (Dim::Auto, Dim::Px(34.0)), ..flow() };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, rest.clone(), Some(PRESS)));
        let glyph_node = scene.add(node, icon);
        sized(scene, glyph_node, side);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let veil = scene.add(node, Content::Box(plate(DIM, None, RADIUS_UI)));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(veil, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(veil, Input { hit: Hit::None, ..Input::default() });
        scene.set(veil, Property::Opacity, 0.0);
        let button = LinkButton { node, text, veil, url, key };
        button.dress(scene);
        button
    }

    // Fades the button's dimming veil in on hover and out when the pointer leaves.
    fn hover(&self, scene: &mut Scene, on: bool) {
        scene.animate(self.veil, &[(Property::Opacity, if on { 1.0 } else { 0.0 })], assets::css(HOVER_MS));
    }

    // Sets the button's label and accessible name in the current language.
    fn dress(&self, scene: &mut Scene) {
        let words = t(self.key);
        scene.set_content(self.text, Content::Text(label(&words, super::sans(13.0, 500), ON_ACCENT)));
        scene.set_access(self.node, Access::new(Role::Button, &words));
    }
}

// ------------ Hero ------------
// The launcher's banner, built like the Games tab's: the art mirrored on the right behind the mask, the app icon, the
// name and version, a slot for the update line, and a row whose first slot is the update action.

pub struct AboutHero {
    pub node: NodeId,
    pub status: NodeId,
    pub actions: NodeId,
    version: NodeId,
    links: [LinkButton; 2],
}

impl AboutHero {
    // Builds the launcher's banner with its art, icon, name, version slot, update slot and link buttons.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<AboutHero> {
        let scene = cx.scene()?;
        let node = scene.add(parent, banner_look());
        let style = Style {
            wrap: true,
            align: Align::End,
            justify: Align::Between,
            gap: (28.0, 12.0),
            padding: Edges::all(23.0),
            min: (Dim::Auto, Dim::Px(176.0)),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_clip(node, Clip::Rounded(Corners::all(CARD_RADIUS)));
        scene.set_access(node, Access::new(Role::Region, BRAND));
        let art = scene.add(node, Content::Group);
        let inset = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Px(1.0), left: Dim::Auto };
        let size = (Dim::Pct(62.0), Dim::Auto);
        scene.set_style(art, Style { position: Position::Absolute, inset, size, ..Style::default() });
        scene.set_input(art, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(art, Clip::Mask(art_mask()));
        if let Some(source) = assets::source("/icons/about-banner.avif") {
            let look = ImageLook { mirror: true, at: (0.4, 0.62), ..ImageLook::of(source) };
            let picture = scene.add(art, Content::Image(look));
            let filled = Edges::all(Dim::Px(0.0));
            scene.set_style(picture, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        }
        let shade = scene.add(node, banner_shade());
        scene.set_style(
            shade,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(1.0)), ..Style::default() },
        );
        scene.set_input(shade, Input { hit: Hit::None, ..Input::default() });
        let left = scene.add(node, Content::Group);
        scene.set_style(
            left,
            Style { align: Align::Center, gap: (18.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let look = BoxLook { shadows: vec![LIFT], ..plate(black(0.3), None, 16.0) };
        let frame = scene.add(left, Content::Box(look));
        scene.set_style(
            frame,
            Style { size: (Dim::Px(72.0), Dim::Px(72.0)), padding: Edges::all(6.0), shrink: 0.0, ..flow() },
        );
        halo(scene, frame, 16.0, white(0.12));
        if let Some(source) = assets::source("/icons/app.png") {
            let picture = scene.add(frame, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(picture, Style { grow: 1.0, ..flow() });
        }
        let words = scene.add(left, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let mut title = label(BRAND, super::display(28.0, 600), white(1.0));
        (title.line_height, title.tracking_em) = (peebify_ui::text::LineHeight::Times(1.15), -0.01);
        let name = scene.add(words, Content::Text(title));
        scene.set_style(name, flow());
        let version = scene.add(words, plain_text());
        let status = scene.add(words, Content::Group);
        scene.set_style(status, Style { direction: Direction::Column, ..flow() });
        let actions = scene.add(node, Content::Group);
        scene.set_style(actions, Style { wrap: true, gap: (10.0, 10.0), ..flow() });
        let discord = LinkButton::plant(
            scene,
            actions,
            mark(BRAND_DISCORD, ON_ACCENT),
            16.0,
            "settings.about.discord",
            PEEBIFY_DISCORD_URL,
        );
        let globe = Content::Path(glyph(GLOBE, ON_ACCENT));
        let website = LinkButton::plant(scene, actions, globe, 15.0, "settings.about.website", PEEBIFY_SITE_URL);
        let mut hero = AboutHero { node, status, actions, version, links: [discord, website] };
        hero.update(cx);
        Some(hero)
    }

    // Shows the current version line, hidden while the version is unknown, and relabels the links.
    pub fn update(&mut self, cx: &mut Cx) {
        let version = cx.stores.ui.app_version.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut line = label(
            &tv("settings.about.version", &[("version", Arg::Text(version.clone()))]),
            super::sans(13.0, 400),
            white(0.7),
        );
        (line.line_height, line.tabular) = (peebify_ui::text::LineHeight::Times(18.0 / 13.0), true);
        scene.set_content(self.version, Content::Text(line));
        let display = if version.is_empty() { Display::None } else { Display::Flex };
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.version, Style { display, margin, ..flow() });
        for link in &self.links {
            link.dress(scene);
        }
    }

    // Dims a link button on hover and opens its website when one is pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if let (Some(link), Some(scene)) = (self.links.iter().find(|link| link.node == *node), cx.scene()) {
                link.hover(scene, *on);
            }
        }
        let Some(url) = self.links.iter().find(|link| activated(cx, link.node, event)).map(|link| link.url) else {
            return false;
        };
        open_external(cx, url);
        true
    }
}

// ------------ Person Cards ------------
// A maker's avatar (or initial when it will not load), name and Profile button. The card lifts a pixel and brightens
// on hover, and its button brightens with it.

// Returns the Profile button's rest and hover looks, brighter while its card is hovered.
fn profile_looks(card_hovered: bool) -> (BoxLook, BoxLook) {
    let rest = if card_hovered {
        plate(white(0.09), Some((white(0.25), false)), RADIUS_UI)
    } else {
        plate(white(0.05), Some((white(0.15), false)), RADIUS_UI)
    };
    (rest, plate(white(0.12), Some((white(0.3), false)), RADIUS_UI))
}

struct PersonCard {
    node: NodeId,
    avatar: NodeId,
    ring: Option<NodeId>,
    face: NodeId,
    picture: Option<NodeId>,
    button: NodeId,
    text: NodeId,
    person: &'static Person,
}

impl PersonCard {
    // Adds a maker's card with avatar, name and Profile button, using the initial when there is no avatar.
    fn plant(scene: &mut Scene, parent: NodeId, person: &'static Person) -> PersonCard {
        let rest = plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS);
        let hover = plate(white(0.08), Some((white(0.18), false)), CARD_RADIUS);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let padding = Edges { top: 17.0, right: 19.0, bottom: 17.0, left: 19.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (14.0, 0.0), padding, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_states(node, lit(&rest, hover, None));
        let look = BoxLook { radius: Corners::all(24.0), shadows: vec![LIFT], ..BoxLook::default() };
        let avatar = scene.add(node, Content::Box(look));
        let middle = Align::Center;
        scene.set_style(avatar, Style { size: (Dim::Px(48.0), Dim::Px(48.0)), shrink: 0.0, ..flow() });
        let ring = Some(halo(scene, avatar, 24.0, white(0.14)));
        let face = scene.add(avatar, Content::Group);
        let full = (Dim::Pct(100.0), Dim::Pct(100.0));
        scene.set_style(face, Style { size: full, align: middle, justify: middle, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(24.0)));
        let picture = assets::source(person.avatar).map(|source| {
            let look = ImageLook { radius: Corners::all(24.0), ..ImageLook::of(source) };
            let picture = scene.add(face, Content::Image(look));
            scene.set_style(picture, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
            picture
        });
        let mut name = label(person.name, super::sans(14.5, 600), white(1.0));
        name.trim = Trim::Ellipsis;
        let named = scene.add(node, Content::Text(name));
        scene.set_style(named, Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let (rest, hover) = profile_looks(false);
        let button = scene.add(node, Content::Box(rest.clone()));
        let padding = Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 11.0 };
        scene.set_style(
            button,
            Style {
                align: Align::Center,
                gap: (7.0, 0.0),
                padding,
                size: (Dim::Auto, Dim::Px(30.0)),
                shrink: 0.0,
                ..flow()
            },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        scene.set_states(button, lit(&rest, hover, Some(PRESS)));
        let github = scene.add(button, mark(BRAND_GITHUB, white(1.0)));
        sized(scene, github, 14.0);
        let text = scene.add(button, plain_text());
        scene.set_style(text, flow());
        let mut card = PersonCard { node, avatar, ring, face, picture, button, text, person };
        if card.picture.is_none() {
            card.fall_back(scene);
        }
        card.dress(scene);
        card
    }

    // Swaps the avatar picture and ring for the maker's initial on a plain disc.
    fn fall_back(&mut self, scene: &mut Scene) {
        if let Some(picture) = self.picture.take() {
            scene.remove(picture);
        }
        if let Some(ring) = self.ring.take() {
            scene.remove(ring);
        }
        let letter = scene.add(
            self.face,
            Content::Text(label(&initial(self.person.name), super::sans(48.0 * 0.38, 600), white(0.7))),
        );
        scene.set_style(letter, flow());
        scene.set_content(self.avatar, Content::Box(plate(white(0.08), None, 24.0)));
    }

    // Sets the Profile button's label and its accessible name naming the maker.
    fn dress(&self, scene: &mut Scene) {
        scene.set_content(
            self.text,
            Content::Text(label(&t("settings.about.profile"), super::sans(12.5, 500), white(1.0))),
        );
        let name = tv("settings.about.profileOf", &[("name", Arg::Text(self.person.name.to_string()))]);
        scene.set_access(self.button, Access::new(Role::Button, &name));
    }

    // Lifts the card on hover, falls back to the initial when the avatar fails, and opens the GitHub profile.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                if let Some(scene) = cx.scene() {
                    scene.animate(
                        self.node,
                        &[(Property::OffsetY, if *on { -1.0 } else { 0.0 })],
                        assets::css(HOVER_MS),
                    );
                    let (rest, hover) = profile_looks(*on);
                    scene.set_content(self.button, Content::Box(rest.clone()));
                    scene.set_states(self.button, lit(&rest, hover, Some(PRESS)));
                }
                true
            }
            Event::Image { node, ok: false } if self.picture == Some(*node) => {
                if let Some(scene) = cx.scene() {
                    self.fall_back(scene);
                }
                true
            }
            _ if activated(cx, self.button, event) => {
                open_external(cx, &format!("https://github.com/{}", self.person.github));
                true
            }
            _ => false,
        }
    }
}

// ------------ Credits ------------
// Developer, contributors, then the makers of XXMI and of SCSKiller, each with its link and a line about it; the
// pairs sit side by side and stack below 760 px.

pub struct AboutCredits {
    headings: Vec<(NodeId, &'static str)>,
    cards: Vec<PersonCard>,
    grids: Vec<NodeId>,
    projects: Vec<Project>,
}

struct Credit {
    heading: &'static str,
    link: &'static str,
    description: &'static str,
    url: &'static str,
    makers: &'static [Person],
}

const XXMI: Credit = Credit {
    heading: "settings.about.xxmiMakers",
    link: "settings.about.xxmiLink",
    description: "settings.about.xxmiDescription",
    url: XXMI_URL,
    makers: &XXMI_MAKERS,
};

const SCSKILLER: Credit = Credit {
    heading: "settings.about.scsKillerMaker",
    link: "settings.about.scsKillerLink",
    description: "settings.about.scsKillerDescription",
    url: SCSKILLER_URL,
    makers: &SCSKILLER_MAKERS,
};

struct Project {
    credit: &'static Credit,
    aside: NodeId,
    aside_text: NodeId,
    about: NodeId,
}

// Adds a credits section with its heading row and returns the section, heading row and title nodes.
fn section(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId, NodeId) {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    let head = scene.add(node, Content::Group);
    let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
    let style = Style {
        wrap: true,
        align: Align::Baseline,
        justify: Align::Between,
        gap: (16.0, 4.0),
        margin,
        padding,
        ..flow()
    };
    scene.set_style(head, style);
    let title = scene.add(head, plain_text());
    scene.set_style(title, flow());
    (node, head, title)
}

// Adds a grid of maker cards, one column when narrow and two otherwise.
fn grid(scene: &mut Scene, parent: NodeId, narrow: bool) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, grid_style(narrow));
    node
}

// Returns the card grid's style, one column when narrow and two otherwise.
fn grid_style(narrow: bool) -> Style {
    let columns = Columns::Count(if narrow { 1 } else { 2 });
    Style { display: peebify_ui::look::Display::Grid, columns, gap: (12.0, 12.0), ..flow() }
}

impl AboutCredits {
    // Tells the page the credits only need redrawing when the language changes.
    pub fn reads() -> Changed {
        Changed::LANGUAGE
    }

    // Builds the developer, contributors, XXMI and SCSKiller sections with their cards and project links.
    pub fn plant(cx: &mut Cx, parent: NodeId, narrow: bool) -> Option<AboutCredits> {
        let scene = cx.scene()?;
        let mut headings = Vec::new();
        let mut cards = Vec::new();
        let (developer, _, title) = section(scene, parent);
        headings.push((title, "settings.about.developer"));
        cards.push(PersonCard::plant(scene, developer, &DEVELOPER));
        let (contributors, _, title) = section(scene, parent);
        headings.push((title, "settings.about.contributors"));
        let first = grid(scene, contributors, narrow);
        cards.extend(CONTRIBUTORS.iter().map(|person| PersonCard::plant(scene, first, person)));
        let mut grids = vec![first];
        let mut projects = Vec::new();
        for credit in [&XXMI, &SCSKILLER] {
            let (makers, head, title) = section(scene, parent);
            headings.push((title, credit.heading));
            let aside = scene.add(head, Content::Group);
            scene.set_style(aside, Style { align: Align::Center, gap: (5.0, 0.0), ..flow() });
            scene.set_input(aside, pressable(Focus::Stop, false));
            let aside_text = scene.add(aside, plain_text());
            scene.set_style(aside_text, flow());
            plant_icon(scene, aside, Icon { shape: ARROW_UP_RIGHT, size: 12.0, spin: false }, white(1.0));
            ink_to(scene, aside, ASIDE_INK, false);
            let about = scene.add(makers, plain_text());
            let margin = Edges { bottom: Dim::Px(12.0), left: Dim::Px(4.0), right: Dim::Px(4.0), top: Dim::Px(0.0) };
            scene.set_style(about, Style { margin, ..flow() });
            let people = grid(scene, makers, narrow);
            cards.extend(credit.makers.iter().map(|person| PersonCard::plant(scene, people, person)));
            grids.push(people);
            projects.push(Project { credit, aside, aside_text, about });
        }
        let credits = AboutCredits { headings, cards, grids, projects };
        credits.dress(scene);
        Some(credits)
    }

    // Redraws every heading, project line and card in the current language.
    pub fn update(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            self.dress(scene);
        }
    }

    // Switches every card grid between one and two columns for the page width.
    pub fn fit(&mut self, cx: &mut Cx, narrow: bool) {
        if let Some(scene) = cx.scene() {
            for grid in &self.grids {
                scene.set_style(*grid, grid_style(narrow));
            }
        }
    }

    // Handles hover and clicks on the project links and the maker cards, opening the matching website.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        for project in &self.projects {
            if matches!(event, Event::Hover { node, .. } if *node == project.aside) {
                let on = matches!(event, Event::Hover { on: true, .. });
                if let Some(scene) = cx.scene() {
                    ink_to(scene, project.aside, ASIDE_INK, on);
                }
                return true;
            }
            if activated(cx, project.aside, event) {
                open_external(cx, project.credit.url);
                return true;
            }
        }
        self.cards.iter_mut().any(|card| card.event(cx, event))
    }

    // Sets every heading, project link, project description and card label in the current language.
    fn dress(&self, scene: &mut Scene) {
        for (node, key) in &self.headings {
            let mut look = label(&t(key), super::sans(12.0, 600), white(0.55));
            (look.upper, look.tracking_em) = (true, 0.07);
            scene.set_content(*node, Content::Text(look));
        }
        for project in &self.projects {
            let link = t(project.credit.link);
            scene.set_content(project.aside_text, Content::Text(label(&link, super::sans(12.5, 500), white(1.0))));
            scene.set_access(project.aside, Access::new(Role::Link, &link));
            let mut about = label(&t(project.credit.description), super::sans(12.0, 400), white(0.55));
            (about.wrap, about.line_height) = (Some(100_000.0), super::LEADING_SNUG);
            scene.set_content(project.about, Content::Text(about));
        }
        for card in &self.cards {
            card.dress(scene);
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use peebify_ui::image::Source;

    use crate::views::data::ResourceQuality;
    use crate::views::ipc::{MediaType, PendingInstall, QualitySize, UpdateInfo};
    use crate::views::store::{LibraryPreview, Offer};

    use super::*;

    // ------------ Game Banner Tests ------------
    // The art skips failed pictures and videos, the icon falls back past a failed one, and the animation plays. The
    // animation is the wallpaper's video only while animated wallpapers are on, and plays only while seen.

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

    // ------------ Game Maintenance Tests ------------
    // The auto-update summary, the config written back into the remembered answer, what blocks a move, which tags a
    // pack change saves, the region card, and the repair row's buttons.

    fn prefs(auto: bool, startup: bool, schedule: UpdateSchedule) -> GameUpdatePrefs {
        GameUpdatePrefs { auto_update: auto, auto_update_on_startup: startup, auto_update_schedule: schedule }
    }

    #[test]
    fn the_summary_says_what_auto_update_does() {
        assert_eq!(auto_update_summary(false, true, None), t("maintenance.autoUpdateSummary.installFirst"));
        assert_eq!(auto_update_summary(true, false, None), t("maintenance.autoUpdateSummary.ownLauncher"));
        assert_eq!(auto_update_summary(true, true, None), "\u{a0}");
        let off = prefs(false, true, UpdateSchedule::Daily);
        assert_eq!(auto_update_summary(true, true, Some(&off)), t("maintenance.autoUpdateSummary.off"));
        let both = prefs(true, true, UpdateSchedule::Weekly);
        let said = auto_update_summary(true, true, Some(&both));
        assert_eq!(
            said,
            format!(
                "{} · {}",
                t("maintenance.autoUpdateSummary.checksOnStartup"),
                t("maintenance.autoUpdateSummary.weeklyCheck")
            )
        );
        let bare = prefs(true, false, UpdateSchedule::Off);
        assert_eq!(auto_update_summary(true, true, Some(&bare)), t("maintenance.autoUpdateSummary.on"));
    }

    #[test]
    fn a_changed_config_reads_back_the_same() {
        let config = GameConfig {
            prefs: prefs(true, false, UpdateSchedule::Weekly),
            launch_args: "-dx11".into(),
            custom_launcher: "C:/Tools/start.exe".into(),
            custom_launcher_args: "--direct-launch".into(),
            launch_via_steam: false,
            before_launch: "echo %game_exe%".into(),
            resolution: "1920x1080".into(),
            borderless: true,
            ..GameConfig::default()
        };
        let raw = config_value(GameId::Wuwa, &config);
        let values = raw["values"].as_object().cloned().unwrap_or_default();
        assert_eq!(game_config(GameId::Wuwa, &values), config);
    }

    #[test]
    fn a_pack_change_saves_every_tag_as_none_and_otherwise_the_chosen_ones() {
        let pack = |tag: &str, selected: bool| ContentPack { tag: tag.into(), selected, ..ContentPack::default() };
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", true)]), None);
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", false)]), Some(vec!["en".to_string()]));
        assert_eq!(pack_summary(&[pack("en", false)]), t("settings.voicePacks.noneSelected"));
        assert_eq!(pack_value(&pack("ko", true))["selected"], json!(true));
        assert!(path_problem(Some(&InstallPathHealth {
            missing: true,
            message: "Gone".into(),
            ..InstallPathHealth::default()
        }))
        .is_some());
        assert!(path_problem(Some(&InstallPathHealth::default())).is_none());
    }

    #[test]
    fn the_region_card_shows_for_a_game_with_a_ready_region_and_waits_while_busy() {
        let mut stores = Stores::default();
        stores.library.ready_regions = vec![GameId::GenshinCn];
        let shown = |id: GameId, blocker: Option<String>| GameActions {
            id,
            game: crate::views::data::game(id),
            managed: true,
            installed: false,
            partial: false,
            running: false,
            job_active: blocker.is_some(),
            steam: None,
            steam_copy: false,
            uninstall_blocker: blocker,
        };
        assert!(region_card(&stores, &shown(GameId::Wuwa, None)).is_none());
        let select = |card: Option<(CardProps, Vec<Control>)>| {
            let (card, controls) = card?;
            match controls.first()? {
                Control::Select { props, .. } => Some((card.description, props.value.clone(), props.disabled)),
                _ => None,
            }
        };
        let free = select(region_card(&stores, &shown(GameId::Genshin, None)));
        assert_eq!(free, Some((Some(t("maintenance.region.description")), "genshin".to_string(), false)));
        let busy = select(region_card(&stores, &shown(GameId::GenshinCn, Some(job_active_blocker()))));
        assert_eq!(busy, Some((Some(job_active_blocker()), "genshin-cn".to_string(), true)));
    }

    #[test]
    fn the_repair_row_offers_quick_full_and_clean_up_all_off_together() {
        let ids = |controls: &[Control]| -> Vec<(&'static str, bool)> {
            controls
                .iter()
                .filter_map(|control| match control {
                    Control::Button { id, props, .. } => Some((*id, props.disabled)),
                    _ => None,
                })
                .collect()
        };
        let quick = GameId::Wuwa;
        assert!(supports_quick_repair(quick));
        assert_eq!(ids(&repair_controls(quick, false)), [("quick", false), ("full", false), ("cleanup", false)]);
        assert_eq!(ids(&repair_controls(quick, true)), [("quick", true), ("full", true), ("cleanup", true)]);
        let tip = match repair_controls(quick, false).pop() {
            Some(Control::Button { tip, props, .. }) => (tip, props.label),
            _ => (None, String::new()),
        };
        let said = "Removes files left behind by older versions of the game.".to_string();
        assert_eq!(tip, (Some(said), t("maintenance.repair.cleanUp")));
    }

    // ------------ Game Launch Options Tests ------------
    // The download sizes line under the quality row, and a control's identity, which replants when a tip comes or goes.

    fn state(sizes: Option<HashMap<ResourceQuality, QualitySize>>) -> QualityState {
        QualityState {
            quality: ResourceQuality::Hd,
            steam_locked: false,
            installed_label: String::new(),
            loaded: true,
            sizes,
            pending: false,
            checking: false,
            on_disk: Vec::new(),
        }
    }

    #[test]
    fn the_sizes_line_lists_each_quality_it_knows_in_order() {
        assert_eq!(quality_sizes(&state(None)), "");
        let size = |bytes: f64| QualitySize { download_bytes: bytes, install_bytes: bytes };
        let sizes = HashMap::from([(ResourceQuality::Uhd, size(2e9)), (ResourceQuality::Sd, size(1e9))]);
        let line = quality_sizes(&state(Some(sizes)));
        assert!(line.starts_with(' ') && line.ends_with('.'), "{line}");
        let (sd, uhd) = (line.find("SD"), line.find("UHD"));
        assert!(sd.is_some() && uhd.is_some() && sd < uhd, "{line}");
        assert!(line.contains(" · "));
    }

    #[test]
    fn a_control_replants_when_its_kind_or_tip_changes() {
        let plain = Control::Button { id: "a", props: ButtonProps::default(), tip: None };
        let tipped = Control::Button { id: "a", props: ButtonProps::default(), tip: Some("tip".into()) };
        assert_ne!(plain.key(), tipped.key());
        let toggle = Control::Toggle { id: "a", props: ToggleProps::default() };
        assert_ne!(plain.key(), toggle.key());
        assert_eq!(plain.key(), Control::Button { id: "a", props: button("x".into(), true), tip: None }.key());
    }

    // ------------ Library Panel Tests ------------
    // The panel follows another list's drag preview but not its own, lists the games the sidebar hides in table order,
    // and words each install state.

    #[test]
    fn the_list_follows_the_rails_preview_but_never_its_own() {
        let mut stores = Stores::default();
        stores.library.visible = vec![GameId::Wuwa, GameId::Zzz];
        assert_eq!(visible_order(&stores), [GameId::Wuwa, GameId::Zzz]);
        stores.library.preview =
            Some(LibraryPreview { source: "sidebar".into(), order: vec![GameId::Zzz, GameId::Wuwa] });
        assert_eq!(visible_order(&stores), [GameId::Zzz, GameId::Wuwa]);
        stores.library.preview = Some(LibraryPreview { source: SOURCE.into(), order: vec![GameId::Zzz, GameId::Wuwa] });
        assert_eq!(visible_order(&stores), [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn hidden_games_keep_the_table_order() {
        let hidden = hidden_games(&[GameId::Zzz, GameId::Wuwa]);
        assert_eq!(hidden.len(), GameId::BASE.len() - 2);
        assert!(!hidden.contains(&GameId::Wuwa) && !hidden.contains(&GameId::Zzz));
        assert!(hidden.windows(2).all(|pair| (pair[0] as usize) < (pair[1] as usize)));
        assert!(hidden_games(&GameId::ALL).is_empty());
        let regional = hidden_games(&[GameId::GenshinCn, GameId::Hi3Jp]);
        assert_eq!(regional.len(), GameId::BASE.len() - 2);
        assert!(!regional.contains(&GameId::Genshin) && !regional.contains(&GameId::Hi3));
    }

    #[test]
    fn each_install_state_has_its_tone_and_words() {
        let mut stores = Stores::default();
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Missing);
        let pending = PendingInstall { path: "D:/Games".into(), version_type: "default".into() };
        stores.games.pending_installs.insert(GameId::Wuwa, pending);
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Unfinished);
        stores.games.installed.push(GameId::Wuwa);
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Installed);
        assert_eq!(state_look(InstallState::Installed).2, "settings.library.installed");
        assert_eq!(state_look(InstallState::Unfinished).0, UNFINISHED);
        assert_eq!(state_look(InstallState::Missing).1, CIRCLE_DASHED);
        assert_eq!(row_box(true, true, false).shadows, vec![HELD_SHADOW]);
        assert!(row_box(true, false, true).shadows.is_empty());
    }

    // ------------ Launcher Tab Tests ------------
    // The status the banner shows for each update state, its line and the buttons it offers.

    fn offer(url: &str) -> Option<Offer> {
        let info = UpdateInfo { version: "5.3.3".to_string(), url: url.to_string(), ..UpdateInfo::default() };
        Some(Offer { info, is_downgrade: false })
    }

    #[test]
    fn the_banner_reads_the_update_state() {
        let mut store = LauncherUpdateStore::default();
        assert_eq!(view_status(&store, true), Status::Idle);
        assert_eq!(view_status(&store, false), Status::Off);
        store.offer = offer("");
        assert_eq!(view_status(&store, false), Status::Available);
        store.offer = offer("").map(|offer| Offer { is_downgrade: true, ..offer });
        assert_eq!(view_status(&store, true), Status::Rollback);
        store.status = UpdatePhase::Error;
        assert_eq!(view_status(&store, true), Status::Error);
    }

    #[test]
    fn each_status_has_its_line_and_buttons() {
        let (_, words, tone) = status_line(Status::Available, "5.3.3");
        assert_eq!((words.contains("5.3.3"), tone), (true, white(1.0)));
        assert_eq!(status_line(Status::Error, "").2, RED_300);
        let mut store = LauncherUpdateStore::default();
        assert_eq!(action_props(Status::Idle, &store).label, t("launcherUpdate.checkNow"));
        store.checking = true;
        let checking = action_props(Status::Off, &store);
        assert_eq!((checking.label, checking.disabled), (t("common.checking"), true));
        let retry = action_props(Status::Error, &store);
        assert_eq!((retry.label, retry.disabled, retry.size), (t("launcherUpdate.tryAgain"), true, Size::Sm));
        assert_eq!(notes_props(Status::Available, &store), None, "no page, no What's new");
        store.offer = offer("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/v5.3.3");
        assert_eq!(notes_props(Status::Available, &store).map(|props| props.label), Some(t("launcherUpdate.whatsNew")));
        assert_eq!(notes_props(Status::Error, &store), None);
        let back = action_props(Status::Rollback, &store);
        assert_eq!((back.label, back.disabled), (t("launcherUpdate.rollBack"), false));
    }

    // ------------ About Credits Tests ------------
    // The makers listed with their built-in avatars, the profile button brightening with its card, the dimmed accent
    // and the stacked grid.

    #[test]
    fn every_maker_has_a_built_in_avatar_and_a_github_name() {
        for person in std::iter::once(&DEVELOPER).chain(&CONTRIBUTORS).chain(&XXMI_MAKERS).chain(&SCSKILLER_MAKERS) {
            assert!(assets::source(person.avatar).is_some(), "{}", person.name);
            assert!(!person.github.is_empty() && !person.github.contains('/'));
        }
        assert_eq!((initial("leotorrez"), initial("")), ("L".to_string(), String::new()));
    }

    #[test]
    fn the_profile_button_brightens_with_its_card_and_the_grid_stacks_when_narrow() {
        let (rest, hover) = profile_looks(false);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.15)));
        assert_eq!(hover.border.map(|line| line.color), Some(white(0.3)));
        assert_eq!(profile_looks(true).0.fill, Fill::Solid(white(0.09)));
        assert_eq!(grid_style(true).columns, Columns::Count(1));
        assert_eq!(grid_style(false).columns, Columns::Count(2));
        let dimmed = |c: u8| (f32::from(c) * (1.0 - DIM.a)).round() as u8;
        assert_eq!((DIM.r, dimmed(255), dimmed(212), dimmed(ON_ACCENT.b)), (0, 242, 201, 21));
        assert_eq!(BRAND, "Peebify Launcher");
    }
}

#[cfg(test)]
mod game_storage_tests {
    use crate::views::ipc::{MediaStorage, ModsStorage, ShadersStorage};

    use super::*;

    // ------------ Game Storage Tests ------------
    // The totals and bar widths with and without the drive's size, the description lines, the unrecognised files row
    // and which games a preload measures.

    fn storage() -> Storage {
        Storage {
            game_path: "D:/Games/Wuthering Waves".into(),
            game_bytes: 60.0,
            mods: Some(ModsStorage { bytes: 10.0, installed: 3.0, enabled: 2.0 }),
            shaders: Some(ShadersStorage { bytes: 5.0, cache_bytes: 5.0, windows_bytes: 0.0 }),
            media: MediaStorage { bytes: 20.0, screenshots: 2.0, clips: 0.0 },
            drive: "D:".into(),
            free: Some(300.0),
            total: Some(500.0),
            unknown_files: None,
            unknown_bytes: None,
        }
    }

    #[test]
    fn shows_unrecognised_files_only_when_some_were_counted() {
        assert_eq!(unknown_files(None), None);
        assert_eq!(unknown_files(Some(&storage())), None);
        let none = Storage { unknown_files: Some(0.0), unknown_bytes: Some(0.0), ..storage() };
        assert_eq!(unknown_files(Some(&none)), None);
        let some = Storage { unknown_files: Some(12.0), unknown_bytes: Some(2048.0), ..storage() };
        assert_eq!(unknown_files(Some(&some)), Some((12.0, 2048.0)));
        let look = unknown_look((12.0, 2048.0));
        assert_eq!(look.title, t("settings.storage.unknown"));
        assert_eq!(look.size, Some(format!("12 files · {}", fmt_bytes(2048.0))));
        assert_eq!(unknown_look((1.0, 10.0)).size, Some(format!("1 file · {}", fmt_bytes(10.0))));
        assert_eq!(look.button, open_label());
    }

    #[test]
    fn the_bar_spans_the_drive_when_its_size_is_known() {
        let totals = Totals::of(Some(&storage()));
        assert_eq!((totals.total, totals.shaders, totals.used), (100.0, 10.0, 200.0));
        assert!(totals.disk_known);
        assert_eq!(totals.used_width, 40.0);
        assert_eq!(totals.share(Part::Game), 30.0);
        let alone = Storage { free: None, ..storage() };
        let totals = Totals::of(Some(&alone));
        assert!(!totals.disk_known);
        assert_eq!((totals.used, totals.used_width, totals.share(Part::Media)), (100.0, 100.0, 20.0));
        assert_eq!(Totals::of(None), Totals::default());
        let empty = Storage {
            game_bytes: 0.0,
            mods: None,
            shaders: None,
            media: MediaStorage::default(),
            free: None,
            ..storage()
        };
        assert_eq!(Totals::of(Some(&empty)).used_width, 0.0);
    }

    #[test]
    fn the_lines_say_what_each_part_holds() {
        let full = storage();
        assert_eq!(media_text(None), " ");
        assert_eq!(media_text(Some(&full)), tv("settings.storage.screenshots", &[("count", Arg::Number(2.0))]));
        let none = Storage { media: MediaStorage::default(), ..storage() };
        assert_eq!(media_text(Some(&none)), t("settings.storage.noMedia"));
        let both = Storage { media: MediaStorage { bytes: 1.0, screenshots: 1.0, clips: 4.0 }, ..storage() };
        assert!(media_text(Some(&both)).contains(" · "));
        assert_eq!(
            mods_text(Some(&full), "Wuthering Waves"),
            tv("settings.storage.modCount", &[("count", Arg::Number(3.0))])
        );
        let unsupported = Storage { mods: None, ..storage() };
        assert!(mods_text(Some(&unsupported), "Wuthering Waves").contains("Wuthering Waves"));
        let totals = Totals::of(Some(&full));
        assert!(shaders_text(Some(&full), &totals).contains(&fmt_bytes(5.0)));
        let cold = Storage { shaders: Some(ShadersStorage::default()), ..storage() };
        assert_eq!(shaders_text(Some(&cold), &Totals::of(Some(&cold))), t("settings.storage.noShaders"));
        let none = Storage { shaders: None, ..storage() };
        assert_eq!(shaders_text(Some(&none), &totals), " ");
        assert!(breakdown(&Totals::of(Some(&storage())), 300.0).contains(&fmt_bytes(300.0)));
        let unknown = Totals::of(Some(&Storage { total: None, ..storage() }));
        assert!(breakdown(&unknown, 300.0).contains('?'));
    }

    #[test]
    fn a_preload_measures_only_installed_games_without_a_job_or_an_answer() {
        assert!(needs_scan(false, false, true));
        assert!(!needs_scan(true, false, true));
        assert!(!needs_scan(false, true, true));
        assert!(!needs_scan(false, false, false));
        assert!(GameStorage::reads().meets(Changed::QUEUE) && GameStorage::reads().meets(Changed::SESSION));
        assert!(GameStorage::reads().meets(Changed::LANGUAGE));
    }
}
