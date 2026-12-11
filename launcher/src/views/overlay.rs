// ------------ Overlay ------------
// The in-game drawer: its window and the jobs the backend posts to it, the turn that boots its screens, and
// its Capture, Mods and Settings sections.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use peebify_helpers::overlay::shared::DRAWER_TITLE as TITLE;
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Key, LayerId, Phase, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Sides,
    Style,
};
use peebify_ui::motion::Timed;
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::stage::Stage;
use peebify_ui::surface::{self, WindowEvent};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, WindowId};
use peebify_ui::{clipboard, focus, frame, image, pacer, Color, Px};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::backend::overlay;
use crate::views::app::{self, Cx, Screens};
use crate::views::assets::{
    tween, X, ALERT_TRIANGLE, CAMERA, CIRCLE_DOT, EASE_OUT_SOFT, GAUGE, HISTORY, MIC, ROTATE_CCW, SEARCH,
};
use crate::views::data::{game, GameId};
use crate::views::events::{accelerator_of, capture_hint, spaced_accelerator, Keys, KeysProps, ShortcutCapture};
use crate::views::gallery::{
    self, fallback, AutoClear, MediaTile, MediaViewer, ScrollWatch, TileFacts, TileOut, ViewerOut,
};
use crate::views::ipc::{
    close_overlay, delete_capture, delete_mod, get_capture_support, get_mods_status, get_overlay_status, hotkey_label,
    set_loader_setting, set_mods_enabled_bulk, set_overlay_hotkey, toggled_audio_tracks, CaptureSupport,
    LoaderSettingKind, MediaItem, MediaSlice, ModEntry, ModFailure, ModProfile, ModProgress, ModsStatus, OverlayStatus,
};
use crate::views::layout::ToastLayer;
use crate::views::menus::{Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::mod_browser::{BrowseMods, BrowseProps};
use crate::views::mods::{
    by_name, commit_of, drag_input, fade_dragged, matches, profile_members, refresh_all, selected_profile, shared, tone,
    Commit, DragOut, EditMode, Empty, ListKind, ModDrag, ModSection, RowBody, SectionProps, Tone,
};
use crate::views::store::{
    self, active_install_for, progress_outlived, Changed, Notice, NotifType, RecordPhase, Stores, MOD_RISK_WARNING,
};
use crate::views::text::{fmt_duration, fmt_hm, now_ms, rich, t, tv, Arg, Piece};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, pad, plain_box, plant_icon, plate, pressable, pulse, ActionButton, BarSize,
    BoxProps, ButtonProps, CardProps, GroupBox, GroupLabel, Icon, Ink, LabelProps, ProgressBar, ProgressProps,
    SegmentProps, SegmentedControl, SettingCard, Size, Toggle, ToggleProps, Variant,
};
use crate::views::{
    actions, assets, black, hairline, ipc, layout, text, white, AMBER, CLEAR, DANGER_SOFT, GLASS_BORDER, GLASS_STRONG,
    JOB_CARD, LEADING_TIGHT, RADIUS_CARD, RADIUS_SMALL, RADIUS_TILE, RADIUS_TINY, RADIUS_UI, RED, WARNING, Z_TOAST,
    Z_VIEWER,
};

// ------------ Overlay Views ------------
// The in-game drawer's window: the jobs the backend posts to open, place, show, hide, bring forward and close it,
// the events its window gives, and the turn that boots its screens.

const ZOOM: f32 = 1.0;

// ------------ Where It Stands ------------
// The drawer's last rectangle, whether it shows and whether it is topmost, so a job that names only one of them keeps
// the others.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Placed {
    rect: Px,
    shown: bool,
    topmost: bool,
}

impl Placed {
    // Returns the place with the named parts changed and the rest kept as they were.
    fn moved(self, rect: Option<Px>, shown: Option<bool>, topmost: Option<bool>) -> Placed {
        Placed {
            rect: rect.unwrap_or(self.rect),
            shown: shown.unwrap_or(self.shown),
            topmost: topmost.unwrap_or(self.topmost),
        }
    }
}

// Returns the drawer's window, or nothing while it is not open.
fn drawer(ui: &mut Ui) -> Option<WindowId> {
    ui.slot::<super::app::Windows>().drawer
}

// ------------ Opening And Closing ------------
// Opened hidden over the game's client area at zoom 1; opening it again only moves it and gives the handle again.
// Closing removes its screens first, so its shortcut pick and its clock end.

// Opens the drawer hidden over the game and boots it, or just moves it when open, then tells the backend.
pub(crate) fn open(ui: &mut Ui, rect: Px) {
    if let Some(window) = drawer(ui) {
        place(ui, Some(rect), None, None);
        match window::hwnd(ui, window) {
            Some(hwnd) => overlay::windows::drawer_ready(hwnd),
            None => overlay::windows::drawer_failed(),
        }
        return;
    }
    let Some(window) = frame::open_panel(ui, TITLE, rect, on) else {
        overlay::windows::drawer_failed();
        return;
    };
    window::set_zoom(ui, window, ZOOM);
    let windows = ui.slot::<super::app::Windows>();
    windows.drawer = Some(window);
    windows.screens.push((window, super::app::drawer_screens()));
    *ui.slot::<Placed>() = Placed { rect, shown: false, topmost: true };
    pacer::frames(ui, window, true);
    pacer::frames(ui, window, false);
    clipboard::set_menu_words(ui, text::menu_words());
    super::app::with(ui, window, boot);
    match window::hwnd(ui, window) {
        Some(hwnd) => overlay::windows::drawer_ready(hwnd),
        None => overlay::windows::drawer_failed(),
    }
}

// Loads the settings, customization, mods switch and overlay status, then plants the overlay.
fn boot(cx: &mut Cx, screens: &mut Screens) {
    store::hydrate_settings(cx);
    store::hydrate_customization(cx, |_, _| {});
    store::hydrate_master_enabled(cx);
    store::reload_status(cx);
    store::reload_config(cx);
    *super::app::overlay_app(screens) = OverlayApp::plant(cx);
}

// Removes the overlay's screens and closes the drawer window, doing nothing when it is not open.
pub(crate) fn close(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    super::app::with(ui, window, |cx, screens| {
        if let Some(gone) = super::app::overlay_app(screens).take() {
            gone.remove(cx);
        }
    });
    let windows = ui.slot::<super::app::Windows>();
    windows.drawer = None;
    windows.screens.retain(|(open, _)| *open != window);
    *ui.slot::<Placed>() = Placed::default();
    surface::close(ui, window);
}

// ------------ Placing, Showing And Hiding ------------
// The tracker's moves land here. Showing plays the drawer's way in; hiding snaps it back, holds every repeat and lets
// the image cache trim, so nothing is kept while the drawer is closed.

// Moves, shows or raises the drawer, keeping whatever the job does not name.
pub(crate) fn place(ui: &mut Ui, rect: Option<Px>, shown: Option<bool>, topmost: Option<bool>) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = *ui.slot::<Placed>();
    let now = was.moved(rect, shown, topmost);
    *ui.slot::<Placed>() = now;
    surface::place(ui, window, now.rect, now.shown, now.topmost);
    turned(ui, window, was.shown, now.shown);
}

// Shows the drawer and lets the overlay play its way in.
pub(crate) fn show(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = std::mem::replace(&mut ui.slot::<Placed>().shown, true);
    frame::show(ui, window, true);
    turned(ui, window, was, true);
}

// Hides the drawer and lets the overlay know it is gone.
pub(crate) fn hide(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = std::mem::replace(&mut ui.slot::<Placed>().shown, false);
    frame::hide(ui, window);
    turned(ui, window, was, false);
}

// Tells the overlay the drawer was shown or hidden, pausing repeats and trimming images when hidden.
fn turned(ui: &mut Ui, window: WindowId, was: bool, now: bool) {
    if was == now {
        return;
    }
    super::app::with(ui, window, |cx, screens| {
        if let Some(scene) = cx.scene() {
            scene.pause_repeats(!now);
        }
        if let Some(drawer) = super::app::overlay_app(screens).as_mut() {
            drawer.shown(cx, now);
        }
    });
    if !now {
        image::trim_soon(ui);
    }
}

// Brings the drawer to the foreground, logging a warning when Windows refuses.
pub(crate) fn activate(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    if !frame::foreground(ui, window) {
        log::warn!("overlay: the drawer did not take the foreground, the game may keep the cursor");
    }
}

// ------------ The Window's Events ------------
// A resize re-lays the drawer and drops what floats over it; input, frames and activation go to its screens; the
// window's own close asks the backend to close the drawer, unless the launcher is quitting.

// Hands the drawer window's events to its screens and turns its close into a backend close.
fn on(ui: &mut Ui, window: WindowId, event: WindowEvent) {
    match event {
        WindowEvent::Resized | WindowEvent::Rescaled => super::app::with(ui, window, |cx, screens| screens.resized(cx)),
        WindowEvent::Input(input) => super::app::with(ui, window, |cx, screens| {
            screens.event(cx, &input);
        }),
        WindowEvent::Frame(now) => super::app::with(ui, window, |cx, screens| {
            screens.event(cx, &peebify_ui::event::Event::Frame(now));
        }),
        WindowEvent::Activated(on) => super::app::with(ui, window, |cx, screens| screens.activated(cx, on)),
        WindowEvent::Close => closed(),
        WindowEvent::Maximized(_) | WindowEvent::Moved => {}
    }
}

// Asks the backend to close the drawer, unless the launcher is quitting.
fn closed() {
    let Some(state) = super::host().and_then(|host| host.try_backend()) else {
        return;
    };
    if !state.window.is_quitting() {
        state.overlay.close_drawer(true);
    }
}

// ------------ Overlay ------------
// The in-game overlay: a light veil over the game, a glass bar that names the game and switches between the Capture,
// Mods and Settings sections, and the section's glass cards under it. It follows whichever game is running.

const OVERLAY_Z: i32 = 1;
const ENTER_FROM: f32 = -12.0;
const ENTER: Timed = Timed { curve: EASE_OUT_SOFT, ms: 220 };
const SWITCH_MS: u32 = 150;
const SWITCH_RISE: f32 = 6.0;
const NOTE_MEASURE: f32 = 70.0;
const RIGHT_BASIS: f32 = 520.0;

// ------------ Sections ------------
// Capture, Mods and Settings in that order; the right card takes the room the left card leaves.
// Mods leaves the switch when the game has no mod support or mods are off.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelId {
    Capture,
    Mods,
    Settings,
}

const PANELS: [(PanelId, &str, &str, f32); 3] = [
    (PanelId::Capture, "capture", "overlay.app.capture", 400.0),
    (PanelId::Mods, "mods", "common.mods", 450.0),
    (PanelId::Settings, "settings", "common.settings", 400.0),
];

// Returns a section's switch value, label key and left card width, the first section when unknown.
fn entry(id: PanelId) -> (PanelId, &'static str, &'static str, f32) {
    PANELS.into_iter().find(|(panel, ..)| *panel == id).unwrap_or(PANELS[0])
}

// Returns the section with the given switch value, or nothing for an unknown one.
fn id_of(value: &str) -> Option<PanelId> {
    PANELS.iter().find(|(_, known, ..)| *known == value).map(|(id, ..)| *id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct PanelProps {
    pub game: GameId,
    pub started_ms: Option<f64>,
    pub mods_usable: bool,
    pub mods: Option<ModsStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    pub left: Card,
    pub right: Card,
    pub above: NodeId,
}

// Tells whether mods are on everywhere, on for this game and supported, so the section can use them.
pub fn mods_usable(mods: Option<&ModsStatus>) -> bool {
    mods.is_some_and(|mods| mods.master_enabled && mods.game_enabled && mods.supports_mods)
}

// Tells whether the Mods section shows, which it does until a status says mods are off or unsupported.
pub fn mod_tabs_visible(mods: Option<&ModsStatus>) -> bool {
    mods.is_none_or(|mods| mods.master_enabled && mods.supports_mods)
}

// Returns the sections the switch shows, leaving Mods out when it should not show.
fn tabs(mods: Option<&ModsStatus>) -> Vec<PanelId> {
    let all = PANELS.iter().map(|(id, ..)| *id);
    if mod_tabs_visible(mods) {
        return all.collect();
    }
    all.filter(|id| *id != PanelId::Mods).collect()
}

// Tells whether an event goes to every part of a section even after one part took it.
fn everyone(event: &Event) -> bool {
    matches!(event, Event::Focus { .. } | Event::Frame(_) | Event::Sized { .. } | Event::Image { .. } | Event::Timer(_))
}

pub enum Panel {
    Capture(OverlayCaptures),
    Mods(OverlayMods, OverlayGallery),
    Settings(OverlaySettings),
}

impl Panel {
    // Hands new props to the section, and for Mods to both its list and its gallery.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        match self {
            Panel::Capture(capture) => capture.set(cx, props),
            Panel::Mods(mods, gallery) => {
                mods.set(cx, props);
                gallery.set(cx, props);
            }
            Panel::Settings(settings) => settings.set(cx, props),
        }
    }

    // Passes a store change on to the section's parts.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        match self {
            Panel::Capture(capture) => capture.update(cx, changed),
            Panel::Mods(mods, gallery) => {
                mods.update(cx, changed);
                gallery.update(cx, changed);
            }
            Panel::Settings(settings) => settings.update(cx, changed),
        }
    }

    // Hands an event to the section, the gallery getting what the mods list left, and tells if it was taken.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Panel::Capture(capture) => capture.event(cx, event),
            Panel::Mods(mods, gallery) => {
                let took = mods.event(cx, event);
                (!took || everyone(event)) && gallery.event(cx, event) || took
            }
            Panel::Settings(settings) => settings.event(cx, event),
        }
    }

    // Tells the Settings section the window was activated or deactivated, ignored by the others.
    pub fn activated(&mut self, cx: &mut Cx, on: bool) {
        if let Panel::Settings(settings) = self {
            settings.activated(cx, on);
        }
    }

    // Removes the section and everything it planted.
    pub fn remove(self, cx: &mut Cx) {
        match self {
            Panel::Capture(capture) => capture.remove(cx),
            Panel::Mods(mods, gallery) => {
                mods.remove(cx);
                gallery.remove(cx);
            }
            Panel::Settings(settings) => settings.remove(cx),
        }
    }
}

// Builds a section in its two cards, or an error when the section could not be planted.
pub fn panel_for(cx: &mut Cx, id: PanelId, room: Room, props: &PanelProps) -> Result<Panel, String> {
    match id {
        PanelId::Capture => OverlayCaptures::plant(cx, room, props).map(Panel::Capture),
        PanelId::Settings => OverlaySettings::plant(cx, room, props).map(Panel::Settings),
        PanelId::Mods => {
            let mods = OverlayMods::plant(cx, room.left.body, props, room.above)?;
            Ok(Panel::Mods(mods, OverlayGallery::plant(cx, room, props)))
        }
    }
}

// Animates a node's opacity and vertical offset over the section switch time.
fn rise(scene: &mut Scene, node: NodeId, to: f32, offset: f32) {
    scene.animate(node, &[(Property::Opacity, to)], tween(Property::Opacity, SWITCH_MS));
    scene.animate(node, &[(Property::OffsetY, offset)], tween(Property::OffsetY, SWITCH_MS));
}

// ------------ Mods Gallery ------------
// The main window's GameBanana browser, one per game, in the Mods section's right card and scrolling with it; with
// mods off for the game, a line saying how to turn them on. It also names the section's two cards.

pub struct OverlayGallery {
    titles: (NodeId, NodeId),
    node: NodeId,
    scroller: NodeId,
    browse: Option<(GameId, BrowseMods)>,
    note: Option<NodeId>,
}

impl OverlayGallery {
    // Plants the Mods section's card titles and its gallery body in the right card.
    fn plant(cx: &mut Cx, room: Room, props: &PanelProps) -> OverlayGallery {
        let (left, right) = (room.left.head, room.right.head);
        let (titles, node) = cx.scene().map_or(((left, right), room.right.body), |scene| {
            let titles = (heading(scene, left), heading(scene, right));
            let node = scene.add(room.right.body, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, ..flow() });
            (titles, node)
        });
        let scroller = room.right.scroll;
        let mut gallery = OverlayGallery { titles, node, scroller, browse: None, note: None };
        gallery.retitle(cx);
        gallery.set(cx, props);
        gallery
    }

    // Writes both Mods card titles in the current language.
    fn retitle(&self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            title(scene, self.titles.0, &t("common.mods"));
            title(scene, self.titles.1, &t("overlay.app.modsGallery"));
        }
    }

    // Shows the mod browser for the game when mods are usable, else a line saying how to turn them on.
    fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        if props.mods_usable {
            if let (Some(note), Some(scene)) = (self.note.take(), cx.scene()) {
                scene.remove(note);
            }
            if self.browse.as_ref().is_some_and(|(game, _)| *game == props.game) {
                return;
            }
            if let Some((_, old)) = self.browse.take() {
                old.remove(cx);
            }
            let wanted = BrowseProps { game: props.game, initial_mod: None, compact: false };
            let mut browse = BrowseMods::plant(cx, self.node, wanted);
            browse.set_scroller(self.scroller);
            self.browse = Some((props.game, browse));
            return;
        }
        if let Some((_, old)) = self.browse.take() {
            old.remove(cx);
        }
        let measure = measure_of(cx, 13.0);
        let Some(scene) = cx.scene() else {
            return;
        };
        match (props.mods.is_some(), self.note) {
            (true, None) => {
                let room = NOTE_MEASURE * measure;
                let mut look = label(&t("overlay.gallery.modsOff"), super::sans(13.0, 400), white(0.45));
                (look.wrap, look.line_height) = (Some(room), RELAXED);
                let note = scene.add(self.node, Content::Text(look));
                scene.set_style(note, Style { max: (Dim::Px(room), Dim::Auto), ..flow() });
                self.note = Some(note);
            }
            (false, Some(note)) => {
                scene.remove(note);
                self.note = None;
            }
            _ => {}
        }
    }

    // Retitles the cards on a language change and passes the browser the changes it reads.
    fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Changed::LANGUAGE) {
            self.retitle(cx);
        }
        if let Some((_, browse)) = self.browse.as_mut().filter(|_| changed.meets(BrowseMods::reads())) {
            browse.update(cx, changed);
        }
    }

    // Hands an event to the mod browser and tells whether it acted on it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.browse.as_mut().is_some_and(|(_, browse)| browse.event(cx, event).is_some())
    }

    // Removes the mod browser and the gallery body.
    fn remove(self, cx: &mut Cx) {
        if let Some((_, browse)) = self.browse {
            browse.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Overlay ------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    Took,
    Reload,
}

enum Body {
    Empty,
    NoGame,
    Panel(Panel),
}

struct PanelFrame {
    node: NodeId,
    cards: Vec<Card>,
    body: Body,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Drawn {
    tabs: Vec<PanelId>,
    title: String,
    line: String,
}

pub struct OverlayApp {
    layer: LayerId,
    above_layer: LayerId,
    toast_layer: LayerId,
    pub root: NodeId,
    pub above: NodeId,
    tree: Tree,
    crash: Option<Crash>,
    active: PanelId,
    frame: Option<PanelFrame>,
    leaving: Option<(u32, PanelFrame)>,
    game: Option<GameId>,
    started_ms: Option<f64>,
    mods: Option<ModsStatus>,
    token: u64,
    master: (bool, String),
    opened: bool,
    visible: bool,
    most: f32,
    drawn: Drawn,
}

// Returns the store changes the overlay redraws on.
pub fn reads() -> Changed {
    Changed::OVERLAY
        | Changed::SETTINGS
        | Changed::MODS
        | Changed::NOW
        | Changed::LANGUAGE
        | layout::notifications_reads()
}

// Returns the mods master switch and the saved mods setting, to notice when either changes.
fn master_of(cx: &Cx) -> (bool, String) {
    (cx.stores.mods.master_enabled, cx.stores.settings.value("modsEnabled").to_string())
}

// Returns the look of the session line under the game's name, with tabular digits.
fn line_look(words: &str) -> TextLook {
    TextLook { tabular: true, ..label_look(words, super::sans(11.5, 500), white(0.55)) }
}

impl OverlayApp {
    // Plants the overlay's layers, bar and first section hidden and starts loading the running game.
    pub fn plant(cx: &mut Cx) -> Option<OverlayApp> {
        let scene = cx.scene()?;
        let (layer, root) = layer::open_layer(scene, OVERLAY_Z, Dismiss { escape: true, ..Dismiss::default() });
        let (above_layer, above) = layer::open_layer(scene, Z_VIEWER, Dismiss::default());
        let (toast_layer, toasts) = layer::open_layer(scene, Z_TOAST, Dismiss::default());
        for node in [root, above, toasts] {
            scene.set_style(node, filled());
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        }
        let tree = Tree::plant(cx, root, toasts)?;
        if let Some(scene) = cx.scene() {
            scene.set(tree.shell, Property::Opacity, 0.0);
            scene.set(tree.stage, Property::OffsetY, ENTER_FROM);
        }
        let mut app = OverlayApp {
            layer,
            above_layer,
            toast_layer,
            root,
            above,
            tree,
            crash: None,
            active: PanelId::Capture,
            frame: None,
            leaving: None,
            game: None,
            started_ms: None,
            mods: None,
            token: 0,
            master: master_of(cx),
            opened: false,
            visible: false,
            most: room_guess(cx),
            drawn: Drawn::default(),
        };
        app.enter(cx, false);
        app.dress(cx);
        app.load_game(cx, false);
        app.follow_open(cx);
        actions::start_drawer(cx);
        Some(app)
    }

    // Follows store changes, redrawing the bar, the section and the toasts as needed, frozen after a crash.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if self.crash.is_some() {
            return;
        }
        if changed.meets(Changed::OVERLAY) {
            self.follow_open(cx);
        }
        if changed.meets(Changed::SETTINGS | Changed::MODS) {
            self.follow_mods(cx);
        }
        if changed.meets(reads()) {
            self.dress(cx);
        }
        if let Some(Body::Panel(panel)) = self.frame.as_mut().map(|frame| &mut frame.body) {
            panel.update(cx, changed);
        }
        if changed.meets(layout::notifications_reads()) {
            self.tree.toasts.update(cx, None);
        }
    }

    // Tells the layers the viewport moved after the window was resized.
    pub fn resized(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            layer::viewport_moved(scene, None);
        }
    }

    // Passes window activation on to the shown section.
    pub fn activated(&mut self, cx: &mut Cx, on: bool) {
        if let Some(Body::Panel(panel)) = self.frame.as_mut().map(|frame| &mut frame.body) {
            panel.activated(cx, on);
        }
    }

    // Plays the overlay's way in when shown, or resets it when hidden, and watches the clock only while shown.
    pub fn shown(&mut self, cx: &mut Cx, on: bool) {
        if on == self.visible {
            return;
        }
        self.visible = on;
        if on {
            text::watch_now(cx.ui);
        } else {
            text::unwatch_now(cx.ui);
        }
        let (fading, sliding) = match self.crash.as_ref() {
            Some(crash) => (crash.node, None),
            None => (self.tree.shell, Some(self.tree.stage)),
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set(fading, Property::Opacity, 0.0);
        if let Some(stage) = sliding {
            scene.set(stage, Property::OffsetY, ENTER_FROM);
        }
        if on {
            scene.animate(fading, &[(Property::Opacity, 1.0)], ENTER);
            if let Some(stage) = sliding {
                scene.animate(stage, &[(Property::OffsetY, 0.0)], ENTER);
            }
        }
        self.drawn.line.clear();
        self.dress(cx);
    }

    // Removes every section, the crash card, the tree and the overlay's layers.
    pub fn remove(mut self, cx: &mut Cx) {
        if self.visible {
            text::unwatch_now(cx.ui);
        }
        if let Some((_, frame)) = self.leaving.take() {
            frame_gone(cx, frame);
        }
        if let Some(frame) = self.frame.take() {
            frame_gone(cx, frame);
        }
        if let Some(crash) = self.crash.take() {
            crash.remove(cx);
        }
        self.tree.remove(cx);
        if let Some(scene) = cx.scene() {
            for layer in [self.layer, self.above_layer, self.toast_layer] {
                layer::close_layer(scene, layer);
            }
        }
    }

    // ------------ Following The Game ------------
    // A newer load drops an older answer, so only the latest game and mod status land.
    // Opening the overlay reads the settings, shortcuts and game again and puts the keyboard on the current section.

    // On the overlay opening, focuses the section switch and reads the settings, config and game again.
    fn follow_open(&mut self, cx: &mut Cx) {
        let shown = cx.stores.overlay.shown;
        if shown == self.opened {
            return;
        }
        self.opened = shown;
        if !shown {
            return;
        }
        let current = self.tree.sections.picked();
        if let Some(scene) = cx.scene() {
            focus::focus(scene, current, true);
        }
        store::hydrate_settings(cx);
        store::reload_config(cx);
        self.load_game(cx, true);
    }

    // Reloads the game when the mods switch changes and takes the mods store's status for this game.
    fn follow_mods(&mut self, cx: &mut Cx) {
        let master = master_of(cx);
        if master != self.master {
            self.master = master;
            self.load_game(cx, false);
        }
        let (Some(id), Some(status)) = (self.game, cx.stores.mods.status.as_ref()) else {
            return;
        };
        if cx.stores.mods.loaded_game.as_deref() == Some(id.as_str()) && self.mods.as_ref() != Some(status) {
            self.mods = Some(status.clone());
        }
    }

    // Reads the game's mod status again when it changed for this game while the overlay is open and shown.
    pub fn mods_status_changed(&mut self, cx: &mut Cx, changed: Option<&str>) {
        let changed = changed.filter(|changed| !changed.is_empty());
        if changed.is_some_and(|changed| Some(changed) != self.game.map(|id| id.as_str())) {
            return;
        }
        if self.opened && self.visible {
            self.load_game(cx, true);
        }
    }

    // Starts reading the overlay status, dropping any answer to an older load.
    fn load_game(&mut self, cx: &mut Cx, refresh: bool) {
        self.token += 1;
        let token = self.token;
        get_overlay_status(cx, move |cx, screens, status| {
            if let Some(overlay) = app::overlay_app(screens).as_mut() {
                overlay.status_read(cx, token, refresh, status);
            }
        });
    }

    // Takes the running game and session start from the status, then reads its mod status.
    fn status_read(&mut self, cx: &mut Cx, token: u64, refresh: bool, status: Option<OverlayStatus>) {
        if token != self.token {
            return;
        }
        let read = status.as_ref();
        self.game = read.and_then(|status| status.game_id.as_deref()).and_then(|id| id.parse::<GameId>().ok());
        self.started_ms = read.and_then(|status| status.session_started_ms);
        if status.is_some() {
            store::set_status(cx.stores, status);
        }
        let Some(id) = self.game else {
            self.mods = None;
            return self.dress(cx);
        };
        get_mods_status(cx, id, move |cx, screens, next| {
            if let Some(overlay) = app::overlay_app(screens).as_mut() {
                overlay.mods_read(cx, token, refresh, id, next);
            }
        });
        self.dress(cx);
    }

    // Takes the game's mod status, clearing stale progress and refreshing its mods when asked.
    fn mods_read(&mut self, cx: &mut Cx, token: u64, refresh: bool, id: GameId, next: ModsStatus) {
        if token != self.token {
            return;
        }
        let game = id.as_str();
        let store = &cx.stores.mods;
        if progress_outlived(store.progress.as_ref(), game, &store.installing, next.progress_running) {
            store::set_progress(cx, None);
        }
        if next.supports_mods {
            store::load_reload_key(cx, id);
        }
        if refresh && mods_usable(Some(&next)) {
            store::refresh(cx, game);
            store::refresh_profiles(cx, game);
        }
        self.mods = Some(next);
        self.dress(cx);
    }

    // Returns the props a section gets for the running game, or nothing when no game runs.
    fn props(&self) -> Option<PanelProps> {
        let mods = self.mods.clone();
        let started_ms = self.started_ms;
        self.game.map(|game| PanelProps { game, started_ms, mods_usable: mods_usable(mods.as_ref()), mods })
    }

    // ------------ Drawing ------------
    // Everything the bar shows is worked out again and only what changed is drawn: the sections (the current one
    // falls back to the first left) in the switch, the game's name and its session line, then the section.

    // Redraws the section switch, the game name and session line, then switches or refills the section.
    fn dress(&mut self, cx: &mut Cx) {
        if self.crash.is_some() {
            return;
        }
        let shown = tabs(self.mods.as_ref());
        let mut switched = false;
        if !shown.contains(&self.active) {
            self.active = shown[0];
            switched = true;
        }
        let (title, line) = session(self.game, self.started_ms, text::now(cx.ui));
        let wanted = Drawn { tabs: shown, title, line };
        let options = wanted.tabs.iter().map(|id| (entry(*id).1.to_string(), t(entry(*id).2))).collect();
        let value = entry(self.active).1.to_string();
        let aria = Some(t("overlay.app.sections"));
        self.tree.sections.set(cx, SegmentProps { options, value, aria, ..SegmentProps::default() });
        self.tree.close.set(cx, close_props());
        if let Some(scene) = cx.scene() {
            let tree = &self.tree;
            if wanted.title != self.drawn.title {
                let look = label_look(&wanted.title, super::sans(13.5, 600), white(1.0));
                scene.set_content(tree.title, Content::Text(look));
                scene.set_access(tree.title, Access::new(Role::Heading(1), &wanted.title));
            }
            if wanted.line != self.drawn.line {
                scene.set_content(tree.line, Content::Text(line_look(&wanted.line)));
                let display = if wanted.line.is_empty() { Display::None } else { Display::Flex };
                scene.set_style(tree.line, Style { display, ..flow() });
            }
        }
        self.drawn = wanted;
        if switched {
            self.switch(cx);
        } else {
            self.fill(cx);
        }
    }

    // Hands the section new props, rebuilding its cards when the game appears or goes.
    fn fill(&mut self, cx: &mut Cx) {
        let props = self.props();
        let (active, most, above) = (self.active, self.most, self.above);
        let Some(frame) = self.frame.as_mut() else {
            return;
        };
        let failed = match (&mut frame.body, props) {
            (Body::Panel(panel), Some(props)) => {
                panel.set(cx, &props);
                None
            }
            (Body::NoGame, None) | (Body::Empty, Some(_)) => None,
            (body, props) => {
                let old = std::mem::replace(body, Body::Empty);
                drop_body(cx, old);
                if let Some(scene) = cx.scene() {
                    for card in frame.cards.drain(..) {
                        scene.remove(card.node);
                    }
                }
                let (next, cards, failed) = built(cx, frame.node, active, props.as_ref(), most, above);
                (frame.body, frame.cards) = (next, cards);
                failed
            }
        };
        if let Some(reason) = failed {
            self.crashed(cx, active, &reason);
        }
    }

    // Logs a section that failed to build, removes the sections and shows the crash card instead.
    fn crashed(&mut self, cx: &mut Cx, id: PanelId, reason: &str) {
        log::error!("[overlay] the {id:?} section could not be built: {reason}");
        if let Some((_, frame)) = self.leaving.take() {
            frame_gone(cx, frame);
        }
        if let Some(frame) = self.frame.take() {
            frame_gone(cx, frame);
        }
        if let Some(scene) = cx.scene() {
            scene.set_input(self.tree.shell, Input { hit: Hit::None, ..Input::default() });
            scene.set(self.tree.shell, Property::Opacity, 0.0);
        }
        self.crash = Crash::plant(cx, self.root);
        if let (Some(crash), Some(scene)) = (self.crash.as_ref(), cx.scene()) {
            let on = if self.visible { 1.0 } else { 0.0 };
            scene.set(crash.node, Property::Opacity, on);
        }
    }

    // Fits every card to the area's new height when the room it gives has changed.
    fn fit(&mut self, cx: &mut Cx, area: f32) {
        let most = room_in(area);
        if (most - self.most).abs() < 0.5 {
            return;
        }
        self.most = most;
        let Some(scene) = cx.scene() else {
            return;
        };
        let frames = self.frame.iter().chain(self.leaving.iter().map(|(_, frame)| frame));
        for card in frames.flat_map(|frame| frame.cards.iter()) {
            card.fit(scene, most);
        }
    }

    // ------------ Switching Sections ------------
    // The old section fades up and out, then the new one fades up and in, 150 ms each; a switch made while the old one
    // is still leaving only changes which one comes in. The first section shows at once.

    // Fades the current section out and times the next one's entry, ignored while one is leaving.
    fn switch(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        let Some(old) = self.frame.take() else {
            return self.enter(cx, true);
        };
        if let Some(scene) = cx.scene() {
            scene.set_input(old.node, Input { hit: Hit::None, ..Input::default() });
            rise(scene, old.node, 0.0, -SWITCH_RISE);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SWITCH_MS)));
        self.leaving = Some((timer, old));
    }

    // Builds the current section in a new row of cards, fading it in when asked.
    fn enter(&mut self, cx: &mut Cx, animate: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let node = row_of_cards(scene, self.tree.body);
        if animate {
            scene.set(node, Property::Opacity, 0.0);
            scene.set(node, Property::OffsetY, SWITCH_RISE);
            rise(scene, node, 1.0, 0.0);
        }
        let (body, cards, failed) = built(cx, node, self.active, self.props().as_ref(), self.most, self.above);
        self.frame = Some(PanelFrame { node, cards, body });
        if let Some(reason) = failed {
            let id = self.active;
            self.crashed(cx, id, &reason);
        }
    }

    // Makes a section the current one and switches to it, ignored when it already is.
    fn set_active(&mut self, cx: &mut Cx, id: PanelId) {
        if id == self.active {
            return;
        }
        self.active = id;
        self.dress(cx);
        self.switch(cx);
    }

    // ------------ Input ------------
    // Escape goes to the section first, and a field that still holds text keeps the overlay open.
    // Keys 1 to 3 pick a section only while the overlay is on top, and a click on the veil closes it.

    // Handles an overlay event, closing it from the button, Escape or the veil and passing the rest on.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Out> {
        if self.crash.is_some() {
            return self.crash_event(cx, event);
        }
        match event {
            Event::Timer(id) if self.leaving.as_ref().is_some_and(|(timer, _)| timer == id) => {
                if let Some((_, frame)) = self.leaving.take() {
                    frame_gone(cx, frame);
                }
                self.enter(cx, true);
                return Some(Out::Took);
            }
            Event::Dismiss(layer) if *layer == self.layer => {
                self.escape(cx);
                return Some(Out::Took);
            }
            Event::Sized { node, rect } if *node == self.tree.area => {
                self.fit(cx, rect.h);
                return Some(Out::Took);
            }
            Event::Wheel { node, .. } => {
                if let Some(scene) = cx.scene() {
                    layer::viewport_moved(scene, Some(*node));
                }
            }
            _ => {}
        }
        let everyone = matches!(event, Event::Focus { .. } | Event::Frame(_));
        let mut took = self.tree.toasts.event(cx, event, true);
        if (!took || everyone) && self.tree.close.event(cx, event).is_some() {
            close_overlay(cx);
            return Some(Out::Took);
        }
        if !took || everyone {
            took |= self.nav_event(cx, event);
        }
        if !took && matches!(event, Event::Click { node, .. } if *node == self.tree.veil) {
            close_overlay(cx);
            return Some(Out::Took);
        }
        if !took || everyone {
            took |= self.panel_event(cx, event);
        }
        if let (false, Event::Char(typed)) = (took, event) {
            took = self.digit(cx, *typed);
        }
        took.then_some(Out::Took)
    }

    // Handles the crash card's Reload and close buttons, and Escape as close.
    fn crash_event(&mut self, cx: &mut Cx, event: &Event) -> Option<Out> {
        let crash = self.crash.as_mut()?;
        if crash.reload.event(cx, event).is_some() {
            return Some(Out::Reload);
        }
        let closing = crash.close.event(cx, event).is_some() || *event == Event::Dismiss(self.layer);
        if closing {
            close_overlay(cx);
        }
        closing.then_some(Out::Took)
    }

    // Hands an event to the current section, telling whether it took it.
    fn panel_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self.frame.as_mut().map(|frame| &mut frame.body) {
            Some(Body::Panel(panel)) => panel.event(cx, event),
            _ => false,
        }
    }

    // Switches section when the section switch picks one, telling whether the switch took the event.
    fn nav_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(value) = self.tree.sections.event(cx, event) else {
            return false;
        };
        if let Some(id) = id_of(&value) {
            self.set_active(cx, id);
        }
        true
    }

    // Lets the section take Escape first, then closes the overlay unless the focused field holds text.
    fn escape(&mut self, cx: &mut Cx) {
        let key = Key { vk: VK_ESCAPE, down: true, ..Key::default() };
        if self.panel_event(cx, &Event::Key(key)) {
            return;
        }
        let holds = cx
            .scene()
            .is_some_and(|scene| focus::focused(scene).is_some_and(|node| !field::value(scene, node).is_empty()));
        if !holds {
            close_overlay(cx);
        }
    }

    // Picks the section for a typed 1 to 3 while the overlay is the top layer, telling whether it did.
    fn digit(&mut self, cx: &mut Cx, typed: char) -> bool {
        let Some(index) = typed.to_digit(10).and_then(|digit| (digit as usize).checked_sub(1)) else {
            return false;
        };
        let Some(id) = self.drawn.tabs.get(index).copied() else {
            return false;
        };
        let on_top = cx.scene().and_then(|scene| layer::escape_top(scene)) == Some(self.layer);
        if on_top {
            self.set_active(cx, id);
        }
        on_top
    }
}

// Plants a section's cards, a no-game card when nothing runs, and returns any build failure.
fn built(
    cx: &mut Cx,
    node: NodeId,
    id: PanelId,
    props: Option<&PanelProps>,
    most: f32,
    above: NodeId,
) -> (Body, Vec<Card>, Option<String>) {
    let Some(scene) = cx.scene() else {
        return (Body::Empty, Vec::new(), None);
    };
    let left = Card::plant(scene, node, entry(id).3, 0.0, most);
    let Some(props) = props else {
        let head = heading(scene, left.head);
        title(scene, head, &t(entry(id).2));
        text(scene, left.body, label(&t("overlay.app.noGameBody"), super::sans(13.0, 400), white(0.55)));
        return (Body::NoGame, vec![left], None);
    };
    let right = Card::plant(scene, node, RIGHT_BASIS, 1.0, most);
    match panel_for(cx, id, Room { left, right, above }, props) {
        Ok(panel) => (Body::Panel(panel), vec![left, right], None),
        Err(reason) => (Body::Empty, vec![left, right], Some(reason)),
    }
}

// Removes a section body's planted section, leaving an empty or no-game body alone.
fn drop_body(cx: &mut Cx, body: Body) {
    if let Body::Panel(panel) = body {
        panel.remove(cx);
    }
}

// Removes a section's body and its row of cards.
fn frame_gone(cx: &mut Cx, frame: PanelFrame) {
    drop_body(cx, frame.body);
    if let Some(scene) = cx.scene() {
        scene.remove(frame.node);
    }
}

// ------------ The Overlay In Its Screens ------------
// The overlay's events, and Reload, which builds it again in its open state.

// Hands an event to the overlay and rebuilds it in its shown state when Reload is pressed.
pub fn event(slot: &mut Option<OverlayApp>, cx: &mut Cx, event: &Event) -> bool {
    let Some(out) = slot.as_mut().and_then(|overlay| overlay.event(cx, event)) else {
        return false;
    };
    if out == Out::Reload {
        let shown = slot.as_ref().is_some_and(|overlay| overlay.visible);
        if let Some(old) = slot.take() {
            old.remove(cx);
        }
        *slot = OverlayApp::plant(cx);
        if let Some(overlay) = slot.as_mut() {
            overlay.shown(cx, shown);
        }
    }
    true
}

// ------------ Overlay Chrome ------------
// The overlay's frame around its sections: the veil over the game, the glass bar with the game, the section switch
// and the close button, the glass cards a section fills and their rows, and the crash card.

const BAR_TOP: f32 = 28.0;
const BAR_GAP: f32 = 20.0;
const SIDE: f32 = 24.0;
const ROW_MOST: f32 = 1120.0;
const ROW_GAP: f32 = 16.0;
const CARD_PAD: f32 = 18.0;
const CARD_GAP: f32 = 14.0;
const CARD_LEAST: f32 = 300.0;
const CARD_SHORTEST: f32 = 160.0;
const HEAD_LEAST: f32 = 36.0;
const LOGO: f32 = 28.0;
const MINUTE_MS: f64 = 60_000.0;
const CRASH_WIDTH: f32 = 420.0;
const CRASH_ROOM: f32 = 0.92;
const ABOVE_CARDS: f32 = 140.0;
const WRAPS: f32 = 100_000.0;
const RULE: Color = white(0.06);
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

pub const RELAXED: peebify_ui::text::LineHeight = peebify_ui::text::LineHeight::Times(1.625);
pub const ACTION_PAD: Edges<f32> = Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 12.0 };
pub const FIELD_PAD: Edges<f32> = Edges { top: 11.0, right: 12.0, bottom: 11.0, left: 16.0 };
pub const SWITCH_PAD: Edges<f32> = Edges { top: 14.0, right: 14.0, bottom: 14.0, left: 16.0 };

// ------------ Looks ------------
// The glass every card and the bar wear: the launcher's stronger glass fill with its hairline and the job card's
// shadow, unblurred, since the window cannot see the game behind it. The session line under the game's name.

// Returns the strong glass look, unblurred, that every overlay card and the bar wear.
pub fn card_look() -> BoxLook {
    let border = Some(hairline(GLASS_BORDER));
    BoxLook { fill: Fill::Solid(GLASS_STRONG), border, radius: Corners::all(RADIUS_CARD), shadows: JOB_CARD.to_vec() }
}

// Returns the bar's title and session line for a game, or the overlay title and no-game line.
pub fn session(id: Option<GameId>, started_ms: Option<f64>, now_ms: f64) -> (String, String) {
    let Some(id) = id else {
        return (t("overlay.app.title"), t("overlay.app.noGame"));
    };
    let line = started_ms.map_or_else(String::new, |started| {
        let minutes = ((now_ms - started).max(0.0) / MINUTE_MS).floor();
        tv("overlay.app.thisSession", &[("elapsed", Arg::Text(fmt_hm(minutes)))])
    });
    (game(id).name.to_string(), line)
}

// Returns the width of one digit at the given size, used to measure text widths.
pub fn measure_of(cx: &mut Cx, size: f32) -> f32 {
    Stage::of(cx.ui).measure(&label("0", super::sans(size, 400), white(1.0)), 1.0).width.max(1.0)
}

// Returns a style that fills its parent from edge to edge.
pub fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds a text node that clicks pass through.
pub fn text(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, flow());
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// Returns a one-line text look that ends in an ellipsis when it does not fit.
pub fn label_look(words: &str, font: peebify_ui::text::Font, color: Color) -> TextLook {
    let mut look = label(words, font, color);
    look.trim = Trim::Ellipsis;
    look
}

// Returns a text look that wraps with relaxed line spacing.
pub fn drawer_wrapped(words: &str, size: f32, color: Color) -> TextLook {
    let mut look = label(words, super::sans(size, 400), color);
    (look.wrap, look.line_height) = (Some(WRAPS), RELAXED);
    look
}

// Adds a wrapping text node that may shrink below its text's width.
pub fn wrapping(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = text(scene, parent, look);
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// ------------ Cards ------------
// A section is a row of glass cards that wraps when the game is narrow. Each card has a head (its title and what sits
// beside it) and a body that scrolls inside the card once the card reaches the room under the bar.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub node: NodeId,
    pub head: NodeId,
    pub scroll: NodeId,
    pub body: NodeId,
    basis: f32,
    grow: f32,
}

// Returns a card's style with its basis and growth, capped at the given height.
fn card_style(basis: f32, grow: f32, most: f32) -> Style {
    Style {
        direction: Direction::Column,
        basis: Dim::Px(basis),
        grow,
        shrink: 1.0,
        min: (Dim::Px(CARD_LEAST), Dim::Auto),
        max: (Dim::Auto, Dim::Px(most.max(CARD_SHORTEST))),
        padding: Edges { top: CARD_PAD, ..Edges::all(0.0) },
        ..flow()
    }
}

impl Card {
    // Plants a glass card with its head and a scrolling body.
    pub fn plant(scene: &mut Scene, parent: NodeId, basis: f32, grow: f32, most: f32) -> Card {
        let node = scene.add(parent, Content::Box(card_look()));
        scene.set_style(node, card_style(basis, grow, most));
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        let head = scene.add(node, Content::Group);
        let padding = Edges { top: 0.0, right: CARD_PAD, bottom: 0.0, left: CARD_PAD };
        let least = (Dim::Auto, Dim::Px(HEAD_LEAST));
        let row = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), padding, min: least, ..flow() };
        scene.set_style(head, Style { shrink: 0.0, ..row });
        let scroll = scene.add(node, Content::Scroll(SCROLL));
        let margin = Edges { top: Dim::Px(CARD_GAP), ..Edges::all(Dim::Px(0.0)) };
        let room = (Dim::Auto, Dim::Px(0.0));
        let fill = Style { direction: Direction::Column, grow: 1.0, shrink: 1.0, min: room, margin, ..flow() };
        scene.set_style(scroll, fill);
        let body = scene.add(scroll, Content::Group);
        let padding = Edges { top: 0.0, right: CARD_PAD, bottom: CARD_PAD, left: CARD_PAD };
        let column = Style { direction: Direction::Column, gap: (0.0, CARD_GAP), padding, shrink: 0.0, ..flow() };
        scene.set_style(body, column);
        Card { node, head, scroll, body, basis, grow }
    }

    // Caps the card at a new height, keeping its basis and growth.
    pub fn fit(&self, scene: &mut Scene, most: f32) {
        scene.set_style(self.node, card_style(self.basis, self.grow, most));
    }
}

// Adds the centred, wrapping row a section's cards sit in.
pub fn row_of_cards(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let style = Style {
        wrap: true,
        justify: Align::Center,
        align: Align::Start,
        gap: (ROW_GAP, ROW_GAP),
        size: (Dim::Pct(100.0), Dim::Auto),
        max: (Dim::Px(ROW_MOST), Dim::Auto),
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds an empty card title that may shrink with an ellipsis.
pub fn heading(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = text(scene, parent, label_look("", super::sans(14.0, 500), white(1.0)));
    scene.set_style(node, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Writes a card title and marks it as a level two heading.
pub fn title(scene: &mut Scene, node: NodeId, words: &str) {
    scene.set_content(node, Content::Text(label_look(words, super::sans(14.0, 500), white(1.0))));
    scene.set_access(node, Access::new(Role::Heading(2), words));
}

// ------------ Rows ------------
// The rows inside a card's group box: a hairline above every row but the first, a title on the left and a control or
// key caps on the right. An action row is a button that lightens on hover, with an icon tile at its left.

// Returns a row's look, with a hairline above every row but the first.
fn row_look(first: bool, fill: Color) -> BoxLook {
    let sides = Sides { top: true, right: false, bottom: false, left: false };
    let border = (!first).then_some(Border { width: 1.0, color: RULE, sides, dashed: false });
    BoxLook { fill: Fill::Solid(fill), border, ..BoxLook::default() }
}

// Adds a card row with its title on the left and its control on the right.
pub fn row(scene: &mut Scene, parent: NodeId, first: bool, padding: Edges<f32>) -> NodeId {
    let node = scene.add(parent, Content::Box(row_look(first, CLEAR)));
    scene.set_style(node, Style { align: Align::Center, justify: Align::Between, gap: (14.0, 0.0), padding, ..flow() });
    node
}

// Resets a row's look, lightening it on hover when it can be pressed.
pub fn ruled(scene: &mut Scene, node: NodeId, first: bool, pressed: bool) {
    scene.set_content(node, Content::Box(row_look(first, CLEAR)));
    if pressed {
        scene.set_states(node, lit(&row_look(first, CLEAR), row_look(first, white(0.05)), None));
    }
}

// Makes a row pressable and gives it its hover look.
pub fn press_row(scene: &mut Scene, node: NodeId, first: bool) {
    scene.set_input(node, pressable(Focus::Stop, false));
    ruled(scene, node, first, true);
}

// Adds a row's title, which takes the room the control leaves.
pub fn row_title(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = text(scene, parent, label("", super::sans(14.0, 500), white(1.0)));
    scene.set_style(node, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Adds an icon tile to a row and returns the icon node.
pub fn tile(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], color: Color) -> NodeId {
    let tile = scene.add(parent, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
    let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
    scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    scene.set_input(tile, Input { hit: Hit::None, ..Input::default() });
    plant_icon(scene, tile, Icon { shape, size: 16.0, spin: false }, color)
}

// ------------ The Tree ------------
// Back to front: the veil over the whole game, then the bar and the area the section's cards sit in.
// That area scrolls when the cards wrap past the window, and the toasts get a layer of their own above the viewer.

pub struct Tree {
    pub shell: NodeId,
    pub veil: NodeId,
    pub stage: NodeId,
    pub title: NodeId,
    pub line: NodeId,
    pub sections: SegmentedControl,
    pub close: IconButton,
    pub area: NodeId,
    pub body: NodeId,
    pub toasts: ToastLayer,
}

// Returns the bar's close button props with its label and tooltip.
pub fn close_props() -> IconButtonProps {
    let look = IconLook {
        side: 28.0,
        radius: RADIUS_TILE,
        fill: CLEAR,
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.7), hover: white(1.0) },
        press_scale: None,
    };
    IconButtonProps {
        label: t("overlay.app.closeOverlay"),
        tip: Some(t("overlay.app.closeTitle")),
        placement: Placement::Bottom,
        icon: Some(Icon { shape: X, size: 14.0, spin: false }),
        look,
        ..IconButtonProps::default()
    }
}

// Guesses the room the cards get from the window's height before the area is measured.
pub fn room_guess(cx: &mut Cx) -> f32 {
    room_in(window::client(cx.ui, cx.window).h - ABOVE_CARDS)
}

// Returns the room the cards get in an area of the given height.
pub fn room_in(area: f32) -> f32 {
    area - SIDE
}

// Adds a plain group node with the given style.
fn group(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, style);
    node
}

impl Tree {
    // Plants the veil, the bar with the game and its controls, the scrolling cards area and the toasts.
    pub fn plant(cx: &mut Cx, root: NodeId, toast_root: NodeId) -> Option<Tree> {
        let scene = cx.scene()?;
        let shell = group(scene, root, filled());
        let veil = scene.add(shell, Content::Box(BoxLook { fill: super::game_veil(), ..BoxLook::default() }));
        scene.set_style(veil, filled());
        scene.set_input(veil, Input { hit: Hit::Box, ..Input::default() });
        let inset = Edges { top: Dim::Px(BAR_TOP), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { top: 0.0, right: SIDE, bottom: 0.0, left: SIDE };
        let column = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, BAR_GAP), padding, ..filled() };
        let stage = group(scene, shell, Style { inset, ..column });
        let bar = scene.add(stage, Content::Box(card_look()));
        let padding = Edges { top: 8.0, right: 10.0, bottom: 8.0, left: 12.0 };
        let most = (Dim::Pct(100.0), Dim::Auto);
        scene.set_style(bar, Style { align: Align::Center, gap: (14.0, 0.0), padding, max: most, shrink: 0.0, ..flow() });
        scene.set_input(bar, Input { hit: Hit::Box, ..Input::default() });
        let logo = assets::source("/icons/app.png").map(|source| ImageLook {
            fit: Fit::Contain,
            radius: Corners::all(RADIUS_TILE),
            ..ImageLook::of(source)
        });
        let logo = scene.add(bar, logo.map_or(Content::Group, Content::Image));
        scene.set_style(logo, Style { size: (Dim::Px(LOGO), Dim::Px(LOGO)), shrink: 0.0, ..flow() });
        let names = Style {
            direction: Direction::Column,
            gap: (0.0, 2.0),
            shrink: 1.0,
            min: (Dim::Px(0.0), Dim::Auto),
            ..flow()
        };
        let names = group(scene, bar, names);
        let title = text(scene, names, label_look("", super::sans(13.5, 600), white(1.0)));
        let line = text(scene, names, label_look("", super::sans(11.5, 500), white(0.55)));
        let margin = Edges { left: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        let switch_at = group(scene, bar, Style { margin, shrink: 0.0, ..flow() });
        let close_at = group(scene, bar, Style { shrink: 0.0, ..flow() });
        let area = scene.add(stage, Content::Scroll(SCROLL));
        let fill = Style { grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), align_self: Some(Align::Stretch), ..flow() };
        scene.set_style(area, Style { direction: Direction::Column, ..fill });
        scene.watch_size(area, true);
        let padding = Edges { bottom: SIDE, ..Edges::all(0.0) };
        let centred = Style { direction: Direction::Column, align: Align::Center, padding, shrink: 0.0, ..flow() };
        let body = group(scene, area, centred);
        let sections = SegmentedControl::plant(cx, switch_at, SegmentProps::default());
        let close = IconButton::plant(cx, close_at, close_props());
        let toasts = ToastLayer::plant(cx, toast_root, true);
        Some(Tree { shell, veil, stage, title, line, sections, close, area, body, toasts })
    }

    // Removes the section switch and the close button.
    pub fn remove(self, cx: &mut Cx) {
        self.sections.remove(cx);
        self.close.remove(cx);
    }
}

// ------------ The Crash Card ------------
// When a section cannot be built the overlay gives way to one glass card under where the bar was: the error is in
// the log, Reload builds the overlay again and Close (or Escape) closes it.

pub struct Crash {
    pub node: NodeId,
    pub reload: ActionButton,
    pub close: ActionButton,
}

impl Crash {
    // Plants the crash card with its title, body and Reload and Close buttons.
    pub fn plant(cx: &mut Cx, root: NodeId) -> Option<Crash> {
        let width = window::client(cx.ui, cx.window).w * CRASH_ROOM;
        let scene = cx.scene()?;
        let padding = Edges { top: BAR_TOP, ..Edges::all(0.0) };
        let node = group(scene, root, Style { direction: Direction::Column, align: Align::Center, padding, ..filled() });
        let card = scene.add(node, Content::Box(card_look()));
        let style = Style {
            direction: Direction::Column,
            size: (Dim::Px(CRASH_WIDTH), Dim::Auto),
            max: (Dim::Px(width), Dim::Auto),
            gap: (0.0, 16.0),
            padding: Edges::all(22.0),
            ..flow()
        };
        scene.set_style(card, style);
        scene.set_input(card, Input { hit: Hit::Box, ..Input::default() });
        text(scene, card, label(&t("overlay.crash.title"), super::sans(15.0, 600), white(1.0)));
        text(scene, card, drawer_wrapped(&t("overlay.crash.body"), 12.5, white(0.6)));
        let row = group(scene, card, Style { gap: (8.0, 0.0), ..flow() });
        let button = |key: &str| ButtonProps { label: t(key), size: Size::Compact, ..ButtonProps::default() };
        let reload = ActionButton::plant(cx, row, button("overlay.crash.reload"));
        let close = ActionButton::plant(cx, row, button("common.close"));
        Some(Crash { node, reload, close })
    }

    // Removes the crash card and its buttons.
    pub fn remove(self, cx: &mut Cx) {
        self.reload.remove(cx);
        self.close.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Overlay Captures ------------
// The overlay's Capture section: the left card takes a screenshot, starts and stops a recording and puts the
// microphone in clips or takes it out; the right card holds the captures (below).

const PENDING_TIMEOUT: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(1);
const TRACKS_DEFAULT: &str = "desktop";
const SHOT_KEY: &str = "overlayShotHotkey";
const REC_KEY: &str = "overlayRecHotkey";
const REPLAY_KEY: &str = "overlayReplayHotkey";
const QUALITY_KEY: &str = "overlayRecQuality";
const QUALITIES: [&str; 3] = ["efficient", "balanced", "high"];
const MIC_TRACK: &str = "mic";
const FAINT: Color = white(0.55);
const TILE_INK: Color = white(0.7);

// Returns the store changes the Capture section redraws on.
pub fn captures_reads() -> Changed {
    Changed::OVERLAY | Changed::SETTINGS | Changed::LANGUAGE | library_reads()
}

// ------------ Rules ------------
// The comma list the audio tracks setting keeps, the record row's words and its clock, as the web had them.

// Splits a comma list into its trimmed, non-empty parts.
pub fn csv(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

// Returns the audio tracks chosen in the settings, desktop and microphone by default.
fn selected_tracks(stores: &Stores) -> Vec<String> {
    csv(stores.settings.values.get("overlayAudioTracks").map_or(TRACKS_DEFAULT, String::as_str))
}

// Rounds half up the way JavaScript's Math.round does.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

// Returns how long a recording has run as a clock, 0:00 when it has not started.
pub fn elapsed(since: f64, now: f64) -> String {
    let tick = if since > 0.0 { js_round((now - since) / 1000.0).max(0.0) } else { 0.0 };
    let shown = fmt_duration(Some(tick * 1000.0));
    if shown.is_empty() {
        "0:00".to_string()
    } else {
        shown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Starting,
    Stopping,
}

// Returns the record row's words: starting, saving, stop with the clock, or start.
pub fn record_words(pending: Option<Pending>, recording: bool, clock: &str) -> String {
    match (pending, recording) {
        (Some(Pending::Starting), _) => t("overlay.captures.starting"),
        (Some(Pending::Stopping), _) => t("overlay.captures.saving"),
        (None, true) => rich("overlay.captures.stopRecording", &[])
            .into_iter()
            .map(|piece| match piece {
                Piece::Timer => clock.to_string(),
                Piece::Text(words) | Piece::Chip(words) | Piece::ScreenReaderOnly(words) => words,
            })
            .collect(),
        (None, false) => t("overlay.captures.startRecording"),
    }
}

// ------------ Small Pieces ------------
// What the section keeps from the backend's replies until its next update, and a cache that sets a text or a slot's
// display only when it changes.

#[derive(Default)]
struct Inbox {
    support: Option<CaptureSupport>,
    shot: Option<Option<String>>,
    record: Option<String>,
    reopened: bool,
}

type Shared = Rc<RefCell<Inbox>>;

// Writes a backend reply into the section's inbox and marks the overlay changed so it is read.
fn post(cx: &mut Cx, inbox: &Shared, write: impl FnOnce(&mut Inbox)) {
    if let Ok(mut kept) = inbox.try_borrow_mut() {
        write(&mut kept);
    }
    cx.stores.changed.insert(Changed::OVERLAY);
}

#[derive(Default)]
struct CaptureSaid {
    texts: Vec<(NodeId, TextLook)>,
    shown: Vec<(NodeId, bool)>,
}

impl CaptureSaid {
    // Sets a node's text only when it differs from what was set last.
    fn put(&mut self, scene: &mut Scene, node: NodeId, look: TextLook) {
        match self.texts.iter_mut().find(|(at, _)| *at == node) {
            Some((_, kept)) if *kept == look => return,
            Some((_, kept)) => *kept = look.clone(),
            None => self.texts.push((node, look.clone())),
        }
        scene.set_content(node, Content::Text(look));
    }

    // Shows or hides a node only when that differs from what was set last.
    fn show(&mut self, scene: &mut Scene, node: NodeId, on: bool, style: Style) {
        match self.shown.iter_mut().find(|(at, _)| *at == node) {
            Some((_, kept)) if *kept == on => return,
            Some((_, kept)) => *kept = on,
            None => self.shown.push((node, on)),
        }
        let display = if on { Display::Flex } else { Display::None };
        scene.set_style(node, Style { display, ..style });
    }
}

// Returns a column style with the given gap between children.
fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Returns a style that lets the node shrink below its text's width.
fn narrow() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// ------------ The Notice ------------
// The section's one notice under its rows, red for an error or amber with a warning mark, until it is dismissed or
// replaced.

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureNotice {
    pub text: String,
    pub warning: bool,
}

// Returns the colour with its opacity replaced.
fn tinted(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

// Returns the notice's dismiss button props, tinted in the notice's tone.
fn dismiss_props(tone: Color) -> IconButtonProps {
    let look = IconLook {
        side: 26.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.08),
        ink: Ink { rest: tinted(tone, 0.7), hover: tone },
        press_scale: None,
    };
    let icon = Some(Icon { shape: X, size: 14.0, spin: false });
    IconButtonProps { label: t("common.dismiss"), icon, look, ..IconButtonProps::default() }
}

// Plants a notice, amber with a warning mark or red for an error, and returns it with its dismiss button.
fn plant_notice(cx: &mut Cx, parent: NodeId, notice: &CaptureNotice) -> Option<(NodeId, IconButton)> {
    let (tone, ink) = if notice.warning { (AMBER, WARNING) } else { (RED, DANGER_SOFT) };
    let scene = cx.scene()?;
    let node = scene.add(parent, Content::Box(plate(tinted(tone, 0.08), Some((tinted(tone, 0.3), false)), RADIUS_UI)));
    let padding = Edges { top: 12.0, right: 14.0, bottom: 12.0, left: 14.0 };
    scene.set_style(node, Style { align: Align::Start, gap: (12.0, 0.0), padding, ..flow() });
    let role = if notice.warning { Role::Status } else { Role::Alert };
    scene.set_access(node, Access::new(role, &notice.text));
    if notice.warning {
        let glyph = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 16.0, spin: false }, ink);
        let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(glyph, Style { size: (Dim::Px(16.0), Dim::Px(16.0)), margin, shrink: 0.0, ..flow() });
    }
    let words = wrapping(scene, node, drawer_wrapped(&notice.text, 12.5, ink));
    scene.set_style(words, Style { grow: 1.0, shrink: 1.0, ..narrow() });
    let edge = scene.add(node, Content::Group);
    let margin = Edges { top: Dim::Px(-4.0), right: Dim::Px(-6.0), bottom: Dim::Px(-4.0), left: Dim::Px(0.0) };
    scene.set_style(edge, Style { margin, shrink: 0.0, ..flow() });
    Some((node, IconButton::plant(cx, edge, dismiss_props(ink))))
}

// ------------ Action Rows ------------
// A row that is a button: its icon tile, what pressing it does, and its shortcut as key caps at the right. While a
// recording runs its words turn red and its mark pulses; a row that is waiting is held back.

struct ActionRow {
    node: NodeId,
    icon: NodeId,
    title: NodeId,
    keys_at: NodeId,
    keys: Option<Keys>,
    said: Option<(String, bool)>,
    enabled: bool,
    pulsing: bool,
}

impl ActionRow {
    // Plants a pressable action row with its icon tile, title and room for shortcut key caps.
    fn plant(scene: &mut Scene, parent: NodeId, first: bool, shape: &'static [&'static str], tint: Color) -> ActionRow {
        let node = row(scene, parent, first, ACTION_PAD);
        press_row(scene, node, first);
        let icon = tile(scene, node, shape, tint);
        let title = row_title(scene, node);
        let keys_at = scene.add(node, Content::Group);
        scene.set_style(keys_at, Style { shrink: 0.0, ..flow() });
        scene.set_input(keys_at, Input { hit: Hit::None, ..Input::default() });
        ActionRow { node, icon, title, keys_at, keys: None, said: None, enabled: true, pulsing: false }
    }

    // Sets the row's words, red while recording, and its shortcut caps, redrawing only what changed.
    fn dress(&mut self, cx: &mut Cx, words: &str, red: bool, accelerator: &str) {
        match (accelerator.is_empty(), self.keys.as_mut()) {
            (true, Some(_)) => {
                if let Some(gone) = self.keys.take() {
                    gone.remove(cx);
                }
            }
            (false, Some(shown)) => shown.set(cx, KeysProps { accelerator: accelerator.to_string(), compact: true }),
            (false, None) => {
                let props = KeysProps { accelerator: accelerator.to_string(), compact: true };
                self.keys = Some(Keys::plant(cx, self.keys_at, props));
            }
            (true, None) => {}
        }
        let said = (words.to_string(), red);
        if self.said.as_ref() == Some(&said) {
            return;
        }
        if let Some(scene) = cx.scene() {
            let color = if red { DANGER_SOFT } else { white(1.0) };
            scene.set_content(self.title, Content::Text(label(words, super::sans(14.0, 500), color)));
            scene.set_access(self.node, Access::new(Role::Button, words));
        }
        self.said = Some(said);
    }

    // Holds the row back or lets it be pressed again, dimming it while held.
    fn enable(&mut self, scene: &mut Scene, on: bool) {
        if self.enabled == on {
            return;
        }
        self.enabled = on;
        scene.set_input(self.node, Input { disabled: false, inert: !on, ..pressable(Focus::Stop, !on) });
        scene.set(self.node, Property::Opacity, if on { 1.0 } else { 0.6 });
    }

    // Starts or stops the pulse of the row's icon.
    fn pulse(&mut self, scene: &mut Scene, on: bool) {
        if self.pulsing == on {
            return;
        }
        self.pulsing = on;
        scene.stop(self.icon, Property::Opacity);
        scene.set(self.icon, Property::Opacity, 1.0);
        if on {
            pulse(scene, self.icon);
        }
    }

    // Tells whether the row was activated by the event while it can be pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.enabled && activated(cx, self.node, event)
    }
}

// ------------ The Section ------------

pub struct OverlayCaptures {
    title: NodeId,
    note: NodeId,
    main: NodeId,
    shot: ActionRow,
    record: ActionRow,
    foundation: NodeId,
    mic_title: NodeId,
    mic: Toggle,
    quality_title: NodeId,
    quality: SegmentedControl,
    replay_title: NodeId,
    replay: Toggle,
    save_at: NodeId,
    save: ActionRow,
    notice_at: NodeId,
    notice: Option<(CaptureNotice, NodeId, IconButton)>,
    told: Option<CaptureNotice>,
    library: CaptureLibrary,
    said: CaptureSaid,
    inbox: Shared,
    support: Option<CaptureSupport>,
    shooting: bool,
    pending: Option<Pending>,
    pending_timer: Option<(u32, Pending)>,
    tick: Option<u32>,
    phase: RecordPhase,
    opened: bool,
}

impl OverlayCaptures {
    // Plants the Capture section's rows, microphone switch, notice slot and library, then loads its data.
    pub fn plant(cx: &mut Cx, room: Room, props: &PanelProps) -> Result<OverlayCaptures, String> {
        let gone = || "the overlay's scene is gone".to_string();
        let card = room.left;
        let scene = cx.scene().ok_or_else(gone)?;
        let title = heading(scene, card.head);
        let note = wrapping(scene, card.body, drawer_wrapped("", 13.0, FAINT));
        let main = scene.add(card.body, Content::Group);
        scene.set_style(main, column(14.0));
        let actions = GroupBox::plant(cx, main, BoxProps::default()).node;
        let scene = cx.scene().ok_or_else(gone)?;
        let shot = ActionRow::plant(scene, actions, true, CAMERA, TILE_INK);
        let record = ActionRow::plant(scene, actions, false, CIRCLE_DOT, DANGER_SOFT);
        let foundation = wrapping(scene, main, drawer_wrapped("", 12.0, FAINT));
        let audio = GroupBox::plant(cx, main, BoxProps::default()).node;
        let scene = cx.scene().ok_or_else(gone)?;
        let mic_row = row(scene, audio, true, ACTION_PAD);
        tile(scene, mic_row, MIC, TILE_INK);
        let mic_title = row_title(scene, mic_row);
        let quality_row = row(scene, audio, false, ACTION_PAD);
        tile(scene, quality_row, GAUGE, TILE_INK);
        let quality_title = row_title(scene, quality_row);
        let mic = Toggle::plant(cx, mic_row, ToggleProps::default());
        let quality = SegmentedControl::plant(cx, quality_row, SegmentProps::default());
        let replays = GroupBox::plant(cx, main, BoxProps::default()).node;
        let scene = cx.scene().ok_or_else(gone)?;
        let replay_row = row(scene, replays, true, ACTION_PAD);
        tile(scene, replay_row, HISTORY, TILE_INK);
        let replay_title = row_title(scene, replay_row);
        let save_at = scene.add(replays, Content::Group);
        scene.set_style(save_at, column(0.0));
        let save = ActionRow::plant(scene, save_at, false, ROTATE_CCW, TILE_INK);
        let notice_at = scene.add(card.body, Content::Group);
        scene.set_style(notice_at, Style { display: Display::None, ..column(0.0) });
        let replay = Toggle::plant(cx, replay_row, ToggleProps::default());
        let library = CaptureLibrary::plant(cx, room.right, props).ok_or_else(gone)?;
        let mut captures = OverlayCaptures {
            title,
            note,
            main,
            shot,
            record,
            foundation,
            mic_title,
            mic,
            quality_title,
            quality,
            replay_title,
            replay,
            save_at,
            save,
            notice_at,
            notice: None,
            told: None,
            library,
            said: CaptureSaid::default(),
            inbox: Rc::default(),
            support: None,
            shooting: false,
            pending: None,
            pending_timer: None,
            tick: None,
            phase: cx.stores.overlay.record.clone(),
            opened: cx.stores.overlay.shown,
        };
        let inbox = captures.inbox.clone();
        get_capture_support(cx, move |cx, _, support| post(cx, &inbox, |kept| kept.support = Some(support)));
        store::load(cx);
        store::reload_config(cx);
        store::reload_status(cx);
        store::hydrate_customization(cx, |_, _| {});
        captures.dress(cx);
        Ok(captures)
    }

    // Hands new props on to the capture library.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        self.library.set(cx, props);
    }

    // Takes backend replies and store changes, then redraws the section.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(captures_reads()) {
            return;
        }
        self.drain(cx);
        self.follow_open(cx);
        self.follow_record(cx);
        if let Some(text) = self.library.update(cx, changed) {
            self.tell(cx, Some(CaptureNotice { text, warning: false }));
        }
        self.dress(cx);
    }

    // Removes the capture library and the notice's dismiss button.
    pub fn remove(mut self, cx: &mut Cx) {
        self.library.remove(cx);
        if let Some((_, _, dismiss)) = self.notice.take() {
            dismiss.remove(cx);
        }
    }

    // ------------ Following The Backend ------------
    // A recording that began while the overlay was closed clears what the section was waiting for.
    // Each record event moves the record row and may leave a notice: audio warnings, a stop reason or a failure.

    // Applies the replies kept in the inbox: support, screenshot and record results, a reopened recording.
    fn drain(&mut self, cx: &mut Cx) {
        let inbox = match self.inbox.try_borrow_mut() {
            Ok(mut inbox) => std::mem::take(&mut *inbox),
            Err(_) => return,
        };
        if let Some(support) = inbox.support {
            self.support = Some(support);
        }
        if let Some(failed) = inbox.shot {
            self.shooting = false;
            if let Some(text) = failed {
                self.tell(cx, Some(CaptureNotice { text, warning: false }));
            }
        }
        if let Some(text) = inbox.record {
            self.pending = None;
            self.tell(cx, Some(CaptureNotice { text, warning: false }));
        }
        if inbox.reopened {
            self.tell(cx, None);
            self.pending = None;
        }
    }

    // Reloads captures, config and icons when the overlay opens and checks for a recording begun meanwhile.
    fn follow_open(&mut self, cx: &mut Cx) {
        let shown = cx.stores.overlay.shown;
        if shown == self.opened {
            return;
        }
        self.opened = shown;
        if !shown {
            return;
        }
        store::load(cx);
        store::reload_config(cx);
        store::hydrate_customization(cx, |_, _| {});
        let seen = cx.stores.overlay.status.as_ref().and_then(|status| status.recording_since_ms);
        let inbox = self.inbox.clone();
        get_overlay_status(cx, move |cx, _, status| {
            let fresh = status.as_ref().is_some_and(|status| status.recording && status.recording_since_ms != seen);
            store::set_status(cx.stores, status);
            if fresh {
                post(cx, &inbox, |kept| kept.reopened = true);
            }
        });
    }

    // Follows the record phase, leaving warnings or errors as a notice and reading the status again.
    fn follow_record(&mut self, cx: &mut Cx) {
        let phase = cx.stores.overlay.record.clone();
        if phase == self.phase {
            return;
        }
        self.phase = phase.clone();
        match phase {
            RecordPhase::Starting => {
                self.pending = Some(Pending::Starting);
                return;
            }
            RecordPhase::Recording { audio_warnings } => {
                let text = audio_warnings.join(" ");
                self.tell(cx, (!audio_warnings.is_empty()).then_some(CaptureNotice { text, warning: true }));
            }
            RecordPhase::Idle { reason: Some(text) } => self.tell(cx, Some(CaptureNotice { text, warning: true })),
            RecordPhase::Failed(text) => self.tell(cx, Some(CaptureNotice { text, warning: false })),
            RecordPhase::Idle { reason: None } => {}
        }
        self.pending = None;
        store::reload_status(cx);
    }

    // Tells whether a recording runs and since when, zero when unknown.
    fn recording(cx: &Cx) -> (bool, f64) {
        let status = cx.stores.overlay.status.as_ref();
        let recording = status.is_some_and(|status| status.recording);
        (recording, status.and_then(|status| status.recording_since_ms).unwrap_or(0.0))
    }

    // Starts or drops the waiting timeout and the clock's one second tick as the state needs.
    fn arm(&mut self, cx: &mut Cx, recording: bool, since: f64) {
        match (self.pending, self.pending_timer) {
            (Some(now), kept) if kept.is_none_or(|(_, was)| was != now) => {
                self.pending_timer = Some((cx.timer(PENDING_TIMEOUT), now));
            }
            (None, Some(_)) => self.pending_timer = None,
            _ => {}
        }
        match (recording && since > 0.0, self.tick) {
            (true, None) => self.tick = Some(cx.timer(TICK)),
            (false, Some(_)) => self.tick = None,
            _ => {}
        }
    }

    // Replaces the section's notice, or clears it when given nothing.
    fn tell(&mut self, cx: &mut Cx, notice: Option<CaptureNotice>) {
        self.told = notice;
        if self.notice.as_ref().map(|(notice, _, _)| notice) == self.told.as_ref() {
            return;
        }
        if let Some((_, node, dismiss)) = self.notice.take() {
            dismiss.remove(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(node);
            }
        }
        let planted =
            self.told.clone().and_then(|told| plant_notice(cx, self.notice_at, &told).map(|(node, x)| (told, node, x)));
        let display = if planted.is_some() { Display::Flex } else { Display::None };
        if let Some(scene) = cx.scene() {
            scene.set_style(self.notice_at, Style { display, ..column(0.0) });
        }
        self.notice = planted;
    }

    // ------------ Drawing ------------
    // Everything is worked out again from the stores and drawn where it changed; with no capture support only the
    // line saying so shows.

    // Redraws the rows, shortcuts, microphone switch and support lines from the stores.
    fn dress(&mut self, cx: &mut Cx) {
        let (recording, since) = Self::recording(cx);
        self.arm(cx, recording, since);
        let config = cx.stores.overlay.config.clone().unwrap_or_default();
        let accelerator = |id: &str| {
            config.hotkeys.iter().find(|hotkey| hotkey.id == id).map_or_else(String::new, |hotkey| hotkey.accelerator.clone())
        };
        let (shot_keys, rec_keys, replay_keys) = (accelerator(SHOT_KEY), accelerator(REC_KEY), accelerator(REPLAY_KEY));
        let support = self.support.unwrap_or(CaptureSupport { supported: true, recording_supported: true });
        let unsupported = self.support.is_some_and(|support| !support.supported);
        let mic_on = selected_tracks(cx.stores).iter().any(|track| track == MIC_TRACK);
        let mic_usable = config.audio_tracks.iter().find(|track| track.id == MIC_TRACK).is_none_or(|track| track.available);
        let mic_words = t("overlay.captures.micInClips");
        let aria = Some(mic_words.clone());
        self.mic.set(cx, ToggleProps { checked: mic_on, disabled: !mic_usable, aria, compact: false });
        let quality = cx.stores.settings.values.get(QUALITY_KEY).cloned().unwrap_or_else(|| "balanced".to_string());
        let options = QUALITIES
            .iter()
            .map(|id| (id.to_string(), t(&format!("settings.items.overlayRecQuality.options.{id}"))))
            .collect();
        let quality_words = t("overlay.captures.clipQuality");
        let aria = Some(quality_words.clone());
        self.quality.set(cx, SegmentProps { options, value: quality, aria, compact: true, ..SegmentProps::default() });
        let replay_words = t("overlay.captures.instantReplay");
        let (replay_on, replay_game) = (config.instant_replay, config.replay_game.is_some());
        let usable = replay_game && support.recording_supported;
        let aria = Some(replay_words.clone());
        self.replay.set(cx, ToggleProps { checked: replay_on, disabled: !usable, aria, compact: false });
        self.save.dress(cx, &t("overlay.captures.saveReplay"), false, &replay_keys);
        let shooting = if self.shooting { "overlay.captures.takingScreenshot" } else { "overlay.captures.takeScreenshot" };
        self.shot.dress(cx, &t(shooting), false, &shot_keys);
        let words = record_words(self.pending, recording, &elapsed(since, now_ms()));
        self.record.dress(cx, &words, recording, &rec_keys);
        let Some(scene) = cx.scene() else {
            return;
        };
        title(scene, self.title, &t("overlay.app.capture"));
        self.shot.enable(scene, !self.shooting);
        self.record.enable(scene, self.pending.is_none() && (support.recording_supported || recording));
        self.record.pulse(scene, recording);
        let said = &mut self.said;
        said.put(scene, self.note, drawer_wrapped(&t("overlay.captures.unsupported"), 13.0, FAINT));
        said.show(scene, self.note, unsupported, narrow());
        said.show(scene, self.main, !unsupported, column(14.0));
        said.put(scene, self.foundation, drawer_wrapped(&t("overlay.captures.needsMediaFoundation"), 12.0, FAINT));
        said.show(scene, self.foundation, !support.recording_supported, narrow());
        said.put(scene, self.mic_title, label(&mic_words, super::sans(14.0, 500), white(1.0)));
        said.put(scene, self.quality_title, label(&quality_words, super::sans(14.0, 500), white(1.0)));
        said.put(scene, self.replay_title, label(&replay_words, super::sans(14.0, 500), white(1.0)));
        said.show(scene, self.save_at, replay_on && usable, column(0.0));
    }

    // ------------ Input ------------
    // The captures card and its viewer hear every event first. The rows start their work and wait for the backend;
    // the microphone switch adds the microphone to the audio tracks setting or takes it out.

    // Handles the library, timers, notice, rows and microphone switch, telling whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.library.event(cx, event) {
            return true;
        }
        if let Event::Timer(id) = event {
            return self.timed(cx, *id);
        }
        if self.notice.as_mut().is_some_and(|(_, _, dismiss)| dismiss.event(cx, event).is_some()) {
            self.tell(cx, None);
            return true;
        }
        if self.shot.event(cx, event) {
            self.screenshot(cx);
            return true;
        }
        if self.record.event(cx, event) {
            self.toggle_recording(cx);
            return true;
        }
        if self.mic.event(cx, event).is_some() {
            let next = toggled_audio_tracks(&selected_tracks(cx.stores), MIC_TRACK).join(",");
            store::set(cx, "overlayAudioTracks", &next);
            return true;
        }
        if let Some(quality) = self.quality.event(cx, event) {
            store::set(cx, QUALITY_KEY, &quality);
            return true;
        }
        if self.replay.event(cx, event).is_some() {
            self.toggle_replay(cx);
            return true;
        }
        if self.save.event(cx, event) {
            ipc::call(cx, "overlay-save-replay", Vec::new(), |_, _, _| {});
            return true;
        }
        false
    }

    // Handles the waiting timeout and the clock tick, telling whether the timer was one of them.
    fn timed(&mut self, cx: &mut Cx, id: u32) -> bool {
        if self.pending_timer.is_some_and(|(timer, _)| timer == id) {
            (self.pending, self.pending_timer) = (None, None);
            store::reload_status(cx);
            self.dress(cx);
            return true;
        }
        if self.tick == Some(id) {
            self.tick = None;
            self.dress(cx);
            return true;
        }
        false
    }

    // Takes a screenshot through the backend, ignored while one is being taken.
    fn screenshot(&mut self, cx: &mut Cx) {
        if self.shooting {
            return;
        }
        self.shooting = true;
        self.tell(cx, None);
        self.dress(cx);
        let inbox = self.inbox.clone();
        ipc::call(cx, "overlay-screenshot", Vec::new(), move |cx, _, reply| {
            let failed = reply.failed().then(|| reply.error_or("overlay.captures.screenshotFailed"));
            post(cx, &inbox, |kept| kept.shot = Some(failed));
        });
    }

    // Turns instant replay on or off for the game the overlay is attached to, showing the change at once.
    fn toggle_replay(&mut self, cx: &mut Cx) {
        let Some(config) = cx.stores.overlay.config.as_mut() else {
            return;
        };
        let Some(game) = config.replay_game.clone() else {
            return;
        };
        config.instant_replay = !config.instant_replay;
        let on = config.instant_replay;
        cx.stores.changed.insert(Changed::OVERLAY);
        self.dress(cx);
        let key = format!("games.{game}.instantReplay");
        ipc::set_config_value(cx, &key, serde_json::json!(on), |cx, _, _| store::reload_config(cx));
    }

    // Starts or stops a recording through the backend, ignored while one is pending.
    fn toggle_recording(&mut self, cx: &mut Cx) {
        if self.pending.is_some() {
            return;
        }
        let (recording, _) = Self::recording(cx);
        self.pending = Some(if recording { Pending::Stopping } else { Pending::Starting });
        self.dress(cx);
        let inbox = self.inbox.clone();
        ipc::call(cx, "overlay-record", Vec::new(), move |cx, _, reply| {
            if reply.failed() {
                let text = reply.error_or("overlay.captures.recordingStartFailed");
                post(cx, &inbox, |kept| kept.record = Some(text));
            }
        });
    }
}

// ------------ Overlay Capture Library ------------
// The right card of the overlay's Capture section: this session's captures of the game, or every capture.
// Newest first in the gallery's tiles, paged as the end nears; Delete asks by being pressed twice.

pub const PAGE: usize = 60;
const NEAR_MORE: f32 = 500.0;
const ARMED_FOR: Duration = Duration::from_secs(3);
const TILE_LEAST: f32 = 180.0;
const TILE_GAP: f32 = 12.0;

// Returns the store changes the capture library redraws on.
pub fn library_reads() -> Changed {
    Changed::MEDIA | Changed::CUSTOMIZATION | Changed::LANGUAGE | gallery::viewer_reads()
}

// ------------ Rules ------------
// Which captures each switch position lets through (this game's since its session started, or all of them), the page
// that holds the viewed one, and the capture shown after the viewed one is deleted.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Session,
    All,
}

const SCOPES: [(Scope, &str, &str); 2] =
    [(Scope::Session, "session", "overlay.captures.session"), (Scope::All, "all", "overlay.captures.all")];

// Returns every capture, or only this game's taken since its session started.
pub fn in_scope(items: &[MediaItem], scope: Scope, game: GameId, started_ms: Option<f64>) -> Vec<MediaItem> {
    let ours = |item: &&MediaItem| {
        item.game_id.as_deref() == Some(game.as_str()) && started_ms.is_none_or(|started| item.taken_at >= started)
    };
    match scope {
        Scope::All => items.to_vec(),
        Scope::Session => items.iter().filter(ours).cloned().collect(),
    }
}

// Returns a page limit large enough to include the viewed capture.
pub fn limit_for(shown: &[MediaItem], viewing: &str, limit: usize) -> usize {
    match shown.iter().position(|item| item.path == viewing) {
        Some(at) if at >= limit => (at / PAGE + 1) * PAGE,
        _ => limit,
    }
}

// Returns the capture to show after one is deleted, its neighbour when there is one.
pub fn after_delete(order: &[MediaItem], path: &str) -> Option<String> {
    let at = order.iter().position(|item| item.path == path);
    let near = at.and_then(|at| order.get(at + 1).or_else(|| at.checked_sub(1).and_then(|before| order.get(before))));
    near.or_else(|| order.iter().find(|item| item.path != path)).map(|item| item.path.clone())
}

// Returns the tile grid's style, hidden when there is nothing to show.
fn grid_style(shown: bool) -> Style {
    let display = if shown { Display::Grid } else { Display::None };
    Style { display, columns: Columns::Fill { min: TILE_LEAST }, gap: (TILE_GAP, TILE_GAP), ..flow() }
}

// ------------ The Library ------------
// The captures store reloads on a new or deleted capture, and the viewer takes every event first.
// A failed delete goes to the section's notice, or into the viewer while it is open.

#[derive(Default)]
struct Answers {
    deleted: Vec<(String, Option<String>)>,
}

pub struct CaptureLibrary {
    title: NodeId,
    scopes: SegmentedControl,
    empty: NodeId,
    grid: NodeId,
    scroller: NodeId,
    tiles: Vec<MediaTile>,
    scope: Scope,
    game: GameId,
    started_ms: Option<f64>,
    limit: usize,
    shown: Vec<MediaItem>,
    viewer: Option<MediaViewer>,
    viewing: Option<String>,
    viewed: usize,
    armed: AutoClear<String>,
    watch: ScrollWatch,
    answers: Rc<RefCell<Answers>>,
}

impl CaptureLibrary {
    // Plants the card's title, scope switch, empty line and tile grid for the game's session.
    pub fn plant(cx: &mut Cx, card: Card, props: &PanelProps) -> Option<CaptureLibrary> {
        let scene = cx.scene()?;
        let title = heading(scene, card.head);
        let empty = text(scene, card.body, label("", super::sans(13.0, 400), white(0.55)));
        let grid = scene.add(card.body, Content::Group);
        scene.set_style(grid, grid_style(false));
        scene.watch_size(grid, true);
        let scopes = SegmentedControl::plant(cx, card.head, SegmentProps::default());
        let mut library = CaptureLibrary {
            title,
            scopes,
            empty,
            grid,
            scroller: card.scroll,
            tiles: Vec::new(),
            scope: Scope::Session,
            game: props.game,
            started_ms: props.started_ms,
            limit: PAGE,
            shown: Vec::new(),
            viewer: None,
            viewing: None,
            viewed: 0,
            armed: AutoClear::default(),
            watch: ScrollWatch::default(),
            answers: Rc::default(),
        };
        library.dress(cx);
        Some(library)
    }

    // Starts again from the first page when the game or its session start changes.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        if (props.game, props.started_ms) == (self.game, self.started_ms) {
            return;
        }
        (self.game, self.started_ms, self.limit) = (props.game, props.started_ms, PAGE);
        self.dress(cx);
    }

    // Applies finished deletes and redraws on store changes, returning a delete error for the notice.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) -> Option<String> {
        let answers = self.answers.try_borrow_mut().map(|mut kept| std::mem::take(&mut *kept)).unwrap_or_default();
        let mut failed = None;
        for (path, error) in answers.deleted {
            failed = self.deleted_one(cx, path, error).or(failed);
        }
        if changed.meets(library_reads()) {
            self.dress(cx);
        }
        failed
    }

    // Stops the scroll watch and removes the viewer, the tiles and the scope switch.
    pub fn remove(mut self, cx: &mut Cx) {
        self.watch.stop(cx);
        self.close_viewer(cx);
        for tile in self.tiles.drain(..) {
            tile.remove(cx);
        }
        self.scopes.remove(cx);
    }

    // Handles a delete's answer, moving the viewer on or returning the error when no viewer can show it.
    fn deleted_one(&mut self, cx: &mut Cx, path: String, error: Option<String>) -> Option<String> {
        if let Some(error) = error {
            if self.viewing.is_none() {
                return Some(error);
            }
            if let Some(viewer) = self.viewer.as_mut() {
                viewer.tell(cx, Some(error));
            }
            return None;
        }
        if self.viewing.as_deref() == Some(path.as_str()) {
            self.viewing = after_delete(&self.shown, &path);
            if self.viewing.is_none() {
                self.close_viewer(cx);
            }
        }
        store::load(cx);
        None
    }

    // ------------ Drawing ------------

    // Redraws the switch, empty line and visible tiles from the captures in scope, then the viewer.
    fn dress(&mut self, cx: &mut Cx) {
        self.shown = in_scope(&cx.stores.media.items, self.scope, self.game, self.started_ms);
        if let Some(viewing) = self.viewing.as_deref() {
            self.limit = limit_for(&self.shown, viewing, self.limit);
        }
        let paged: Vec<MediaItem> = self.shown.iter().take(self.limit).cloned().collect();
        let icons = cx.stores.customization.game_icons.clone();
        let options = SCOPES.iter().map(|(_, value, key)| (value.to_string(), t(key))).collect();
        let value = SCOPES.iter().find(|(scope, ..)| *scope == self.scope).map_or("", |(_, value, _)| value);
        let aria = Some(t("overlay.captures.which"));
        self.scopes.set(cx, SegmentProps { options, value: value.to_string(), aria, ..SegmentProps::default() });
        let none = self.shown.is_empty();
        if let Some(scene) = cx.scene() {
            title(scene, self.title, &t("common.captures"));
            let empty = label(&t("overlay.captures.empty"), super::sans(13.0, 400), white(0.55));
            scene.set_content(self.empty, Content::Text(empty));
            scene.set_style(self.empty, Style { display: if none { Display::Flex } else { Display::None }, ..flow() });
            scene.set_style(self.grid, grid_style(!none));
        }
        self.sync(cx, &paged, &icons);
        let armed = self.armed.get().cloned();
        for (tile, item) in self.tiles.iter_mut().zip(&paged) {
            let facts = TileFacts {
                selecting: false,
                selected: false,
                favourite: item.favourite,
                length: item.duration_ms,
                deleting: Some(armed.as_deref() == Some(item.path.as_str())),
            };
            tile.shade(cx, facts, &icons);
        }
        self.dress_viewer(cx);
        self.watch.wake(cx);
    }

    // Keeps the tiles in step with the shown captures, reusing existing ones and putting them in order.
    fn sync(&mut self, cx: &mut Cx, items: &[MediaItem], icons: &HashMap<GameId, MediaSlice>) {
        let mut kept = std::mem::take(&mut self.tiles);
        for item in items {
            let found = kept.iter().position(|tile| tile.path == item.path).map(|at| kept.swap_remove(at));
            if let Some(tile) = found.or_else(|| MediaTile::plant(cx, self.grid, item, icons, true)) {
                self.tiles.push(tile);
            }
        }
        for gone in kept {
            gone.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            for (at, tile) in self.tiles.iter().enumerate() {
                scene.reorder(tile.node(), at);
            }
        }
    }

    // Points the open viewer at the viewed capture or its fallback, closing it when none is left.
    fn dress_viewer(&mut self, cx: &mut Cx) {
        let Some(viewing) = self.viewing.clone() else {
            return;
        };
        let (path, viewed) = fallback(&self.shown, &viewing, self.viewed);
        self.viewed = viewed;
        match path {
            Some(path) => self.show(cx, path),
            None => self.close_viewer(cx),
        }
    }

    // ------------ The Viewer ------------

    // Shows a capture in the viewer, opening the viewer when it is not open yet.
    fn show(&mut self, cx: &mut Cx, path: String) {
        if let Some(at) = self.shown.iter().position(|item| item.path == path) {
            self.viewed = at;
        }
        let out = match self.viewer.as_mut() {
            Some(viewer) => viewer.set(cx, &self.shown, &path),
            None => {
                self.viewer = MediaViewer::open(cx, true, &self.shown, &path);
                None
            }
        };
        self.viewing = Some(path);
        if let Some(out) = out {
            self.viewer_out(cx, out);
        }
    }

    // Acts on what the viewer asked for: another capture, closing, or a delete.
    fn viewer_out(&mut self, cx: &mut Cx, out: ViewerOut) {
        match out {
            ViewerOut::Path(path) => self.open(cx, path),
            ViewerOut::Close => self.close_viewer(cx),
            ViewerOut::Delete(path) => self.delete(cx, path),
        }
    }

    // Makes a capture the viewed one and redraws so the viewer shows it.
    fn open(&mut self, cx: &mut Cx, path: String) {
        self.viewing = Some(path);
        self.dress(cx);
    }

    // Closes the viewer and forgets which capture was viewed.
    fn close_viewer(&mut self, cx: &mut Cx) {
        self.viewing = None;
        if let Some(viewer) = self.viewer.take() {
            viewer.remove(cx);
        }
    }

    // Asks the backend to delete a capture, keeping the answer for the next update.
    fn delete(&mut self, cx: &mut Cx, path: String) {
        let answers = self.answers.clone();
        delete_capture(cx, &path.clone(), move |cx, _, done| {
            let error = (!done.ok).then(|| done.error.unwrap_or_else(|| t("ipc.captures.deleteFailed")));
            if let Ok(mut kept) = answers.try_borrow_mut() {
                kept.deleted.push((path, error));
            }
            cx.stores.changed.insert(Changed::MEDIA);
        });
    }

    // Arms Delete on a tile for a few seconds, deleting the capture on a second press.
    fn ask_delete(&mut self, cx: &mut Cx, path: String) {
        if self.armed.get() == Some(&path) {
            self.armed.set(cx, None, ARMED_FOR);
            self.delete(cx, path);
        } else {
            self.armed.set(cx, Some(path), ARMED_FOR);
        }
        self.dress(cx);
    }

    // ------------ Input ------------
    // Tile pictures come as the card scrolls them near, and the next page once its end is near; the switch changes
    // which captures show and starts again from the first page.

    // Handles the viewer, tile presses, the scope switch and scrolling, telling whether the event was taken.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(out) = self.viewer.as_mut().and_then(|viewer| viewer.event(cx, event)) {
            self.viewer_out(cx, out);
            return true;
        }
        if self.armed.event(event) {
            self.dress(cx);
            return true;
        }
        match event {
            Event::Frame(_) => {
                if self.watch.frame(cx, self.scroller) {
                    self.scan(cx);
                }
                return false;
            }
            Event::Wheel { .. } | Event::Focus { keyboard: true, .. } => self.watch.wake(cx),
            Event::Sized { node, .. } if *node == self.grid => self.watch.wake(cx),
            _ => {}
        }
        if let Some(value) = self.scopes.event(cx, event) {
            let picked = SCOPES.iter().find(|(_, known, _)| *known == value).map(|(scope, ..)| *scope);
            if let Some(scope) = picked.filter(|scope| *scope != self.scope) {
                (self.scope, self.limit) = (scope, PAGE);
                self.dress(cx);
            }
            return true;
        }
        let pressed = self.tiles.iter_mut().find_map(|tile| tile.event(cx, event).map(|out| (tile.path.clone(), out)));
        match pressed {
            Some((path, TileOut::Open(_))) => self.open(cx, path),
            Some((path, TileOut::Copy)) => store::copy(cx, vec![path]),
            Some((path, TileOut::Favourite)) => {
                let on = !self.shown.iter().any(|item| item.path == path && item.favourite);
                store::favour(cx, vec![path], on);
            }
            Some((path, TileOut::Delete)) => self.ask_delete(cx, path),
            Some((_, TileOut::Tick(_))) | None => return false,
        }
        true
    }

    // Loads pictures of tiles scrolled near and adds the next page when the grid's end is close.
    fn scan(&mut self, cx: &mut Cx) {
        let Some(view) = cx.scene().and_then(|scene| scene.bounds(self.scroller)) else {
            return;
        };
        for tile in &mut self.tiles {
            tile.reveal(cx, view);
        }
        let end = cx.scene().and_then(|scene| scene.bounds(self.grid));
        let near_end = end.is_some_and(|at| at.y + at.h <= view.y + view.h + NEAR_MORE);
        if near_end && self.shown.len() > self.limit {
            self.limit += PAGE;
            self.dress(cx);
        }
    }
}

// ------------ Overlay Mods ------------
// The left card of the overlay's Mods section: switch mods on and off, drag them into profiles, apply a profile and
// remove mods without leaving the game, from the Mods page's row parts in their compact look.

const DEFAULT_RELOAD_KEY: &str = "F10";
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };

// ------------ Work In Flight ------------
// Replies cannot reach the panel, so what is running sits in a slot of the drawer's thread and marks the mods bit:
// the busy hold, the mods being switched and a profile just created, which the panel then picks.

#[derive(Clone, Default)]
pub struct Work {
    pub busy: bool,
    pub toggling: HashSet<String>,
    pub created: Option<String>,
}

// Changes the work in flight held on the drawer's thread and marks the mods as changed.
pub fn edit_work(cx: &mut Cx, change: impl FnOnce(&mut Work)) {
    change(cx.ui.slot::<Work>());
    cx.stores.changed.insert(Changed::MODS);
}

// Posts one warning listing each mod that failed and why, or nothing when none failed.
fn warn_failed(cx: &mut Cx, title: String, failed: &[ModFailure]) {
    if failed.is_empty() {
        return;
    }
    let text: Vec<String> = failed.iter().map(|f| format!("{}: {}", f.folder_name, f.error)).collect();
    cx.stores.notifications.push(Notice::new(NotifType::Warning, title, text.join("; ")), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Switches one mod on or off right away and counts it as pending once the backend takes it.
fn toggle_mod(cx: &mut Cx, id: GameId, entry: &ModEntry, on: bool) {
    if cx.ui.slot::<Work>().toggling.contains(&entry.mod_id) {
        return;
    }
    let (key, name) = (entry.mod_id.clone(), entry.name.clone());
    edit_work(cx, |work| {
        work.toggling.insert(key.clone());
    });
    let folder = entry.folder_name.clone();
    store::edit(cx, |store| store.set_mods_enabled_local(std::slice::from_ref(&folder), on));
    set_mods_enabled_bulk(cx, id, vec![folder], on, move |cx, _, result| {
        edit_work(cx, |work| {
            work.toggling.remove(&key);
        });
        let changed = result.as_ref().map_or(0, |result| result.changed.len());
        if let Some(result) = result {
            store::edit(cx, |store| store.add_pending(id.as_str(), changed as u32));
            let title = if on { "overlay.mods.switchOnFailed" } else { "overlay.mods.switchOffFailed" };
            warn_failed(cx, tv(title, &[("name", Arg::Text(name))]), &result.failed);
        }
        if changed == 0 {
            store::refresh_if_current(cx, id.as_str());
        }
    });
}

// Adds a mod to a profile or takes it out, holding the tab busy until the reply comes.
fn set_membership(cx: &mut Cx, id: GameId, profile_id: &str, mod_id: &str, joining: bool) {
    edit_work(cx, |work| work.busy = true);
    let listed = vec![mod_id.to_string()];
    let (add, remove) = if joining { (listed, Vec::new()) } else { (Vec::new(), listed) };
    store::set_profile_members(cx, id, profile_id, add, remove, |cx, _, _| {
        edit_work(cx, |work| work.busy = false)
    });
}

// Deletes a mod's folder, then reloads the mod lists.
fn uninstall(cx: &mut Cx, id: GameId, entry: &ModEntry) {
    edit_work(cx, |work| work.busy = true);
    delete_mod(cx, id, &entry.folder_name, Some(&entry.mod_id), move |cx, _, _| {
        edit_work(cx, |work| work.busy = false);
        refresh_all(cx, id);
    });
}

// Applies a profile unless one is already applying and warns about any mods it failed to switch.
fn apply(cx: &mut Cx, id: GameId, profile: &ModProfile, can_apply: bool) {
    if cx.stores.profiles.applying.is_some() {
        return;
    }
    let name = profile.name.clone();
    store::apply_profile(cx, id, &profile.id, move |cx, _, result| {
        store::refresh_if_current(cx, id.as_str());
        let Some(result) = result else {
            return;
        };
        if can_apply {
            let count = (result.enabled.len() + result.disabled.len()) as u32;
            store::edit(cx, |store| store.add_pending(id.as_str(), count));
        }
        warn_failed(cx, tv("overlay.mods.profileSwitchFailed", &[("profile", Arg::Text(name))]), &result.failed);
    });
}

// ------------ Rules ------------
// What the tab works out from the stores: whether it is held, the loader line, the mods a profile lists that are gone,
// the search, what each row's switch does and what its menu offers.

// Tells whether the tab is held because work is running or either list is still loading.
pub fn held(busy: bool, applying: bool, loaded: bool, profiles_loaded: bool) -> bool {
    busy || applying || !loaded || !profiles_loaded
}

// Returns the loader line naming the loader and its version, or that it is not installed.
pub fn loader_label(status: Option<&ModsStatus>) -> String {
    let variant = status.and_then(|status| status.variant.clone());
    match (status.filter(|status| status.toolchain_installed), variant) {
        (Some(status), Some(variant)) => {
            let version = status.versions.get(&variant).map(|v| format!(" {v}")).unwrap_or_default();
            tv("overlay.mods.loaderLoaded", &[("loader", Arg::Text(format!("{}{version}", variant.to_uppercase())))])
        }
        (_, variant) => {
            let loader = variant.unwrap_or_else(|| "xxmi".to_string()).to_uppercase();
            tv("overlay.mods.loaderNotInstalled", &[("loader", Arg::Text(loader))])
        }
    }
}

// Returns how many mods a profile lists that are gone, never below zero.
pub fn missing(profile: Option<&ModProfile>) -> usize {
    profile.map_or(0.0, |p| p.mod_count - p.resolved_count).max(0.0) as usize
}

// Returns the filter text trimmed and lowercased for matching.
pub fn query_of(search: &str) -> String {
    search.trim().to_lowercase()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Enable,
    Include,
}

// Works out whether a row's switch turns the mod on or puts it in the shown profile, and its state.
pub fn toggle_for(
    entry: &ModEntry,
    profile: Option<&ModProfile>,
    active: &str,
    locked: bool,
    toggling: &HashSet<String>,
    in_profile: &HashSet<String>,
) -> (Switch, ToggleProps) {
    match profile.filter(|profile| profile.id != active) {
        None => {
            let aria = tv("overlay.mods.useMod", &[("name", Arg::Text(entry.name.clone()))]);
            let disabled = locked || toggling.contains(&entry.mod_id);
            (Switch::Enable, ToggleProps { checked: entry.enabled, disabled, aria: Some(aria), compact: true })
        }
        Some(profile) => {
            let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(profile.name.clone()))];
            let checked = in_profile.contains(&entry.mod_id);
            let aria = Some(tv("mods.list.toggleInclude", &vars));
            (Switch::Include, ToggleProps { checked, disabled: locked, aria, compact: true })
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Membership { member: bool, profile: String },
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Uninstall,
}

impl Item {
    // Returns the menu item's label in the current language.
    fn label(&self) -> String {
        match self {
            Item::Membership { member: true, .. } => t("mods.row.removeFromProfile"),
            Item::Membership { profile, .. } => tv("mods.row.addTo", &[("profile", Arg::Text(profile.clone()))]),
            Item::Uninstall => t("common.uninstall"),
        }
    }

    // Returns the question an item asks before it runs, or none for profile moves.
    fn ask(&self) -> Option<Ask> {
        match self {
            Item::Membership { .. } => None,
            Item::Uninstall => Some(Ask::Uninstall),
        }
    }
}

// Returns the confirmation question shown before an uninstall.
fn question(ask: Ask) -> String {
    match ask {
        Ask::Uninstall => t("overlay.mods.uninstallConfirm"),
    }
}

// Returns a row's menu items: the profile move when a profile is shown, then Uninstall.
pub fn items_for(entry: &ModEntry, profile: Option<&ModProfile>, in_profile: &HashSet<String>) -> Vec<Item> {
    let membership = profile
        .map(|profile| Item::Membership { member: in_profile.contains(&entry.mod_id), profile: profile.name.clone() });
    membership.into_iter().chain([Item::Uninstall]).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RowMenu {
    key: String,
    ask: Option<Ask>,
}

// ------------ Small Parts ------------
// The compact button, a plain line of text, the line shown while a list loads, the key-cap chip inside the pending
// note, and a slot that shows only while it holds something.

// Returns the props of a compact button with the given label and variant.
fn compact(label: String, variant: Variant, disabled: bool) -> ButtonProps {
    ButtonProps { label, variant, size: Size::Compact, disabled, ..ButtonProps::default() }
}

// Adds a text node that shrinks to fit and lets clicks pass through.
fn words(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// Adds the dimmed loading line shown while a list loads.
pub fn loading_line(scene: &mut Scene, parent: NodeId) -> NodeId {
    words(scene, parent, label(&t("common.loading"), super::sans(12.5, 400), white(0.45)))
}

// Returns a centred row style with the given gap that may wrap.
fn line(gap: f32, wrap: bool) -> Style {
    Style { align: Align::Center, gap: (gap, gap), wrap, ..flow() }
}

// Sets a node's style and shows or hides it.
fn show_node(scene: &mut Scene, node: NodeId, style: Style, on: bool) {
    scene.set_style(node, Style { display: if on { Display::Flex } else { Display::None }, ..style });
}

// Builds the amber pending note with the reload key drawn in a key-cap chip.
fn pending_look(cx: &mut Cx, count: u32, key: &str) -> TextLook {
    let vars = [("count", Arg::Number(f64::from(count))), ("key", Arg::Text(spaced_accelerator(key)))];
    let mut text = String::new();
    let mut runs = Vec::new();
    for piece in rich("overlay.mods.pending", &vars) {
        match piece {
            Piece::Text(part) => text.push_str(&part),
            Piece::Chip(part) => {
                let mut cap = label(&part, super::mono(12.5, 400), white(1.0));
                cap.line_height = LEADING_TIGHT;
                let size = Stage::of(cx.ui).measure(&cap, 1.0);
                let chip = Some((size.width + 12.0, size.height + 4.0));
                let range = text.len()..text.len() + part.len();
                text.push_str(&part);
                runs.push(Run { range, chip, code: true, mono: true, color: Some(white(0.85)), ..Run::default() });
            }
            _ => {}
        }
    }
    let mut look = label(&text, super::sans(12.5, 400), WARNING);
    (look.wrap, look.line_height, look.runs) = (Some(100_000.0), RELAXED, runs);
    look
}

// Builds the amber note saying the changes load at the next launch.
fn next_launch_look(count: u32) -> TextLook {
    let text = tv("overlay.mods.nextLaunch", &[("count", Arg::Number(f64::from(count)))]);
    let mut look = label(&text, super::sans(12.5, 400), WARNING);
    (look.wrap, look.line_height) = (Some(100_000.0), RELAXED);
    look
}

// Tells whether the mod loader is running inside the game.
fn loaded_in_game(props: &PanelProps) -> bool {
    props.mods.as_ref().is_some_and(|status| status.loaded_in_game)
}

// Builds the dimmed wrapped line shown when mods are off for the game.
fn off_look(key: &str, measure: f32) -> TextLook {
    let mut look = label(&t(key), super::sans(13.0, 400), white(0.45));
    (look.wrap, look.line_height) = (Some(measure), RELAXED);
    look
}

// ------------ The Tab ------------
// The profiles (their label and the loader, the chips, the actions and the missing note), the pending note, the
// install progress, the filter and the two lists; with mods off for the game, one line instead.

// Returns the store changes the overlay's Mods tab redraws for.
pub fn mods_reads() -> Changed {
    Changed::MODS | Changed::PROFILES | Changed::OVERLAY | Changed::LANGUAGE
}

struct Cards {
    pending: NodeId,
    pending_text: NodeId,
    done: ActionButton,
    progress: NodeId,
    message: NodeId,
    percent: NodeId,
    bar: ProgressBar,
    filter: NodeId,
    field: NodeId,
    placeholder: String,
}

pub struct OverlayMods {
    node: NodeId,
    off: NodeId,
    off_in_game: bool,
    measure: f32,
    content: NodeId,
    profiles: Profiles,
    cards: Cards,
    in_profile: ModList,
    installed: ModList,
    drag: ModDrag,
    editor: Option<Editor>,
    props: PanelProps,
    selected: Option<String>,
    confirm_delete: bool,
    menu: Option<RowMenu>,
    search: String,
    following: bool,
    dragged_for: Option<String>,
}

// Returns the error given when the drawer's window has gone away.
fn gone() -> String {
    "the drawer's window is gone".to_string()
}

// Returns a style that takes the spare width and may shrink to nothing.
fn grown() -> Style {
    Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Returns the style of the pending note card.
fn pending_style() -> Style {
    Style { align: Align::Start, gap: (12.0, 0.0), padding: pad(17.0, 13.0), ..flow() }
}

// Returns the style of the install progress card.
fn progress_style() -> Style {
    Style { padding: pad(17.0, 13.0), ..column(0.0) }
}

// Returns the style of the filter box.
fn filter_style() -> Style {
    Style { padding: pad(13.0, 9.0), ..line(9.0, false) }
}

// Plants the pending note, the install progress and the filter, all hidden at first.
fn plant_cards(cx: &mut Cx, parent: NodeId) -> Result<Cards, String> {
    let scene = cx.scene().ok_or_else(gone)?;
    let amber = |a: f32| Color { a, ..AMBER };
    let pending = scene.add(parent, Content::Box(plate(amber(0.08), Some((amber(0.3), false)), 10.0)));
    let pending_text = words(scene, pending, label("", super::sans(12.5, 400), WARNING));
    scene.set_style(pending_text, grown());
    let done = ActionButton::plant(cx, pending, compact(t("common.done"), Variant::Neutral, false));
    let scene = cx.scene().ok_or_else(gone)?;
    let progress = scene.add(parent, Content::Box(plate(white(0.04), Some((white(0.08), false)), 10.0)));
    let margin = Edges { bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
    let top = group(scene, progress, Style { justify: Align::Between, margin, ..line(0.0, false) });
    let message = words(scene, top, label("", super::sans(12.0, 400), white(0.6)));
    scene.set_style(message, grown());
    let percent = words(scene, top, label("", super::mono(12.0, 400), white(0.6)));
    let left = Edges { left: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(percent, Style { margin: left, shrink: 0.0, ..flow() });
    let bar_props = ProgressProps { value: 0.0, size: BarSize::Md, aria: None, compact: true };
    let bar = ProgressBar::plant(cx, progress, bar_props);
    let scene = cx.scene().ok_or_else(gone)?;
    let filter = scene.add(parent, Content::Box(plate(black(0.28), Some((white(0.12), false)), RADIUS_UI)));
    scene.set_input(filter, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
    let icon = plant_icon(scene, filter, Icon { shape: SEARCH, size: 14.0, spin: false }, white(0.45));
    scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
    let field = scene.add(filter, Content::Field(filter_look(String::new())));
    scene.set_input(field, field::INPUT);
    let lift = Edges { top: Dim::Px(-1.0), bottom: Dim::Px(1.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(field, Style { size: (Dim::Auto, Dim::Px(18.75)), margin: lift, ..grown() });
    let cap =scene.add(filter, Content::Box(plate(white(0.08), None, RADIUS_TINY)));
    let auto = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(cap, Style { padding: pad(6.0, 2.0), margin: auto, shrink: 0.0, ..flow() });
    words(scene, cap, label("/", super::mono(10.5, 400), white(0.55)));
    for (node, style) in [(pending, pending_style()), (progress, progress_style()), (filter, filter_style())] {
        show_node(scene, node, style, false);
    }
    let placeholder = String::new();
    Ok(Cards { pending, pending_text, done, progress, message, percent, bar, filter, field, placeholder })
}

// Returns the look of the filter field with the given placeholder.
fn filter_look(placeholder: String) -> FieldLook {
    FieldLook {
        text: label("", super::sans(12.5, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.4),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

// Tells whether the loader is installed and mods are on for the game, so changes count as pending.
fn can_apply(props: &PanelProps) -> bool {
    props.mods.as_ref().is_some_and(|status| status.toolchain_installed && status.game_enabled)
}

// Finds the listed mod with the given id, or none when it is gone.
fn entry_of(cx: &Cx, key: &str) -> Option<ModEntry> {
    cx.stores.mods.mods.iter().find(|entry| entry.mod_id == key).cloned()
}

// Returns the install progress as a percent kept between 0 and 100, or 0 with none.
pub fn percent_of(progress: Option<&ModProgress>) -> f32 {
    progress.map_or(0.0, |progress| progress.percentage.clamp(0.0, 100.0) as f32)
}

impl OverlayMods {
    // Plants the Mods tab with its profiles, cards and lists, then loads the game's mods.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: &PanelProps, above: NodeId) -> Result<OverlayMods, String> {
        let measure = measure_of(cx, 13.0) * 70.0;
        let scene = cx.scene().ok_or_else(gone)?;
        let node = group(scene, parent, column(0.0));
        let off = words(scene, node, off_look("overlay.mods.modSupportOff", measure));
        scene.set_style(off, Style { max: (Dim::Px(measure), Dim::Auto), ..flow() });
        let content = group(scene, node, column(18.0));
        let profiles = plant_profiles(cx, content)?;
        let cards = plant_cards(cx, content)?;
        let in_profile = ModList::plant(cx, content, ListKind::Profile, t("mods.list.inProfile.title"));
        let installed = ModList::plant(cx, content, ListKind::Installed, t("mods.list.installed.title"));
        let mut panel = OverlayMods {
            node,
            off,
            off_in_game: false,
            measure,
            content,
            profiles,
            cards,
            in_profile,
            installed,
            drag: ModDrag::in_room(above),
            editor: None,
            props: props.clone(),
            selected: None,
            confirm_delete: false,
            menu: None,
            search: String::new(),
            following: false,
            dragged_for: None,
        };
        panel.reset(cx);
        panel.redraw(cx);
        Ok(panel)
    }

    // Takes new panel props, starting over when the game or its mod support changed.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        let moved = (props.game, props.mods_usable) != (self.props.game, self.props.mods_usable);
        if !moved && *props == self.props {
            return;
        }
        self.props = props.clone();
        if moved {
            self.reset(cx);
        }
        self.redraw(cx);
    }

    // Redraws the tab for the turn's changes, reading profiles again once an install for the game ends.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(mods_reads()) {
            return;
        }
        let (id, usable) = (self.props.game, self.props.mods_usable);
        let following = cx.stores.mods.progress.as_ref().is_some_and(|progress| progress.game_id == id.as_str());
        if std::mem::replace(&mut self.following, following) && !following && usable {
            store::refresh_profiles_if_current(cx, id.as_str());
        }
        self.redraw(cx);
    }

    // Ends any drag and removes the profile chips, both lists and the tab from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drag.end(cx);
        for chip in std::mem::take(&mut self.profiles.chips) {
            chip.remove(cx);
        }
        self.in_profile.remove(cx);
        self.installed.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Clears the selection, menu, filter, editor and drag, then reloads the game's mods and profiles.
    fn reset(&mut self, cx: &mut Cx) {
        let (id, usable) = (self.props.game, self.props.mods_usable);
        (self.selected, self.confirm_delete, self.menu) = (None, false, None);
        self.search.clear();
        self.close_editor(cx);
        self.drag.end(cx);
        if let Some(scene) = cx.scene() {
            field::set_value(scene, self.cards.field, "");
        }
        if usable {
            store::refresh(cx, id.as_str());
            store::refresh_profiles(cx, id.as_str());
        }
    }

    // Returns the selected profile, or the active one, once the game's profiles are loaded.
    fn profile(&self, cx: &Cx) -> Option<ModProfile> {
        let store = &cx.stores.profiles;
        if store.loaded_game.as_deref() != Some(self.props.game.as_str()) {
            return None;
        }
        selected_profile(&store.profiles, self.selected.as_deref(), &store.active_id).cloned()
    }

    // ------------ Drawing ------------
    // Everything is worked out again from the stores and only what changed is drawn.

    // Redraws the off note or the profiles, cards and lists from the stores and the props.
    fn redraw(&mut self, cx: &mut Cx) {
        let usable = self.props.mods_usable;
        let in_game = loaded_in_game(&self.props);
        let (off, measure) = (self.off, self.measure);
        let reworded = !usable && std::mem::replace(&mut self.off_in_game, in_game) != in_game;
        if let Some(scene) = cx.scene() {
            if reworded {
                let key = if in_game { "overlay.mods.offInGame" } else { "overlay.mods.modSupportOff" };
                scene.set_content(off, Content::Text(off_look(key, measure)));
            }
            show_node(scene, off, flow(), !usable && self.props.mods.is_some());
            show_node(scene, self.content, column(18.0), usable);
        }
        if !usable {
            return;
        }
        if let Some(created) = cx.ui.slot::<Work>().created.take() {
            self.selected = Some(created);
        }
        let work = cx.ui.slot::<Work>().clone();
        let game = self.props.game.as_str();
        let store = &cx.stores.mods;
        let loaded = store.loaded_game.as_deref() == Some(game);
        let listed = if loaded { store.mods.clone() } else { Vec::new() };
        let progress = store.progress.clone().filter(|progress| progress.game_id == game);
        let downloading = active_install_for(&store.installing, game);
        let pending = store.pending.get(game).copied().unwrap_or(0);
        let key = store.reload_keys.get(game).cloned().unwrap_or_else(|| DEFAULT_RELOAD_KEY.to_string());
        let profiles_store = &cx.stores.profiles;
        let profiles_loaded = profiles_store.loaded_game.as_deref() == Some(game);
        let profiles = if profiles_loaded { profiles_store.profiles.clone() } else { Vec::new() };
        let active = profiles_store.active_id.clone();
        let applying = profiles_store.applying.is_some();
        let locked = held(work.busy, applying, loaded, profiles_loaded);
        let profile = self.profile(cx);
        if self.dragged_for != profile.as_ref().map(|p| p.id.clone()) {
            self.dragged_for = profile.as_ref().map(|p| p.id.clone());
            self.drag.end(cx);
        }
        let shown = Shown { profiles: &profiles, loaded: profiles_loaded, active: &active, profile: profile.as_ref() };
        self.dress_profiles(cx, &shown, locked, applying);
        let (key, shown_progress) = (in_game.then_some(key), progress.as_ref().filter(|_| downloading.is_none()));
        self.dress_cards(cx, pending, key.as_deref(), shown_progress, loaded, &listed);
        let lists = Lists { listed: &listed, loaded, profiles_loaded, active: &active, profile: profile.as_ref() };
        self.dress_lists(cx, &lists, locked, &work.toggling);
    }
}

// ------------ The Cards ------------
// The amber note on changes still to load, with the reload key in a chip, or the next launch when the loader isn't in
// the game; the install progress while no download holds it, and the filter while there are mods.

impl OverlayMods {
    // Shows or hides the pending note, the install progress and the filter and fills them in.
    fn dress_cards(
        &mut self,
        cx: &mut Cx,
        pending: u32,
        key: Option<&str>,
        progress: Option<&ModProgress>,
        loaded: bool,
        listed: &[ModEntry],
    ) {
        let text = (pending > 0).then(|| match key {
            Some(key) => pending_look(cx, pending, key),
            None => next_launch_look(pending),
        });
        self.cards.done.set(cx, compact(t("common.done"), Variant::Neutral, false));
        if let Some(progress) = progress {
            self.cards.bar.set(
                cx,
                ProgressProps { value: percent_of(Some(progress)), size: BarSize::Md, aria: None, compact: true },
            );
        }
        let placeholder = tv("overlay.mods.filter", &[("count", Arg::Number(listed.len() as f64))]);
        let Some(scene) = cx.scene() else {
            return;
        };
        let c = &mut self.cards;
        show_node(scene, c.pending, pending_style(), text.is_some());
        if let Some(text) = text {
            scene.set_content(c.pending_text, Content::Text(text));
        }
        show_node(scene, c.progress, progress_style(), progress.is_some());
        if let Some(progress) = progress {
            let mut message = label(&progress.message, super::sans(12.0, 400), white(0.6));
            message.trim = Trim::Ellipsis;
            scene.set_content(c.message, Content::Text(message));
            let mut figures =
                label(&format!("{}%", percent_of(Some(progress)).round()), super::mono(12.0, 400), white(0.6));
            figures.tabular = true;
            scene.set_content(c.percent, Content::Text(figures));
        }
        show_node(scene, c.filter, filter_style(), loaded && !listed.is_empty());
        if placeholder != c.placeholder {
            scene.set_content(c.field, Content::Field(filter_look(placeholder.clone())));
            scene.set_access(c.field, Access::new(Role::TextInput, &placeholder));
            c.placeholder = placeholder;
        }
    }

    // ------------ Input ------------
    // Escape calls off a drag, gives up the name being typed or clears the filter, and "/" focuses the filter.
    // Each part is offered an event in turn, and the ones every part must see go to all of them.

    // Handles drags, Escape and the filter key, then hands the event to each part in turn.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if !self.props.mods_usable {
            return false;
        }
        if self.drag_event(cx, event) {
            return true;
        }
        match event {
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => return self.escape(cx),
            Event::Char('/') => return self.focus_filter(cx),
            _ => {}
        }
        let everyone = shared(event);
        let parts: [fn(&mut OverlayMods, &mut Cx, &Event) -> bool; 5] = [
            OverlayMods::editor_event,
            OverlayMods::filter_event,
            OverlayMods::profiles_event,
            OverlayMods::cards_event,
            OverlayMods::lists_event,
        ];
        let mut took = false;
        for part in parts {
            took |= part(self, cx, event);
            if took && !everyone {
                return true;
            }
        }
        took
    }

    // Closes the profile name editor or clears the focused filter, and tells whether Escape was used.
    fn escape(&mut self, cx: &mut Cx) -> bool {
        let Some(scene) = cx.scene() else {
            return false;
        };
        let focused = focus::focused(scene);
        if let Some(editor) = self.editor.as_ref().filter(|editor| focused == Some(editor.field)) {
            if field::composing(scene, editor.field) {
                return true;
            }
            self.close_editor(cx);
            self.redraw(cx);
            return true;
        }
        if focused != Some(self.cards.field) || self.search.is_empty() {
            return false;
        }
        field::set_value(scene, self.cards.field, "");
        self.search.clear();
        self.redraw(cx);
        true
    }

    // Focuses the filter when the game has mods listed, and tells whether it did.
    fn focus_filter(&mut self, cx: &mut Cx) -> bool {
        let listed =
            cx.stores.mods.loaded_game.as_deref() == Some(self.props.game.as_str()) && !cx.stores.mods.mods.is_empty();
        let field = self.cards.field;
        match cx.scene().filter(|_| listed) {
            Some(scene) => {
                focus::focus(scene, Some(field), true);
                true
            }
            None => false,
        }
    }

    // Keeps the search in step with the filter field and focuses it when its box is clicked.
    fn filter_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let (field, frame) = (self.cards.field, self.cards.filter);
        let Some(scene) = cx.scene() else {
            return false;
        };
        match event {
            Event::Edited { node } if *node == field => self.search = field::value(scene, field),
            Event::Click { node, .. } if *node == frame => focus::focus(scene, Some(field), false),
            _ => return false,
        }
        self.redraw(cx);
        true
    }

    // Clears the pending count when Done on the pending note is pressed.
    fn cards_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.cards.bar.event(cx, event) {
            return false;
        }
        if self.cards.done.event(cx, event).is_none() {
            return false;
        }
        let game = self.props.game;
        store::edit(cx, |store| store.clear_pending(game.as_str()));
        true
    }
}

// ------------ Overlay Mod Profiles ------------
// The profiles block of the drawer's Mods tab: its label and the loader, a chip per profile, the inline name field,
// Apply with New, Rename, Duplicate and Delete (asked about first), and the note on mods a profile lists that are gone.

const NAME_LIMIT: usize = 60;

// ------------ Profile Chips ------------
// One compact chip per profile: a dot with its tooltip on the applied one, the name and its count of installed mods.
// Picking one clears a delete question and any open row menu.

#[derive(Clone, Debug, PartialEq)]
struct ChipView {
    name: String,
    count: usize,
    selected: bool,
    applied: bool,
    disabled: bool,
    hidden: bool,
}

// Returns the name colour of a chip, full white when selected and brightening on hover otherwise.
fn chip_ink(selected: bool) -> Ink {
    if selected {
        Ink::fixed(white(1.0))
    } else {
        Ink { rest: white(0.6), hover: white(0.85) }
    }
}

struct ProfileChip {
    key: String,
    node: NodeId,
    dot: Option<Hint>,
    name: NodeId,
    count: NodeId,
    view: Option<ChipView>,
    hovered: bool,
}

impl ProfileChip {
    // Plants a profile chip with its name and count, or nothing when the window is gone.
    fn plant(cx: &mut Cx, parent: NodeId, key: &str, view: ChipView) -> Option<ProfileChip> {
        let scene = cx.scene()?;
        let node = scene.add(parent, plain_box());
        let name = words(scene, node, label("", super::sans(12.0, 500), white(1.0)));
        let count = words(scene, node, label("", super::mono(10.0, 400), white(1.0)));
        let key = key.to_string();
        let mut chip = ProfileChip { key, node, dot: None, name, count, view: None, hovered: false };
        chip.set(cx, view);
        Some(chip)
    }

    // Redraws the chip for a new view, adding or dropping the applied dot, and skips an unchanged one.
    fn set(&mut self, cx: &mut Cx, view: ChipView) {
        if self.view.as_ref() == Some(&view) {
            return;
        }
        match (view.applied, self.dot.is_some()) {
            (true, false) => {
                let tip = HintProps {
                    tip: Some(t("overlay.mods.activeProfile")),
                    placement: Placement::Bottom,
                    wrap: None,
                };
                let hint = Hint::plant(cx, self.node, tip);
                if let Some(scene) = cx.scene() {
                    scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                    let dot = scene.add(hint.node, Content::Box(plate(white(1.0), None, 3.0)));
                    scene.set_style(dot, Style { size: (Dim::Px(6.0), Dim::Px(6.0)), ..flow() });
                    scene.reorder(hint.node, 0);
                }
                self.dot = Some(hint);
            }
            (false, true) => {
                if let Some(hint) = self.dot.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            let (fill, border) = if view.selected { (white(0.1), white(0.22)) } else { (white(0.04), white(0.1)) };
            let rest = plate(fill, Some((border, false)), RADIUS_TILE);
            let display = if view.hidden { Display::None } else { Display::Flex };
            let style = Style { display, align: Align::Center, gap: (7.0, 0.0), padding: pad(13.0, 8.0), ..flow() };
            let access = Access { checked: Some(view.selected), ..Access::new(Role::Button, &view.name) };
            scene.set_content(self.node, Content::Box(rest.clone()));
            scene.set_style(self.node, style);
            let input = pressable(Focus::Stop, view.disabled);
            scene.set_input(self.node, Input { disabled: false, inert: view.disabled, ..input });
            scene.set_states(self.node, lit(&rest, rest.clone(), None));
            scene.set_access(self.node, access);
            scene.set(self.node, Property::Opacity, if view.disabled { 0.3 } else { 1.0 });
            self.view = Some(view);
            self.shade(scene);
        }
    }

    // Colours the chip's name and count for its selection and hover.
    fn shade(&self, scene: &mut Scene) {
        let Some(view) = self.view.as_ref() else {
            return;
        };
        let ink = chip_ink(view.selected);
        let color = ink.drawn(self.hovered);
        scene.set_content(self.name, Content::Text(label(&view.name, super::sans(12.0, 500), color)));
        let mut count = label(&view.count.to_string(), super::mono(10.0, 400), Color { a: color.a * 0.6, ..color });
        count.tabular = true;
        scene.set_content(self.count, Content::Text(count));
        ink_to(scene, self.name, ink, self.hovered);
        ink_to(scene, self.count, ink, self.hovered);
    }

    // Tracks hover and tells whether the chip or its dot was picked while enabled.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.dot.as_mut().is_some_and(|hint| hint.event(cx, event)) {
            return false;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return false;
        }
        let on_dot =
            matches!(event, Event::Click { node, .. } if self.dot.as_ref().is_some_and(|dot| dot.node == *node));
        let enabled = self.view.as_ref().is_some_and(|view| !view.disabled);
        enabled && (on_dot || activated(cx, self.node, event))
    }

    // Removes the chip and its dot tooltip.
    fn remove(self, cx: &mut Cx) {
        if let Some(hint) = self.dot {
            hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Name Field ------------
// The 200 px field a new or renamed profile is typed into, focused with its text selected: Enter or leaving it saves,
// Escape gives up. A new profile's field says what to type.

struct Editor {
    mode: EditMode,
    frame: NodeId,
    field: NodeId,
    focused: bool,
}

// Plants the profile name field with the draft typed in, focused and fully selected.
fn plant_editor(scene: &mut Scene, parent: NodeId, mode: EditMode, draft: &str) -> Editor {
    let frame = scene.add(parent, Content::Box(plate(black(0.3), Some((white(0.28), false)), RADIUS_TILE)));
    let size = (Dim::Px(200.0), Dim::Auto);
    scene.set_style(frame, Style { size, padding: pad(13.0, 7.0), shrink: 0.0, ..flow() });
    scene.set_input(frame, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
    let placeholder = if mode == EditMode::New { t("overlay.mods.profileName") } else { String::new() };
    let look = FieldLook {
        text: label("", super::sans(12.0, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.3),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(NAME_LIMIT),
        digits: false,
        hidden: false,
    };
    let field = scene.add(frame, Content::Field(look));
    scene.set_input(field, field::INPUT);
    let size = (Dim::Auto, Dim::Px(18.0));
    scene.set_style(field, Style { size, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_access(field, Access::new(Role::TextInput, &t("overlay.mods.profileName")));
    field::set_value(scene, field, draft);
    focus::focus(scene, Some(field), false);
    field::select_all(scene, field);
    Editor { mode, frame, field, focused: false }
}

// ------------ The Block ------------
// Planted once; each redraw keeps a chip per profile, puts the field after the chip it renames or after them all, then
// the line shown while loading or with no profiles, and swaps the tools for the delete question.

struct Profiles {
    label: GroupLabel,
    dot: NodeId,
    loader: NodeId,
    chips_row: NodeId,
    chips: Vec<ProfileChip>,
    note: NodeId,
    apply: ActionButton,
    tools: NodeId,
    new: ActionButton,
    rename: ActionButton,
    duplicate: ActionButton,
    delete: ActionButton,
    confirm: NodeId,
    ask: NodeId,
    yes: ActionButton,
    no: ActionButton,
    missing: NodeId,
    order: Vec<NodeId>,
}

// Plants the profiles block with its label, loader pill, chip row, actions and missing note.
fn plant_profiles(cx: &mut Cx, parent: NodeId) -> Result<Profiles, String> {
    let scene = cx.scene().ok_or_else(gone)?;
    let node = group(scene, parent, column(10.0));
    let header = group(scene, node, Style { justify: Align::Between, ..line(12.0, false) });
    let label_props = LabelProps { label: t("overlay.mods.profiles"), hint: None, compact: true };
    let heading = GroupLabel::plant(cx, header, label_props);
    let scene = cx.scene().ok_or_else(gone)?;
    let pill = scene.add(header, Content::Box(plate(white(0.07), Some((white(0.15), false)), RADIUS_TILE)));
    scene.set_style(pill, Style { padding: pad(12.0, 7.0), shrink: 0.0, ..line(8.0, false) });
    let dot = scene.add(pill, plain_box());
    scene.set_style(dot, Style { size: (Dim::Px(6.0), Dim::Px(6.0)), ..flow() });
    let loader = words(scene, pill, label("", super::sans(11.5, 500), white(1.0)));
    let chips_row = group(scene, node, line(8.0, true));
    let note = words(scene, chips_row, label("", super::sans(12.0, 400), white(0.4)));
    let actions = group(scene, node, line(8.0, true));
    let off = |key: &str, variant| compact(t(key), variant, true);
    let apply = ActionButton::plant(cx, actions, off("overlay.mods.apply", Variant::Neutral));
    let scene = cx.scene().ok_or_else(gone)?;
    let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
    let right = group(scene, actions, Style { margin, ..line(8.0, true) });
    let tools = group(scene, right, line(8.0, true));
    let confirm = group(scene, right, line(8.0, true));
    let ask = words(scene, confirm, label("", super::sans(12.0, 400), white(0.7)));
    let new = ActionButton::plant(cx, tools, off("overlay.mods.newProfile", Variant::Dashed));
    let rename = ActionButton::plant(cx, tools, off("overlay.mods.rename", Variant::Neutral));
    let duplicate = ActionButton::plant(cx, tools, off("overlay.mods.duplicate", Variant::Neutral));
    let delete = ActionButton::plant(cx, tools, off("common.delete", Variant::Danger));
    let yes = ActionButton::plant(cx, confirm, off("common.yes", Variant::Danger));
    let no = ActionButton::plant(cx, confirm, off("common.no", Variant::Neutral));
    let scene = cx.scene().ok_or_else(gone)?;
    let missing = words(scene, node, label("", super::sans(12.0, 400), white(0.45)));
    let (label, chips, order) = (heading, Vec::new(), Vec::new());
    Ok(Profiles {
        label,
        dot,
        loader,
        chips_row,
        chips,
        note,
        apply,
        tools,
        new,
        rename,
        duplicate,
        delete,
        confirm,
        ask,
        yes,
        no,
        missing,
        order,
    })
}

struct Shown<'a> {
    profiles: &'a [ModProfile],
    loaded: bool,
    active: &'a str,
    profile: Option<&'a ModProfile>,
}

impl OverlayMods {
    // Keeps a chip per profile, sets the buttons and notes, and puts the name field in its place.
    fn dress_profiles(&mut self, cx: &mut Cx, shown: &Shown, locked: bool, applying: bool) {
        let label_props = LabelProps { label: t("overlay.mods.profiles"), hint: None, compact: true };
        self.profiles.label.set(cx, label_props);
        let editing = self.editor.as_ref().map(|editor| editor.mode);
        let selected = shown.profile.map(|p| p.id.clone());
        let mut old = std::mem::take(&mut self.profiles.chips);
        let mut kept = Vec::with_capacity(shown.profiles.len());
        for profile in shown.profiles {
            let view = ChipView {
                name: profile.name.clone(),
                count: profile.resolved_count.max(0.0) as usize,
                selected: selected.as_deref() == Some(profile.id.as_str()),
                applied: profile.id == shown.active,
                disabled: applying,
                hidden: editing == Some(EditMode::Rename) && selected.as_deref() == Some(profile.id.as_str()),
            };
            match old.iter().position(|chip| chip.key == profile.id) {
                Some(at) => {
                    let mut chip = old.remove(at);
                    chip.set(cx, view);
                    kept.push(chip);
                }
                None => kept.extend(ProfileChip::plant(cx, self.profiles.chips_row, &profile.id, view)),
            }
        }
        for chip in old {
            chip.remove(cx);
        }
        self.profiles.chips = kept;
        let note = match (shown.loaded, shown.profiles.is_empty() && editing != Some(EditMode::New)) {
            (false, _) => Some(t("common.loading")),
            (true, true) => Some(t("overlay.mods.noProfiles")),
            (true, false) => None,
        };
        let apply_key = if applying { "overlay.mods.applying" } else { "overlay.mods.apply" };
        let p = &mut self.profiles;
        p.apply.set(cx, compact(t(apply_key), Variant::Neutral, locked || shown.profile.is_none()));
        let none = locked || shown.profile.is_none();
        p.new.set(cx, compact(t("overlay.mods.newProfile"), Variant::Dashed, locked || editing.is_some()));
        p.rename.set(cx, compact(t("overlay.mods.rename"), Variant::Neutral, none || editing.is_some()));
        p.duplicate.set(cx, compact(t("overlay.mods.duplicate"), Variant::Neutral, none));
        p.delete.set(cx, compact(t("common.delete"), Variant::Danger, none || shown.profiles.len() <= 1));
        p.yes.set(cx, compact(t("common.yes"), Variant::Danger, locked));
        p.no.set(cx, compact(t("common.no"), Variant::Neutral, false));
        let installed = self.props.mods.as_ref().is_some_and(|status| status.toolchain_installed);
        let loader = loader_label(self.props.mods.as_ref());
        let asking = shown
            .profile
            .filter(|_| self.confirm_delete)
            .map(|profile| tv("overlay.mods.deleteProfileConfirm", &[("profile", Arg::Text(profile.name.clone()))]));
        let gone_count = missing(shown.profile);
        let order: Vec<NodeId> = {
            let mut order = Vec::new();
            for chip in &self.profiles.chips {
                order.push(chip.node);
                let renamed = editing == Some(EditMode::Rename) && selected.as_deref() == Some(chip.key.as_str());
                order.extend(self.editor.as_ref().filter(|_| renamed).map(|editor| editor.frame));
            }
            order.extend(self.editor.as_ref().filter(|editor| editor.mode == EditMode::New).map(|e| e.frame));
            order.push(self.profiles.note);
            order
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let p = &mut self.profiles;
        scene.set_content(p.dot, Content::Box(plate(if installed { white(1.0) } else { white(0.35) }, None, 3.0)));
        scene.set_content(p.loader, Content::Text(label(&loader, super::sans(11.5, 500), white(1.0))));
        scene.set_content(
            p.note,
            Content::Text(label(note.as_deref().unwrap_or(""), super::sans(12.0, 400), white(0.4))),
        );
        show_node(scene, p.note, flow(), note.is_some());
        show_node(scene, p.tools, line(8.0, true), asking.is_none());
        show_node(scene, p.confirm, line(8.0, true), asking.is_some());
        scene.set_content(
            p.ask,
            Content::Text(label(asking.as_deref().unwrap_or(""), super::sans(12.0, 400), white(0.7))),
        );
        let count = [("count", Arg::Number(gone_count as f64))];
        let mut look = label(&tv("overlay.mods.missing", &count), super::sans(12.0, 400), white(0.45));
        look.wrap = Some(100_000.0);
        scene.set_content(p.missing, Content::Text(look));
        show_node(scene, p.missing, flow(), gone_count > 0);
        if order != p.order {
            for (at, node) in order.iter().enumerate() {
                scene.reorder(*node, at);
            }
            p.order = order;
        }
    }

    // Saves the name on Enter or when focus leaves the field, and focuses it when its frame is clicked.
    fn editor_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        let (field, frame) = (editor.field, editor.frame);
        match event {
            Event::Submit { node } if *node == field => self.commit(cx),
            Event::Focus { node, .. } if *node == Some(field) => {
                editor.focused = true;
                return false;
            }
            Event::Focus { .. } if editor.focused => self.commit(cx),
            Event::Click { node, .. } if *node == frame => {
                if let Some(scene) = cx.scene() {
                    focus::focus(scene, Some(field), false);
                }
            }
            _ => return false,
        }
        true
    }

    // Opens the name field for a new or renamed profile, closing any open one first.
    fn edit(&mut self, cx: &mut Cx, mode: EditMode, draft: &str) {
        self.close_editor(cx);
        let row = self.profiles.chips_row;
        self.editor = cx.scene().map(|scene| plant_editor(scene, row, mode, draft));
    }

    // Removes the name field if one is open.
    fn close_editor(&mut self, cx: &mut Cx) {
        if let (Some(editor), Some(scene)) = (self.editor.take(), cx.scene()) {
            scene.remove(editor.frame);
        }
    }

    // Closes the name field and creates or renames the profile from what was typed.
    fn commit(&mut self, cx: &mut Cx) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let draft = cx.scene().map(|scene| field::value(scene, editor.field)).unwrap_or_default();
        let mode = editor.mode;
        self.close_editor(cx);
        let id = self.props.game;
        match commit_of(Some(mode), &draft, self.profile(cx).as_ref()) {
            Commit::Nothing => {}
            Commit::Create(name) => store::create_profile(cx, id, &name, |cx, _, created| {
                if let Some(created) = created {
                    edit_work(cx, |work| work.created = Some(created.id));
                }
            }),
            Commit::Rename { profile_id, name } => store::rename_profile(cx, id, &profile_id, &name),
        }
        self.redraw(cx);
    }

    // Handles chip picks and the Apply, New, Rename, Duplicate and Delete buttons with its question.
    fn profiles_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut picked = None;
        for chip in self.profiles.chips.iter_mut() {
            if chip.event(cx, event) {
                picked = Some(chip.key.clone());
            }
        }
        if let Some(key) = picked {
            (self.selected, self.confirm_delete, self.menu) = (Some(key), false, None);
            self.redraw(cx);
            return true;
        }
        let (id, profile) = (self.props.game, self.profile(cx));
        let p = &mut self.profiles;
        if p.apply.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                apply(cx, id, profile, can_apply(&self.props));
            }
        } else if p.new.event(cx, event).is_some() {
            self.edit(cx, EditMode::New, "");
        } else if p.rename.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                self.edit(cx, EditMode::Rename, &profile.name);
            }
        } else if p.duplicate.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                store::duplicate_profile(cx, id, &profile.id);
            }
        } else if p.delete.event(cx, event).is_some() {
            self.confirm_delete = true;
        } else if p.yes.event(cx, event).is_some() {
            self.confirm_delete = false;
            if let Some(profile) = profile.as_ref() {
                store::remove_profile(cx, id, &profile.id);
                self.selected = None;
            }
        } else if p.no.event(cx, event).is_some() {
            self.confirm_delete = false;
        } else {
            return false;
        }
        self.redraw(cx);
        true
    }
}

// ------------ Overlay Mod Rows ------------
// The two lists of the drawer's Mods tab, their rows and the drags between them.
// A row's three-dot menu opens as a strip under it and asks before anything that cannot be undone.

// ------------ Mod Rows ------------
// A row in the profile's list has Remove and the switch; one in the installed list has the switch and a 26 px "···"
// button. A row being carried fades.

#[derive(Clone, Debug, PartialEq)]
pub struct StripView {
    pub items: Vec<(String, bool, bool)>,
    pub asking: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowView {
    pub entry: ModEntry,
    pub toggle: ToggleProps,
    pub locked: bool,
    pub draggable: bool,
    pub dragging: bool,
    pub strip: Option<StripView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowOut {
    Toggle(bool),
    Remove,
    More,
    Item(usize),
    Close,
    Yes,
}

struct Strip {
    node: NodeId,
    buttons: Vec<(ActionButton, RowOut)>,
}

struct ModRow {
    key: String,
    node: NodeId,
    row: NodeId,
    body: RowBody,
    toggle: Toggle,
    remove: Option<ActionButton>,
    more: Option<(NodeId, NodeId)>,
    strip: Option<Strip>,
    view: Option<RowView>,
    hovered: bool,
}

// Draws a row's three-dot menu button for its open, disabled and hovered state.
fn more_look(scene: &mut Scene, (node, dots): (NodeId, NodeId), open: bool, disabled: bool, hovered: bool, name: &str) {
    let (fill, border) = if open { (white(0.1), white(0.22)) } else { (white(0.04), white(0.1)) };
    let look = plate(fill, Some((border, false)), 7.0);
    let side = (Dim::Px(26.0), Dim::Px(26.0));
    let style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
    let access = Access {
        expanded: Some(open),
        ..Access::new(Role::Button, &tv("mods.row.more", &[("name", Arg::Text(name.to_string()))]))
    };
    scene.set_content(node, Content::Box(look));
    scene.set_style(node, style);
    scene.set_input(node, Input { disabled: false, inert: disabled, ..pressable(Focus::Stop, disabled) });
    scene.set_access(node, access);
    scene.set(node, Property::Opacity, if disabled { 0.4 } else { 1.0 });
    let ink = if open { Ink::fixed(white(1.0)) } else { Ink { rest: white(0.55), hover: white(0.85) } };
    let mut text = label("\u{b7}\u{b7}\u{b7}", super::sans(14.0, 400), ink.drawn(hovered));
    text.line_height = LineHeight::Times(1.0);
    scene.set_content(dots, Content::Text(text));
    ink_to(scene, dots, ink, hovered);
}

impl ModRow {
    // Plants a mod row with its body, switch and either Remove or the menu button for its list.
    fn plant(cx: &mut Cx, parent: NodeId, kind: ListKind, view: RowView) -> Option<ModRow> {
        let (node, row) = {
            let scene = cx.scene()?;
            let node = group(scene, parent, Style { direction: Direction::Column, ..flow() });
            let row = group(
                scene,
                node,
                Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(16.0, 10.0), ..flow() },
            );
            (node, row)
        };
        let body = RowBody::compact(cx, row, &view.entry);
        let remove = (kind == ListKind::Profile)
            .then(|| ActionButton::plant(cx, row, compact(t("common.remove"), Variant::Neutral, true)));
        let toggle = Toggle::plant(cx, row, view.toggle.clone());
        let more = match (kind, cx.scene()) {
            (ListKind::Installed, Some(scene)) => {
                let button = scene.add(row, plain_box());
                Some((button, words(scene, button, label("", super::sans(14.0, 400), white(1.0)))))
            }
            _ => None,
        };
        let key = view.entry.mod_id.clone();
        let mut made = ModRow { key, node, row, body, toggle, remove, more, strip: None, view: None, hovered: false };
        made.set(cx, view);
        Some(made)
    }

    // Redraws the row for a new view, refilling the strip and drag state only when they changed.
    fn set(&mut self, cx: &mut Cx, view: RowView) {
        self.body.set(cx, &view.entry);
        if self.view.as_ref() == Some(&view) {
            return;
        }
        let first = self.view.is_none();
        let was = self.view.take();
        self.toggle.set(cx, view.toggle.clone());
        if let Some(remove) = self.remove.as_mut() {
            remove.set(cx, compact(t("common.remove"), Variant::Neutral, view.locked));
        }
        if was.as_ref().map(|was| &was.strip) != Some(&view.strip) {
            self.fill_strip(cx, view.strip.clone());
        }
        if let Some(scene) = cx.scene() {
            if let Some(more) = self.more {
                more_look(scene, more, view.strip.is_some(), view.locked, self.hovered, &view.entry.name);
            }
            if first || was.as_ref().is_some_and(|was| was.draggable != view.draggable) {
                scene.set_input(self.row, drag_input(view.draggable));
                scene.set_input(self.body.hint.node, drag_input(view.draggable));
            }
            if first || was.as_ref().is_some_and(|was| was.dragging != view.dragging) {
                fade_dragged(scene, self.node, view.dragging);
            }
        }
        self.view = Some(view);
    }

    // Replaces the row's menu strip with its actions, or with the question and Yes and No.
    fn fill_strip(&mut self, cx: &mut Cx, wanted: Option<StripView>) {
        if let Some(old) = self.strip.take() {
            for (button, _) in old.buttons {
                button.remove(cx);
            }
            if let Some(scene) = cx.scene() {
                scene.remove(old.node);
            }
        }
        let Some(view) = wanted else {
            return;
        };
        let Some(node) = cx.scene().map(|scene| {
            let node = scene.add(self.node, Content::Box(plate(black(0.2), None, 0.0)));
            scene.set_style(node, Style { padding: pad(16.0, 8.0), ..line(8.0, true) });
            node
        }) else {
            return;
        };
        let mut buttons = Vec::new();
        let plain = |text: String, out: RowOut| (compact(text, Variant::Neutral, false), out);
        let wanted: Vec<(ButtonProps, RowOut)> = match &view.asking {
            Some(text) => {
                if let Some(scene) = cx.scene() {
                    let mut look = label(text, super::sans(12.0, 400), white(0.7));
                    look.wrap = Some(100_000.0);
                    let ask = words(scene, node, look);
                    scene.set_style(
                        ask,
                        Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
                    );
                }
                vec![
                    (compact(t("common.yes"), Variant::Danger, false), RowOut::Yes),
                    plain(t("common.no"), RowOut::Close),
                ]
            }
            None => {
                let items = view.items.iter().enumerate().map(|(at, (text, danger, disabled))| {
                    let variant = if *danger { Variant::Danger } else { Variant::Neutral };
                    (compact(text.clone(), variant, *disabled), RowOut::Item(at))
                });
                items.collect()
            }
        };
        for (props, out) in wanted {
            buttons.push((ActionButton::plant(cx, node, props), out));
        }
        if view.asking.is_none() {
            let holder = cx.scene().map_or(node, |scene| {
                let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                group(scene, node, Style { margin, ..flow() })
            });
            buttons.push((
                ActionButton::plant(cx, holder, compact(t("common.close"), Variant::Neutral, false)),
                RowOut::Close,
            ));
        }
        self.strip = Some(Strip { node, buttons });
    }

    // Tells whether a node is the row or its name, the parts a drag may start from.
    fn grabbed(&self, node: NodeId) -> bool {
        node == self.row || node == self.body.hint.node
    }

    // Passes an event to the row's parts and returns what the user asked of the row, if anything.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        self.body.event(cx, event);
        if let Some(on) = self.toggle.event(cx, event) {
            return Some(RowOut::Toggle(on));
        }
        if self.remove.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            return Some(RowOut::Remove);
        }
        if let Some(strip) = self.strip.as_mut() {
            let picked = strip.buttons.iter_mut().find_map(|(button, out)| button.event(cx, event).map(|_| *out));
            if picked.is_some() {
                return picked;
            }
        }
        let (button, dots) = self.more?;
        if let Event::Hover { node, on } = event {
            if *node == button {
                self.hovered = *on;
                if let (Some(view), Some(scene)) = (self.view.as_ref(), cx.scene()) {
                    more_look(scene, (button, dots), view.strip.is_some(), view.locked, self.hovered, &view.entry.name);
                }
            }
            return None;
        }
        let locked = self.view.as_ref().is_none_or(|view| view.locked);
        (!locked && activated(cx, button, event)).then_some(RowOut::More)
    }

    // Removes the row with its strip and body.
    fn remove(mut self, cx: &mut Cx) {
        self.fill_strip(cx, None);
        self.body.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Lists ------------
// Each list shows a loading line, a dashed box when empty, or its rows kept by mod in the new order.
// A press on a row's body or name starts a drag when the panel allows one.

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Loading,
    Empty(String),
    Rows(Vec<RowView>),
}

enum ModsBody {
    Loading(NodeId),
    Empty(Empty, String),
    Rows(GroupBox, Vec<ModRow>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListOut {
    Row(String, RowOut),
    Grab(String, (f32, f32)),
}

pub struct ModList {
    kind: ListKind,
    pub section: ModSection,
    body: Option<ModsBody>,
}

// Tells whether the list's current body already has the wanted shape and can be kept.
fn same(body: &ModsBody, shape: &Shape) -> bool {
    match (body, shape) {
        (ModsBody::Loading(_), Shape::Loading) | (ModsBody::Rows(..), Shape::Rows(_)) => true,
        (ModsBody::Empty(_, had), Shape::Empty(text)) => had == text,
        _ => false,
    }
}

impl ModList {
    // Plants an empty compact list section with its title.
    pub fn plant(cx: &mut Cx, parent: NodeId, kind: ListKind, title: String) -> ModList {
        let props = SectionProps { title, count: None, tone: Some(Tone::Rest) };
        ModList { kind, section: ModSection::compact(cx, parent, props), body: None }
    }

    // Sets the section and swaps its body when the shape changed, then fills in the rows.
    pub fn update(&mut self, cx: &mut Cx, props: SectionProps, shape: Shape) {
        self.section.set(cx, props);
        if !self.body.as_ref().is_some_and(|body| same(body, &shape)) {
            if let Some(body) = self.body.take() {
                drop_mods_body(cx, body);
            }
            let parent = self.section.node;
            self.body = match &shape {
                Shape::Loading => cx.scene().map(|scene| ModsBody::Loading(loading_line(scene, parent))),
                Shape::Empty(text) => Some(ModsBody::Empty(Empty::compact(cx, parent, text.clone()), text.clone())),
                Shape::Rows(_) => {
                    Some(ModsBody::Rows(GroupBox::plant(cx, parent, BoxProps { compact: true }), Vec::new()))
                }
            };
        }
        if let (Some(ModsBody::Rows(group, rows)), Shape::Rows(wanted)) = (self.body.as_mut(), shape) {
            fill_rows(cx, group.node, self.kind, rows, wanted);
        }
    }

    // Returns a drag start on a row or what a row asked for, or nothing outside the rows.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let Some(ModsBody::Rows(_, rows)) = self.body.as_mut() else {
            return None;
        };
        if let Event::Drag { node, phase: Phase::Start, x, y } = event {
            let row = rows.iter().find(|row| row.grabbed(*node))?;
            return Some(ListOut::Grab(row.key.clone(), (*x, *y)));
        }
        let everyone = shared(event);
        let mut picked = None;
        for row in rows.iter_mut() {
            if let Some(out) = row.event(cx, event) {
                picked = Some(ListOut::Row(row.key.clone(), out));
                if !everyone {
                    break;
                }
            }
        }
        picked
    }

    // Removes the list with its body and section.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(body) = self.body.take() {
            drop_mods_body(cx, body);
        }
        self.section.remove(cx);
    }
}

// Removes a list body with everything it holds.
fn drop_mods_body(cx: &mut Cx, body: ModsBody) {
    match body {
        ModsBody::Loading(node) => {
            if let Some(scene) = cx.scene() {
                scene.remove(node);
            }
        }
        ModsBody::Empty(empty, _) => empty.remove(cx),
        ModsBody::Rows(group, rows) => {
            for row in rows {
                row.remove(cx);
            }
            group.remove(cx);
        }
    }
}

// Keeps the rows by mod, adds new ones, drops gone ones and reorders only when the order changed.
fn fill_rows(cx: &mut Cx, group: NodeId, kind: ListKind, rows: &mut Vec<ModRow>, wanted: Vec<RowView>) {
    let mut old = std::mem::take(rows);
    let before: Vec<String> = old.iter().map(|row| row.key.clone()).collect();
    let mut kept = Vec::with_capacity(wanted.len());
    for view in wanted {
        match old.iter().position(|row| row.key == view.entry.mod_id) {
            Some(at) => {
                let mut row = old.remove(at);
                row.set(cx, view);
                kept.push(row);
            }
            None => kept.extend(ModRow::plant(cx, group, kind, view)),
        }
    }
    for row in old {
        row.remove(cx);
    }
    let moved = !before.iter().map(String::as_str).eq(kept.iter().map(|row| row.key.as_str()));
    if let (true, Some(scene)) = (moved, cx.scene()) {
        for (at, row) in kept.iter().enumerate() {
            scene.reorder(row.node, at);
        }
    }
    *rows = kept;
}

// ------------ Filling The Lists ------------
// The profile's mods and every installed one, by name and narrowed by the filter, with what each row's switch
// does, whether it can be dragged, and the open menu's strip; then the drags between them and what a row asks for.

struct Lists<'a> {
    listed: &'a [ModEntry],
    loaded: bool,
    profiles_loaded: bool,
    active: &'a str,
    profile: Option<&'a ModProfile>,
}

impl OverlayMods {
    // Fills both lists, filtered and by name, with each row's switch, drag state and open menu strip.
    fn dress_lists(&mut self, cx: &mut Cx, lists: &Lists, locked: bool, toggling: &HashSet<String>) {
        let query = query_of(&self.search);
        let installed = by_name(lists.listed);
        let members = profile_members(lists.listed, lists.profile, &query);
        let visible: Vec<&ModEntry> = installed.iter().filter(|entry| matches(entry, &query)).collect();
        let dragged = self.drag.dragging().map(|(key, from)| (key.to_string(), from));
        let over = self.drag.over();
        let tone_of = |armed: ListKind| tone(dragged.as_ref().is_some_and(|(_, from)| *from == armed), over);
        let open = self.menu.clone();
        let strip = match open.as_ref().and_then(|menu| installed.iter().find(|entry| entry.mod_id == menu.key)) {
            Some(entry) => {
                let items = items_for(entry, lists.profile, &members.in_profile);
                let asking = open.as_ref().and_then(|menu| menu.ask).map(question);
                let buttons = items.iter().map(|item| {
                    let danger = item.ask().is_some();
                    (item.label(), danger, !danger && locked)
                });
                Some(StripView { items: buttons.collect(), asking })
            }
            None => None,
        };
        let view = |entry: &ModEntry, kind: ListKind| {
            let (_, toggle) = toggle_for(entry, lists.profile, lists.active, locked, toggling, &members.in_profile);
            let joined = members.in_profile.contains(&entry.mod_id);
            RowView {
                entry: entry.clone(),
                toggle,
                locked,
                draggable: lists.profile.is_some() && (kind == ListKind::Profile || !joined),
                dragging: dragged.as_ref().is_some_and(|(key, _)| *key == entry.mod_id),
                strip: strip.clone().filter(|_| {
                    kind == ListKind::Installed && open.as_ref().is_some_and(|menu| menu.key == entry.mod_id)
                }),
            }
        };
        let ready = lists.loaded && lists.profiles_loaded;
        let profile_shape = match lists.profile {
            _ if !ready => Shape::Loading,
            None => Shape::Empty(t("overlay.mods.pickProfile")),
            Some(_) if members.members.is_empty() => Shape::Empty(t("overlay.mods.profileEmpty")),
            Some(_) if members.shown.is_empty() => Shape::Empty(t("overlay.mods.noMatch")),
            Some(_) => Shape::Rows(members.shown.iter().map(|entry| view(entry, ListKind::Profile)).collect()),
        };
        let profile_count = (lists.loaded && lists.profile.is_some()).then_some(members.members.len());
        let title = t("mods.list.inProfile.title");
        let props = SectionProps { title, count: profile_count, tone: Some(tone_of(ListKind::Installed)) };
        self.in_profile.update(cx, props, profile_shape);
        let installed_shape = if !lists.loaded {
            Shape::Loading
        } else if installed.is_empty() {
            Shape::Empty(t("overlay.mods.noneInstalled"))
        } else if visible.is_empty() {
            Shape::Empty(t("overlay.mods.noMatch"))
        } else {
            Shape::Rows(visible.iter().map(|entry| view(entry, ListKind::Installed)).collect())
        };
        let count = lists.loaded.then_some(installed.len());
        let props =
            SectionProps { title: t("mods.list.installed.title"), count, tone: Some(tone_of(ListKind::Profile)) };
        self.installed.update(cx, props, installed_shape);
        let carried = dragged.and_then(|(key, _)| installed.into_iter().find(|entry| entry.mod_id == key));
        self.drag.refresh(cx, carried.as_ref());
    }

    // Runs a row drag and moves the mod into or out of the profile when it is dropped.
    fn drag_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.drag.ghost_event(cx, event) {
            return true;
        }
        if !matches!(event, Event::Drag { .. } | Event::Key(_)) {
            return false;
        }
        let Some(key) = self.drag.pressed().map(str::to_string) else {
            return false;
        };
        let (profile_node, installed_node) = (self.in_profile.section.node, self.installed.section.node);
        let targets =
            cx.scene().map_or((None, None), |scene| (scene.bounds(profile_node), scene.bounds(installed_node)));
        let entry = entry_of(cx, &key);
        let was = self.drag.dragging().is_some();
        let Some(out) = self.drag.event(cx, event, targets, entry.as_ref()) else {
            return matches!(event, Event::Drag { .. });
        };
        if !was && self.drag.dragging().is_some() {
            self.menu = None;
        }
        if let (DragOut::Dropped { from }, Some(entry), Some(profile)) = (out, entry, self.profile(cx)) {
            set_membership(cx, self.props.game, &profile.id, &entry.mod_id, from == ListKind::Installed);
        }
        self.redraw(cx);
        true
    }

    // Acts on what a row asked for: starting a drag, switching, removing, or a menu action.
    fn lists_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let from_profile = self.in_profile.event(cx, event).map(|out| (out, ListKind::Profile));
        let from_installed = self.installed.event(cx, event).map(|out| (out, ListKind::Installed));
        let Some((out, from)) = from_profile.or(from_installed) else {
            return false;
        };
        let (id, profile) = (self.props.game, self.profile(cx));
        let in_profile: HashSet<String> =
            profile.as_ref().map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        let locked = {
            let busy = cx.ui.slot::<Work>().busy;
            let loaded = cx.stores.mods.loaded_game.as_deref() == Some(id.as_str());
            held(
                busy,
                cx.stores.profiles.applying.is_some(),
                loaded,
                cx.stores.profiles.loaded_game.as_deref() == Some(id.as_str()),
            )
        };
        let (key, out) = match out {
            ListOut::Grab(key, at) => {
                if !locked && profile.is_some() && !(from == ListKind::Installed && in_profile.contains(&key)) {
                    self.drag.start(&key, from, at);
                }
                return true;
            }
            ListOut::Row(key, out) => (key, out),
        };
        let Some(entry) = entry_of(cx, &key) else {
            return true;
        };
        let profile_id = profile.as_ref().map(|p| p.id.clone()).unwrap_or_default();
        let joined = in_profile.contains(&entry.mod_id);
        match out {
            RowOut::Toggle(on) => {
                let active = cx.stores.profiles.active_id.clone();
                let toggling = cx.ui.slot::<Work>().toggling.clone();
                match toggle_for(&entry, profile.as_ref(), &active, locked, &toggling, &in_profile).0 {
                    Switch::Enable => toggle_mod(cx, id, &entry, on),
                    Switch::Include => set_membership(cx, id, &profile_id, &entry.mod_id, on),
                }
            }
            RowOut::Remove => set_membership(cx, id, &profile_id, &entry.mod_id, false),
            RowOut::More => {
                let open = self.menu.as_ref().is_some_and(|menu| menu.key == key);
                self.menu = (!open).then_some(RowMenu { key, ask: None });
            }
            RowOut::Item(at) => {
                let item = items_for(&entry, profile.as_ref(), &in_profile).into_iter().nth(at);
                self.menu = item.as_ref().and_then(Item::ask).map(|ask| RowMenu { key, ask: Some(ask) });
                if item.as_ref().is_some_and(|item| matches!(item, Item::Membership { .. })) {
                    set_membership(cx, id, &profile_id, &entry.mod_id, !joined);
                }
            }
            RowOut::Close => self.menu = None,
            RowOut::Yes => match self.menu.take().and_then(|menu| menu.ask) {
                Some(Ask::Uninstall) => uninstall(cx, id, &entry),
                None => {}
            },
        }
        self.redraw(cx);
        true
    }
}

// ------------ Overlay Settings ------------
// The overlay's Settings tab: mod support, NSFW and Discord switches, the helper's status and a way to the launcher.
// Overlay shortcuts and the mod loader's keys can be rebound here, each with a Reset to its default.

const SETTINGS_RELAXED: LineHeight = LineHeight::Times(1.625);
const DESCRIPTION_MEASURE: f32 = 54.0;
const BOX_RADIUS: f32 = 10.0;
const SOFT_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const CANCEL_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const RING: Shadow = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.3), inset: false };
const HELPER_NOTES: [(&str, &str); 4] = [
    ("starting", "overlay.settings.helperStarting"),
    ("failed", "overlay.settings.helperFailed"),
    ("mismatched", "overlay.settings.helperMismatched"),
    ("idle", "overlay.settings.helperIdle"),
];

// ------------ What It Says ------------
// The helper's warning lines (its state, keys Windows would not give, keys Peebify cannot use) with its own error
// line apart, each shortcut button's screen reader name, and the default a row offers to go back to.

// Returns the helper's warning lines and its own error line, or nothing before its status is read.
pub fn helper_lines(status: Option<&OverlayStatus>) -> (Vec<String>, Option<String>) {
    let Some(status) = status else {
        return (Vec::new(), None);
    };
    let state = status.state.as_deref().unwrap_or("idle");
    let note = HELPER_NOTES.iter().find(|(known, _)| *known == state).map(|(_, key)| t(key));
    let listed = |key: &str, keys: &[String]| {
        let joined = keys.iter().map(|key| spaced_accelerator(key)).collect::<Vec<_>>().join(", ");
        (!keys.is_empty()).then(|| tv(key, &[("count", Arg::Number(keys.len() as f64)), ("keys", Arg::Text(joined))]))
    };
    let lines = [
        note,
        listed("overlay.settings.blocked", &status.unregistered),
        listed("overlay.settings.invalid", &status.invalid),
    ];
    let error = status.error.clone().filter(|error| !error.is_empty());
    (lines.into_iter().flatten().collect(), error)
}

// Returns a shortcut button's screen reader name for listening, unset or its current keys.
pub fn shortcut_name(label: &str, accelerator: &str, capturing: bool) -> String {
    let named = ("label", Arg::Text(label.to_string()));
    if capturing {
        return tv("overlay.settings.shortcutCapturing", &[named]);
    }
    if accelerator.is_empty() {
        return tv("overlay.settings.shortcutUnset", &[named]);
    }
    tv("overlay.settings.shortcutCurrent", &[named, ("shortcut", Arg::Text(spaced_accelerator(accelerator)))])
}

// Returns the default a row offers to go back to, or none when it already uses it.
pub fn shortcut_fallback(accelerator: &str, default: Option<&str>, loader: bool) -> Option<String> {
    match (loader, default) {
        (false, Some(default)) => (accelerator != default).then(|| default.to_string()),
        (true, Some(default)) => (!default.is_empty() && accelerator != default).then(|| default.to_string()),
        (_, None) => None,
    }
}

// Returns the overlay settings, sorted, so a change to any of them can be spotted.
fn watched(stores: &Stores) -> Vec<(String, String)> {
    let overlay = |key: &str| key.starts_with("overlay") || key.starts_with("behavior.overlay");
    let mut kept: Vec<(String, String)> = stores
        .settings
        .values
        .iter()
        .filter(|(key, _)| overlay(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    kept.sort();
    kept
}

// Reads the helper's status again and marks the overlay changed the first time it arrives.
fn reload_status(cx: &mut Cx, read: &Rc<Cell<bool>>) {
    let read = read.clone();
    get_overlay_status(cx, move |cx, _, status| {
        store::set_status(cx.stores, status);
        if !read.replace(true) {
            cx.stores.changed.insert(Changed::OVERLAY);
        }
    });
}

// Reads the overlay config, the helper's status and the game's loader settings again.
fn refresh(cx: &mut Cx, game: GameId, read: &Rc<Cell<bool>>) {
    store::reload_config(cx);
    reload_status(cx, read);
    store::reload_loader(cx, game);
}

// ------------ Small Pieces ------------
// Text that wraps in its column, a slot that keeps a part's place and shows only while it holds something, the
// amber and red notice boxes, and a plain button whose words brighten on hover.

// Builds a text look that wraps in its column with relaxed line spacing.
fn wrapped(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, super::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPS), SETTINGS_RELAXED);
    look
}

// Adds a hidden slot that keeps a part's place until it holds something.
fn slot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { display: Display::None, ..column(0.0) });
    node
}

// Shows or hides a slot.
fn open_slot(scene: &mut Scene, slot: NodeId, open: bool) {
    let display = if open { Display::Flex } else { Display::None };
    scene.set_style(slot, Style { display, ..column(0.0) });
}

// Adds a tinted notice box in the given tone, with a warning icon when asked.
fn notice(scene: &mut Scene, parent: NodeId, tone: Color, icon: bool) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(tinted(tone, 0.08), Some((tinted(tone, 0.3), false)), BOX_RADIUS)));
    let padding = Edges { top: 13.0, right: 17.0, bottom: 13.0, left: 17.0 };
    scene.set_style(node, Style { align: Align::Start, gap: (12.0, 0.0), padding, ..flow() });
    if icon {
        let glyph = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 16.0, spin: false }, WARNING);
        let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(glyph, Style { size: (Dim::Px(16.0), Dim::Px(16.0)), margin, shrink: 0.0, ..flow() });
    }
    node
}

// Adds the amber helper notice with its warning lines and its error line set apart.
fn helper_box(scene: &mut Scene, parent: NodeId, lines: &[String], error: Option<&str>) -> NodeId {
    let node = notice(scene, parent, AMBER, true);
    let text = scene.add(node, Content::Group);
    scene.set_style(text, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(0.0) });
    for line in lines {
        words(scene, text, wrapped(line, 12.5, 400, WARNING));
    }
    if let Some(error) = error {
        let line = words(scene, text, wrapped(error, 12.5, 400, white(0.5)));
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { margin, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    }
    scene.set_access(node, Access::new(Role::Status, ""));
    node
}

// Adds an amber notice with one wrapped line.
fn warning_box(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    let node = notice(scene, parent, AMBER, true);
    let line = words(scene, node, wrapped(text, 12.5, 400, WARNING));
    scene.set_style(line, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Adds a red notice with one wrapped line that screen readers announce.
fn alert_box(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    let node = notice(scene, parent, RED, false);
    let line = words(scene, node, wrapped(text, 12.5, 400, DANGER_SOFT));
    scene.set_style(line, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_access(node, Access::new(Role::Alert, text));
    node
}

struct TextButton {
    node: NodeId,
    text: NodeId,
    ink: Ink,
    hovered: bool,
}

impl TextButton {
    // Plants a plain button whose box lights on hover.
    fn plant(scene: &mut Scene, parent: NodeId, rest: BoxLook, hover: BoxLook, padding: Edges<f32>) -> TextButton {
        let node = scene.add(parent, Content::Box(rest.clone()));
        scene.set_style(node, Style { padding, shrink: 0.0, ..flow() });
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, hover, None));
        let text = words(scene, node, label("", super::sans(12.0, 400), white(1.0)));
        TextButton { node, text, ink: Ink::fixed(white(1.0)), hovered: false }
    }

    // Sets the button's words, font, colour and screen reader name.
    fn dress(&mut self, scene: &mut Scene, text: &str, font: peebify_ui::text::Font, ink: Ink, name: &str) {
        self.ink = ink;
        scene.set_content(self.text, Content::Text(label(text, font, ink.drawn(false))));
        scene.set_access(self.node, Access::new(Role::Button, name));
        ink_to(scene, self.text, ink, self.hovered);
    }

    // Brightens the words on hover and tells whether the button was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let ink = self.ink;
                if let Some(scene) = cx.scene() {
                    ink_to(scene, self.text, ink, *on);
                }
            }
            return false;
        }
        activated(cx, self.node, event)
    }
}

// ------------ Shortcut Rows ------------
// A row per shortcut: its name and a note, then a Reset button when it differs from its default and the shortcut
// button, red when Windows would not give the key and ringed while it listens.

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    title: String,
    description: Option<String>,
    accelerator: String,
    fallback: Option<String>,
    capturing: bool,
    blocked: bool,
}

// Returns the shortcut button's rest and hover boxes and text colour, ringed or red as needed.
pub fn shortcut_frame(capturing: bool, blocked: bool) -> (BoxLook, BoxLook, Color) {
    match (capturing, blocked) {
        (true, _) => {
            let rest = BoxLook { shadows: vec![RING], ..plate(white(0.16), None, RADIUS_SMALL) };
            (rest.clone(), rest, white(1.0))
        }
        (false, true) => {
            (plate(tinted(RED, 0.15), None, RADIUS_SMALL), plate(tinted(RED, 0.25), None, RADIUS_SMALL), DANGER_SOFT)
        }
        (false, false) => (plate(white(0.08), None, RADIUS_SMALL), plate(white(0.14), None, RADIUS_SMALL), white(0.75)),
    }
}

struct ShortcutRow {
    id: String,
    loader: bool,
    node: NodeId,
    title: NodeId,
    left: NodeId,
    description: Option<NodeId>,
    right: NodeId,
    reset: Option<TextButton>,
    button: NodeId,
    shown: NodeId,
    look: Option<RowLook>,
}

impl ShortcutRow {
    // Plants an empty shortcut row with its title and shortcut button.
    fn plant(scene: &mut Scene, parent: NodeId, id: &str, loader: bool) -> ShortcutRow {
        let node = scene.add(parent, Content::Group);
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        let row = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(node, row);
        let left = scene.add(node, Content::Group);
        scene.set_style(left, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(0.0) });
        let title = words(scene, left, label("", super::sans(12.5, 400), white(0.78)));
        let right = scene.add(node, Content::Group);
        scene.set_style(right, Style { align: Align::Center, gap: (8.0, 0.0), shrink: 0.0, ..flow() });
        let button = scene.add(right, Content::Box(plate(white(0.08), None, RADIUS_SMALL)));
        let padding = Edges { top: 4.0, right: 9.0, bottom: 4.0, left: 9.0 };
        scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
        scene.set_input(button, pressable(Focus::Stop, false));
        let shown = words(scene, button, label("", super::mono(11.0, 400), white(0.75)));
        ShortcutRow {
            id: id.to_string(),
            loader,
            node,
            title,
            left,
            description: None,
            right,
            reset: None,
            button,
            shown,
            look: None,
        }
    }

    // Redraws the row's title, note, Reset button and shortcut button, skipping an unchanged look.
    fn dress(&mut self, scene: &mut Scene, look: RowLook, measure: f32) {
        if self.look.as_ref() == Some(&look) {
            return;
        }
        scene.set_content(self.title, Content::Text(label(&look.title, super::sans(12.5, 400), white(0.78))));
        match (&look.description, self.description) {
            (Some(text), at) => {
                let node =
                    at.unwrap_or_else(|| words(scene, self.left, label("", super::sans(11.5, 400), white(0.55))));
                let room = DESCRIPTION_MEASURE * measure;
                let mut line = label(text, super::sans(11.5, 400), white(0.55));
                (line.wrap, line.line_height) = (Some(room), LineHeight::Times(1.45));
                scene.set_content(node, Content::Text(line));
                let margin = Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(node, Style { margin, max: (Dim::Px(room), Dim::Auto), ..flow() });
                self.description = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.description = None;
            }
            (None, None) => {}
        }
        match (look.fallback.is_some(), self.reset.as_mut()) {
            (true, existing) => {
                let reset = match existing {
                    Some(reset) => reset,
                    None => {
                        let rest =
                            BoxLook { radius: plate(white(0.0), None, RADIUS_SMALL).radius, ..BoxLook::default() };
                        let padding = Edges { top: 4.0, right: 8.0, bottom: 4.0, left: 8.0 };
                        let made = TextButton::plant(scene, self.right, rest.clone(), rest, padding);
                        scene.reorder(made.node, 0);
                        self.reset.insert(made)
                    }
                };
                let name = tv("overlay.settings.resetShortcut", &[("label", Arg::Text(look.title.clone()))]);
                reset.dress(scene, &t("overlay.settings.reset"), super::sans(11.0, 400), SOFT_INK, &name);
            }
            (false, _) => {
                if let Some(reset) = self.reset.take() {
                    scene.remove(reset.node);
                }
            }
        }
        let (rest, hover, ink) = shortcut_frame(look.capturing, look.blocked);
        scene.set_content(self.button, Content::Box(rest.clone()));
        scene.set_states(self.button, lit(&rest, hover, None));
        let shown =
            if look.capturing { t("overlay.settings.pressShortcut") } else { spaced_accelerator(&look.accelerator) };
        let mut text = label(&shown, super::mono(11.0, 400), ink);
        text.tabular = true;
        scene.set_content(self.shown, Content::Text(text));
        let name = shortcut_name(&look.title, &look.accelerator, look.capturing);
        scene.set_access(self.button, Access::new(Role::Button, &name));
        self.look = Some(look);
    }
}

// ------------ Sections ------------
// A small uppercase heading over a compact box, and the cards and toggles of the General group.

struct Section {
    label: Option<GroupLabel>,
    group: GroupBox,
}

impl Section {
    // Plants a section with a compact box and, when asked, a small heading over it.
    fn plant(cx: &mut Cx, parent: NodeId, labelled: bool) -> Section {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, column(8.0));
            node
        });
        let label =
            labelled.then(|| GroupLabel::plant(cx, node, LabelProps { compact: true, ..LabelProps::default() }));
        let group = GroupBox::plant(cx, node, BoxProps { compact: true });
        Section { label, group }
    }

    // Sets the section heading's text when it has one.
    fn title(&mut self, cx: &mut Cx, key: &str) {
        if let Some(label) = self.label.as_mut() {
            label.set(cx, LabelProps { label: t(key), hint: None, compact: true });
        }
    }
}

struct SettingSwitch {
    key: &'static str,
    title: &'static str,
    description: &'static str,
    card: SettingCard,
    toggle: Toggle,
}

impl SettingSwitch {
    // Plants a setting card with a compact switch for the given setting.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        key: &'static str,
        title: &'static str,
        description: &'static str,
    ) -> SettingSwitch {
        let card = SettingCard::plant(cx, parent, CardProps { compact: true, ..CardProps::default() });
        let toggle = Toggle::plant(cx, card.control, ToggleProps { compact: true, ..ToggleProps::default() });
        SettingSwitch { key, title, description, card, toggle }
    }

    // Fills in the card's words and sets the switch from the saved setting.
    fn dress(&mut self, cx: &mut Cx, disabled: bool) {
        let title = t(self.title);
        let card = CardProps {
            title: title.clone(),
            description: Some(t(self.description)),
            compact: true,
            ..CardProps::default()
        };
        self.card.set(cx, card);
        let checked = cx.stores.settings.value(self.key) == "true";
        self.toggle.set(cx, ToggleProps { checked, disabled, aria: Some(title), compact: true });
    }
}

struct Confirm {
    node: NodeId,
    cancel: TextButton,
    enable: TextButton,
}

impl Confirm {
    // Plants the red risk warning with Cancel and Enable shown before mod support turns on.
    fn plant(scene: &mut Scene, parent: NodeId) -> Confirm {
        let node = scene.add(parent, Content::Box(plate(tinted(RED, 0.06), None, 0.0)));
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        scene.set_style(node, Style { padding, ..column(12.0) });
        words(scene, node, wrapped(&t(MOD_RISK_WARNING), 12.0, 400, DANGER_SOFT));
        let row = scene.add(node, Content::Group);
        scene.set_style(row, Style { justify: Align::End, gap: (8.0, 0.0), ..flow() });
        let padding = Edges { top: 7.0, right: 13.0, bottom: 7.0, left: 13.0 };
        let clear = BoxLook { radius: plate(white(0.0), None, RADIUS_TILE).radius, ..BoxLook::default() };
        let mut cancel = TextButton::plant(scene, row, clear.clone(), clear, padding);
        let border = Some((tinted(RED, 0.4), false));
        let (rest, hover) =
            (plate(tinted(RED, 0.15), border, RADIUS_TILE), plate(tinted(RED, 0.25), border, RADIUS_TILE));
        let mut enable = TextButton::plant(scene, row, rest, hover, padding);
        let (no, yes) = (t("common.cancel"), t("overlay.settings.enableMods"));
        cancel.dress(scene, &no, super::sans(12.0, 400), CANCEL_INK, &no);
        enable.dress(scene, &yes, super::sans(12.0, 500), Ink::fixed(DANGER_SOFT), &yes);
        Confirm { node, cancel, enable }
    }
}

// ------------ The Panel ------------

#[derive(Clone, Debug, Default, PartialEq)]
struct Said {
    rejected: Option<String>,
    warning: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SettingsDrawn {
    helper: (Vec<String>, Option<String>),
    said: Said,
    capturing: bool,
    confirm: bool,
}

pub struct OverlaySettings {
    nodes: (NodeId, NodeId),
    titles: (NodeId, NodeId),
    game: GameId,
    usable: bool,
    helper: NodeId,
    helper_box: Option<NodeId>,
    mod_support: SettingSwitch,
    confirm_slot: NodeId,
    confirm: Option<Confirm>,
    nsfw: SettingSwitch,
    discord: SettingSwitch,
    shortcuts: Section,
    rows: Vec<ShortcutRow>,
    loader_slot: NodeId,
    loader: Section,
    loader_rows: Vec<ShortcutRow>,
    note_slot: NodeId,
    note: NodeId,
    rejected_slot: NodeId,
    warning_slot: NodeId,
    shown_said: (Option<NodeId>, Option<NodeId>),
    else_title: NodeId,
    else_text: NodeId,
    launcher: TextButton,
    capture: ShortcutCapture,
    said: Rc<RefCell<Said>>,
    status_read: Rc<Cell<bool>>,
    confirm_mods: bool,
    watched: Vec<(String, String)>,
    opened: bool,
    drawn: Option<SettingsDrawn>,
}

// Returns the store changes the Settings tab redraws on.
pub fn settings_reads() -> Changed {
    Changed::OVERLAY | Changed::LOADER | Changed::SETTINGS | Changed::LANGUAGE
}

// Returns the rest and hover boxes of the Open launcher button.
fn launcher_looks() -> (BoxLook, BoxLook) {
    let line = Some((white(0.15), false));
    (plate(white(0.06), line, RADIUS_TILE), plate(white(0.1), line, RADIUS_TILE))
}

// Returns the width of one digit in the note font, never below one.
fn settings_measure_of(cx: &mut Cx) -> f32 {
    Stage::of(cx.ui).measure(&label("0", super::sans(11.5, 400), white(1.0)), 1.0).width.max(1.0)
}

impl OverlaySettings {
    // Plants the Settings tab across both columns and reads the overlay state it shows.
    pub fn plant(cx: &mut Cx, room: Room, props: &PanelProps) -> Result<OverlaySettings, String> {
        let gone = || "the drawer's scene is gone".to_string();
        let scene = cx.scene().ok_or_else(gone)?;
        let titles = (heading(scene, room.left.head), heading(scene, room.right.head));
        let node = scene.add(room.left.body, Content::Group);
        scene.set_style(node, column(12.0));
        let side = scene.add(room.right.body, Content::Group);
        scene.set_style(side, column(12.0));
        let helper = slot(scene, node);
        let general = Section::plant(cx, node, false);
        let group = general.group.node;
        let mod_support = SettingSwitch::plant(
            cx,
            group,
            "modsEnabled",
            "overlay.settings.modSupport",
            "overlay.settings.modSupportDescription",
        );
        let confirm_slot = slot(cx.scene().ok_or_else(gone)?, group);
        let nsfw = SettingSwitch::plant(
            cx,
            group,
            "showNsfwMods",
            "overlay.settings.nsfw",
            "overlay.settings.nsfwDescription",
        );
        let discord = SettingSwitch::plant(
            cx,
            group,
            "discordPresence",
            "overlay.settings.discordPresence",
            "overlay.settings.discordPresenceDescription",
        );
        let shortcuts = Section::plant(cx, side, false);
        let loader_slot = slot(cx.scene().ok_or_else(gone)?, side);
        let loader = Section::plant(cx, loader_slot, true);
        let scene = cx.scene().ok_or_else(gone)?;
        let note_slot = slot(scene, side);
        let note = words(scene, note_slot, wrapped("", 11.5, 400, white(0.55)));
        let rejected_slot = slot(scene, side);
        let warning_slot = slot(scene, side);
        let card = scene.add(node, Content::Box(plate(white(0.045), Some((white(0.08), false)), BOX_RADIUS)));
        let padding = Edges { top: 15.0, right: 17.0, bottom: 15.0, left: 17.0 };
        scene.set_style(
            card,
            Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() },
        );
        let left = scene.add(card, Content::Group);
        scene.set_style(left, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(3.0) });
        let else_title = words(scene, left, label("", super::sans(13.0, 500), white(1.0)));
        let else_text = words(scene, left, wrapped("", 11.5, 400, white(0.55)));
        let (rest, hover) = launcher_looks();
        let padding = Edges { top: 8.0, right: 14.0, bottom: 8.0, left: 14.0 };
        let launcher = TextButton::plant(scene, card, rest, hover, padding);
        let status_read = Rc::new(Cell::new(false));
        let mut settings = OverlaySettings {
            nodes: (node, side),
            titles,
            game: props.game,
            usable: props.mods_usable,
            helper,
            helper_box: None,
            mod_support,
            confirm_slot,
            confirm: None,
            nsfw,
            discord,
            shortcuts,
            rows: Vec::new(),
            loader_slot,
            loader,
            loader_rows: Vec::new(),
            note_slot,
            note,
            rejected_slot,
            warning_slot,
            shown_said: (None, None),
            else_title,
            else_text,
            launcher,
            capture: ShortcutCapture::default(),
            said: Rc::default(),
            status_read,
            confirm_mods: false,
            watched: watched(cx.stores),
            opened: cx.stores.overlay.shown,
            drawn: None,
        };
        settings.words(cx);
        refresh(cx, settings.game, &settings.status_read);
        settings.dress(cx);
        Ok(settings)
    }

    // Takes new panel props, reloading the loader keys when the game changed.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        if props.game != self.game {
            self.game = props.game;
            store::reload_loader(cx, self.game);
        }
        self.usable = props.mods_usable;
        self.dress(cx);
    }

    // Redraws on store changes and reads the overlay state again when shown or its settings changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(settings_reads()) {
            return;
        }
        let shown = cx.stores.overlay.shown;
        if shown != self.opened {
            self.opened = shown;
            if shown {
                refresh(cx, self.game, &self.status_read);
            }
        }
        if changed.meets(Changed::SETTINGS) {
            let now = watched(cx.stores);
            if now != self.watched {
                self.watched = now;
                refresh(cx, self.game, &self.status_read);
            }
        }
        if changed.meets(Changed::LANGUAGE) {
            self.words(cx);
        }
        self.dress(cx);
    }

    // Stops listening for a shortcut when the window goes to the background.
    pub fn activated(&mut self, cx: &mut Cx, on: bool) {
        if !on && self.capture.capturing().is_some() {
            self.capture.end(cx);
            self.dress(cx);
        }
    }

    // Stops any shortcut capture and removes both columns.
    pub fn remove(self, cx: &mut Cx) {
        if self.capture.capturing().is_some() {
            self.capture.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.nodes.0);
            scene.remove(self.nodes.1);
        }
    }

    // Sets the tab's fixed words for the current language and drops an open risk warning.
    fn words(&mut self, cx: &mut Cx) {
        self.loader.title(cx, "overlay.settings.loaderShortcuts");
        let Some(scene) = cx.scene() else {
            return;
        };
        title(scene, self.titles.0, &t("common.general"));
        title(scene, self.titles.1, &t("overlay.settings.overlayShortcuts"));
        let open = t("overlay.settings.openLauncher");
        self.launcher.dress(scene, &open, super::sans(12.0, 500), Ink::fixed(white(1.0)), &open);
        scene.set_content(
            self.note,
            Content::Text(wrapped(&t("overlay.settings.capturingNote"), 11.5, 400, white(0.55))),
        );
        let title = t("overlay.settings.everythingElse");
        scene.set_content(self.else_title, Content::Text(label(&title, super::sans(13.0, 500), white(1.0))));
        let text = t("overlay.settings.everythingElseDescription");
        let mut line = wrapped(&text, 11.5, 400, white(0.55));
        line.line_height = LineHeight::Times(1.45);
        scene.set_content(self.else_text, Content::Text(line));
        if let Some(confirm) = self.confirm.take() {
            scene.remove(confirm.node);
            self.drawn = None;
        }
    }

    // ------------ Drawing ------------

    // Draws the switches, rows, helper status, mod support confirm and notices from the current state.
    fn dress(&mut self, cx: &mut Cx) {
        let status = self.status_read.get().then(|| cx.stores.overlay.status.clone().unwrap_or_default());
        let wanted = SettingsDrawn {
            helper: helper_lines(status.as_ref()),
            said: self.said.try_borrow().map(|said| said.clone()).unwrap_or_default(),
            capturing: self.capture.capturing().is_some(),
            confirm: self.confirm_mods && cx.stores.settings.value("modsEnabled") != "true",
        };
        self.mod_support.dress(cx, false);
        self.nsfw.dress(cx, !self.usable);
        self.discord.dress(cx, false);
        self.dress_rows(cx, status.as_ref());
        let old = self.drawn.take().unwrap_or_default();
        let Some(scene) = cx.scene() else {
            return;
        };
        if wanted.helper != old.helper {
            if let Some(gone) = self.helper_box.take() {
                scene.remove(gone);
            }
            let (lines, error) = &wanted.helper;
            let open = !lines.is_empty();
            if open {
                self.helper_box = Some(helper_box(scene, self.helper, lines, error.as_deref()));
            }
            open_slot(scene, self.helper, open);
        }
        if wanted.confirm != self.confirm.is_some() {
            match self.confirm.take() {
                Some(confirm) => scene.remove(confirm.node),
                None => self.confirm = Some(Confirm::plant(scene, self.confirm_slot)),
            }
            open_slot(scene, self.confirm_slot, wanted.confirm);
        }
        if wanted.capturing != old.capturing {
            open_slot(scene, self.note_slot, wanted.capturing);
        }
        if wanted.said != old.said {
            let (rejected, warning) = std::mem::take(&mut self.shown_said);
            for node in [rejected, warning].into_iter().flatten() {
                scene.remove(node);
            }
            let rejected = wanted.said.rejected.as_deref().map(|text| alert_box(scene, self.rejected_slot, text));
            let warning = wanted.said.warning.as_deref().map(|text| warning_box(scene, self.warning_slot, text));
            open_slot(scene, self.rejected_slot, rejected.is_some());
            open_slot(scene, self.warning_slot, warning.is_some());
            self.shown_said = (rejected, warning);
        }
        self.drawn = Some(wanted);
    }

    // Builds the overlay and loader shortcut rows, showing loader keys only while mods are usable.
    fn dress_rows(&mut self, cx: &mut Cx, status: Option<&OverlayStatus>) {
        let measure = settings_measure_of(cx);
        let capturing = self.capture.capturing().map(str::to_string);
        let blocked = status.map(|status| status.unregistered.clone()).unwrap_or_default();
        let config = cx.stores.overlay.config.clone();
        let overlay: Vec<(String, RowLook)> = config
            .iter()
            .flat_map(|config| config.hotkeys.iter())
            .map(|hotkey| {
                let look = RowLook {
                    title: hotkey_label(&hotkey.id, &hotkey.label),
                    description: None,
                    accelerator: hotkey.accelerator.clone(),
                    fallback: shortcut_fallback(&hotkey.accelerator, Some(&hotkey.default), false),
                    capturing: capturing.as_deref() == Some(hotkey.id.as_str()),
                    blocked: blocked.contains(&hotkey.accelerator),
                };
                (hotkey.id.clone(), look)
            })
            .collect();
        let rows = cx.stores.overlay.loader.get(&self.game).cloned().unwrap_or_default();
        let loader: Vec<(String, RowLook)> = rows
            .iter()
            .filter(|row| row.kind == LoaderSettingKind::Key && self.usable)
            .map(|row| {
                let accelerator = row.accelerator.clone().unwrap_or_default();
                let description = tv(
                    "overlay.settings.loaderShortcutDescription",
                    &[("description", Arg::Text(row.description.clone()))],
                );
                let look = RowLook {
                    title: row.label.clone(),
                    description: Some(description),
                    fallback: shortcut_fallback(&accelerator, row.default_accelerator.as_deref(), true),
                    capturing: capturing.as_deref() == Some(row.id.as_str()),
                    blocked: false,
                    accelerator,
                };
                (row.id.clone(), look)
            })
            .collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        open_slot(scene, self.loader_slot, !loader.is_empty());
        let shortcuts = self.shortcuts.group.node;
        let loader_group = self.loader.group.node;
        sync_rows(scene, shortcuts, &mut self.rows, overlay, false, measure);
        sync_rows(scene, loader_group, &mut self.loader_rows, loader, true, measure);
    }

    // ------------ Input ------------
    // While a row listens, every key goes to it: Escape keeps the old shortcut, a usable one is saved, any other key
    // says why it cannot be used, and the focus leaving or the window going to the background stops listening.

    // Handles key capture, the mod support switch and its confirm, NSFW, the launcher button and the rows.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.capture_event(cx, event) {
            return true;
        }
        if let Some(on) = self.mod_support.toggle.event(cx, event) {
            self.confirm_mods = on;
            if !on {
                store::set(cx, "modsEnabled", "false");
            }
            self.dress(cx);
            return true;
        }
        if let Some(confirm) = self.confirm.as_mut() {
            let enable = confirm.enable.event(cx, event);
            if confirm.cancel.event(cx, event) || enable {
                self.confirm_mods = false;
                if enable {
                    store::set(cx, "modsEnabled", "true");
                }
                self.dress(cx);
                return true;
            }
        }
        for switch in [&mut self.nsfw, &mut self.discord] {
            if let Some(on) = switch.toggle.event(cx, event) {
                store::set(cx, switch.key, if on { "true" } else { "false" });
                return true;
            }
        }
        if self.launcher.event(cx, event) {
            ipc::action(cx, None, "overlay-open-launcher", Vec::new(), |_, _, _| {});
            return true;
        }
        self.row_event(cx, event)
    }

    // Starts or stops listening on a shortcut button, or puts a row back to its default.
    fn row_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut picked = None;
        let mut reset = None;
        for row in self.rows.iter_mut().chain(self.loader_rows.iter_mut()) {
            if activated(cx, row.button, event) {
                picked = Some(row.id.clone());
            }
            let fallback = row.look.as_ref().and_then(|look| look.fallback.clone());
            if row.reset.as_mut().is_some_and(|button| button.event(cx, event)) {
                reset = fallback.map(|default| (row.id.clone(), row.loader, default));
            }
        }
        if let Some(id) = picked {
            if self.capture.capturing() == Some(id.as_str()) {
                self.capture.end(cx);
            } else {
                self.tell(Said::default());
                self.capture.start(cx, &id);
            }
            self.dress(cx);
            return true;
        }
        if let Some((id, loader, default)) = reset {
            self.apply(cx, &id, loader, &default);
            return true;
        }
        false
    }

    // Sends every key to the listening row and stops listening when focus moves away.
    fn capture_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(id) = self.capture.capturing().map(str::to_string) else {
            return false;
        };
        let Some((button, loader)) = self
            .rows
            .iter()
            .chain(self.loader_rows.iter())
            .find(|row| row.id == id)
            .map(|row| (row.button, row.loader))
        else {
            self.capture.end(cx);
            return false;
        };
        match event {
            Event::Key(key) => {
                if key.down {
                    self.keyed(cx, key, &id, loader);
                }
                true
            }
            Event::Char(_) => true,
            Event::Focus { node, .. } if *node != Some(button) => {
                self.capture.end(cx);
                self.dress(cx);
                false
            }
            _ => false,
        }
    }

    // Passes a key to the capture, saves a usable shortcut and says why any other key cannot be used.
    fn keyed(&mut self, cx: &mut Cx, key: &Key, id: &str, loader: bool) {
        let hint = (key.vk != VK_ESCAPE && accelerator_of(key).is_none()).then(|| capture_hint(key)).flatten();
        let picked = self.capture.key(cx, key);
        if let Some(hint) = hint {
            let warning = self.said.try_borrow().ok().and_then(|said| said.warning.clone());
            self.tell(Said { rejected: Some(hint), warning });
        }
        match picked {
            Some(accelerator) => self.apply(cx, id, loader, &accelerator),
            None => self.dress(cx),
        }
    }

    // Replaces the refusal and warning the tab shows.
    fn tell(&self, said: Said) {
        if let Ok(mut kept) = self.said.try_borrow_mut() {
            *kept = said;
        }
    }

    // ------------ Saving ------------
    // A new overlay shortcut is saved quietly and read back; a refusal shows why, and a catch it saved with shows as a
    // warning. A loader shortcut is written to the loader's file for this game.

    // Saves a shortcut to the overlay or the game's loader, then shows a refusal or warning.
    fn apply(&mut self, cx: &mut Cx, id: &str, loader: bool, accelerator: &str) {
        if self.capture.capturing().is_some() {
            self.capture.end(cx);
        }
        self.dress(cx);
        let said = self.said.clone();
        let game = self.game;
        if loader {
            set_loader_setting(cx, Some(game.as_str()), id, accelerator, true, move |cx, _, saved| {
                if !saved.ok {
                    let rejected = saved.error.unwrap_or_else(|| t("overlay.settings.loaderRejected"));
                    return answered(cx, &said, Said { rejected: Some(rejected), warning: None });
                }
                answered(cx, &said, Said::default());
                store::reload_loader(cx, game);
            });
            return;
        }
        set_overlay_hotkey(cx, id, accelerator, true, move |cx, _, saved| {
            if !saved.ok {
                let rejected = saved.error.unwrap_or_else(|| t("overlay.settings.shortcutRejected"));
                return answered(cx, &said, Said { rejected: Some(rejected), warning: None });
            }
            let warning = saved.warning.filter(|warning| !warning.is_empty());
            answered(cx, &said, Said { rejected: None, warning });
            store::reload_config(cx);
            store::reload_status(cx);
        });
    }
}

// Stores a save's answer for the tab and marks the overlay changed so it redraws.
fn answered(cx: &mut Cx, said: &Rc<RefCell<Said>>, next: Said) {
    if let Ok(mut kept) = said.try_borrow_mut() {
        *kept = next;
    }
    cx.stores.changed.insert(Changed::OVERLAY);
}

// Rebuilds the rows when the shortcut list changed, then redraws each with its look.
fn sync_rows(
    scene: &mut Scene,
    parent: NodeId,
    rows: &mut Vec<ShortcutRow>,
    wanted: Vec<(String, RowLook)>,
    loader: bool,
    measure: f32,
) {
    if wanted.iter().map(|(id, _)| id).ne(rows.iter().map(|row| &row.id)) {
        for row in rows.drain(..) {
            scene.remove(row.node);
        }
        for (id, _) in &wanted {
            rows.push(ShortcutRow::plant(scene, parent, id, loader));
        }
    }
    for (row, (_, look)) in rows.iter_mut().zip(wanted) {
        row.dress(scene, look, measure);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Overlay Views Tests ------------
    // A move that names only some of the place keeps the rest.

    #[test]
    fn a_move_keeps_what_it_does_not_name() {
        let first = Placed { rect: Px { x: 10, y: 20, w: 1920, h: 1080 }, shown: false, topmost: true };
        let wider = Px { x: 10, y: 20, w: 2560, h: 1440 };
        assert_eq!(first.moved(Some(wider), None, None), Placed { rect: wider, ..first });
        assert_eq!(first.moved(None, Some(true), Some(false)), Placed { shown: true, topmost: false, ..first });
        assert_eq!(first.moved(None, None, None), first);
        assert_eq!(Placed::default().rect, Px::default());
    }

    // ------------ Overlay Tests ------------
    // The section Mods leaves, which mods can be used, and each section's switch value, label and left card.

    fn status(master: bool, game: bool, supports: bool) -> ModsStatus {
        ModsStatus { master_enabled: master, game_enabled: game, supports_mods: supports, ..ModsStatus::default() }
    }

    #[test]
    fn the_mods_section_leaves_when_mods_are_off_or_unsupported() {
        let all = vec![PanelId::Capture, PanelId::Mods, PanelId::Settings];
        assert_eq!(tabs(None), all);
        assert_eq!(tabs(Some(&status(true, false, true))), all);
        assert_eq!(tabs(Some(&status(false, true, true))), vec![PanelId::Capture, PanelId::Settings]);
        assert_eq!(tabs(Some(&status(true, true, false))), vec![PanelId::Capture, PanelId::Settings]);
        assert!(mods_usable(Some(&status(true, true, true))));
        assert!(!mods_usable(Some(&status(true, false, true))) && !mods_usable(None));
    }

    #[test]
    fn each_section_has_its_switch_value_label_and_left_card() {
        assert_eq!(entry(PanelId::Capture), (PanelId::Capture, "capture", "overlay.app.capture", 400.0));
        assert_eq!(entry(PanelId::Mods).3, 450.0);
        assert_eq!((id_of("settings"), id_of("mods"), id_of("gallery")), (Some(PanelId::Settings), Some(PanelId::Mods), None));
        assert!(everyone(&Event::Timer(3)) && !everyone(&Event::Char('1')));
    }

    // ------------ Overlay Chrome Tests ------------
    // The bar's two lines for a game and its session, the veil's three stops and the cards' glass.

    #[test]
    fn the_bar_names_the_game_and_its_session() {
        assert_eq!(session(None, Some(0.0), 1.0), (t("overlay.app.title"), t("overlay.app.noGame")));
        let name = game(GameId::Wuwa).name.to_string();
        assert_eq!(session(Some(GameId::Wuwa), None, 1.0), (name.clone(), String::new()));
        let started = 1_000_000.0;
        let (_, line) = session(Some(GameId::Wuwa), Some(started), started + 72.5 * MINUTE_MS);
        assert_eq!(line, format!("{} this session", fmt_hm(72.0)));
        let (_, early) = session(Some(GameId::Wuwa), Some(started), started - MINUTE_MS);
        assert_eq!(early, format!("{} this session", fmt_hm(0.0)));
    }

    #[test]
    fn the_veil_darkens_the_top_and_bottom_and_the_cards_wear_the_strong_glass() {
        let Fill::Linear { angle, stops } = super::super::game_veil() else {
            panic!("the veil is not a linear gradient");
        };
        assert_eq!(angle, 180.0);
        let shades: Vec<(f32, f32)> = stops.iter().map(|(at, color)| (*at, color.a)).collect();
        assert_eq!(shades, vec![(0.0, 0.4), (0.34, 0.14), (1.0, 0.5)]);
        let look = card_look();
        assert_eq!((look.fill, look.radius), (Fill::Solid(GLASS_STRONG), Corners::all(11.0)));
        assert_eq!((look.border.map(|line| line.color), look.shadows), (Some(GLASS_BORDER), JOB_CARD.to_vec()));
        assert_eq!(row_look(true, CLEAR).border, None);
        assert!(row_look(false, CLEAR).border.is_some_and(|line| line.sides.top && !line.sides.bottom));
    }

    // ------------ Overlay Captures Tests ------------
    // The comma lists, the record row's words and the elapsed clock, each as the web worked them out.

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn comma_lists_drop_blanks_and_spaces() {
        assert_eq!(csv(" desktop, mic ,,game "), owned(&["desktop", "mic", "game"]));
        assert!(csv("").is_empty() && csv(" , ").is_empty());
        let mut stores = Stores::default();
        assert_eq!(selected_tracks(&stores), owned(&["desktop"]));
        stores.settings.values.insert("overlayAudioTracks".into(), "game".into());
        assert_eq!(selected_tracks(&stores), owned(&["game"]));
    }

    #[test]
    fn the_record_row_says_where_the_recording_stands() {
        assert_eq!(record_words(Some(Pending::Starting), true, "1:00"), t("overlay.captures.starting"));
        assert_eq!(record_words(Some(Pending::Stopping), true, "1:00"), t("overlay.captures.saving"));
        assert_eq!(record_words(None, false, "1:00"), t("overlay.captures.startRecording"));
        assert_eq!(record_words(None, true, "1:05"), "Stop recording · 1:05");
        assert_eq!(
            [elapsed(0.0, 9_000.0), elapsed(1_000.0, 66_400.0), elapsed(5_000.0, 1_000.0)],
            ["0:00", "1:05", "0:00"]
        );
    }
}

#[cfg(test)]
mod mods_tests {
    use std::collections::HashMap;

    use super::*;

    // ------------ Overlay Mods Tests ------------
    // When the tab is held, the loader line, the gone count, the filter's query, what a row's switch does, what its
    // menu offers and asks, and the install percent.

    fn entry(id: &str, name: &str, enabled: bool) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), enabled, ..ModEntry::default() }
    }

    fn profile(id: &str, name: &str) -> ModProfile {
        ModProfile { id: id.to_string(), name: name.to_string(), ..ModProfile::default() }
    }

    #[test]
    fn the_tab_is_held_while_busy_applying_or_either_list_is_loading() {
        assert!(!held(false, false, true, true));
        assert!(held(true, false, true, true) && held(false, true, true, true));
        assert!(held(false, false, false, true) && held(false, false, true, false));
    }

    #[test]
    fn the_loader_line_names_the_loader_its_version_and_whether_it_is_installed() {
        let loader = |text: &str| [("loader", Arg::Text(text.to_string()))];
        let versions = HashMap::from([("xxmi".to_string(), "1.4".to_string())]);
        let mut status =
            ModsStatus { toolchain_installed: true, variant: Some("xxmi".into()), versions, ..ModsStatus::default() };
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderLoaded", &loader("XXMI 1.4")));
        status.versions.clear();
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderLoaded", &loader("XXMI")));
        status.toolchain_installed = false;
        status.variant = Some("gimi".into());
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderNotInstalled", &loader("GIMI")));
        assert_eq!(loader_label(None), tv("overlay.mods.loaderNotInstalled", &loader("XXMI")));
    }

    #[test]
    fn the_gone_count_and_the_query_never_go_wrong() {
        let mut picked = profile("p", "Raid");
        (picked.mod_count, picked.resolved_count) = (5.0, 3.0);
        assert_eq!((missing(Some(&picked)), missing(None)), (2, 0));
        (picked.mod_count, picked.resolved_count) = (1.0, 4.0);
        assert_eq!(missing(Some(&picked)), 0);
        assert_eq!(query_of("  HaT "), "hat");
        assert_eq!(percent_of(None), 0.0);
        let progress = |percentage: f64| ModProgress { percentage, ..ModProgress::default() };
        assert_eq!((percent_of(Some(&progress(140.0))), percent_of(Some(&progress(-5.0)))), (100.0, 0.0));
    }

    #[test]
    fn the_switch_turns_mods_on_unless_another_profile_is_shown() {
        let hat = entry("a", "Hat", true);
        let (none, busy) = (HashSet::new(), HashSet::from(["a".to_string()]));
        let raid = profile("p2", "Raid");
        let (switch, toggle) = toggle_for(&hat, None, "p1", false, &busy, &none);
        assert_eq!((switch, toggle.checked, toggle.disabled, toggle.compact), (Switch::Enable, true, true, true));
        assert_eq!(toggle.aria, Some(tv("overlay.mods.useMod", &[("name", Arg::Text("Hat".into()))])));
        assert_eq!(toggle_for(&hat, Some(&raid), "p2", false, &none, &none).0, Switch::Enable);
        let (switch, toggle) = toggle_for(&hat, Some(&raid), "p1", true, &none, &busy);
        assert_eq!((switch, toggle.checked, toggle.disabled), (Switch::Include, true, true));
        let vars = [("name", Arg::Text("Hat".into())), ("profile", Arg::Text("Raid".into()))];
        assert_eq!(toggle.aria, Some(tv("mods.list.toggleInclude", &vars)));
    }

    #[test]
    fn the_menu_offers_the_profile_move_and_uninstall_and_asks_first() {
        let hat = entry("a", "Hat", true);
        let raid = profile("p", "Raid");
        let (none, member) = (HashSet::new(), HashSet::from(["a".to_string()]));
        let joining = Item::Membership { member: false, profile: "Raid".into() };
        assert_eq!(items_for(&hat, Some(&raid), &none), [joining.clone(), Item::Uninstall]);
        let leaving = Item::Membership { member: true, profile: "Raid".into() };
        assert_eq!(items_for(&hat, Some(&raid), &member), [leaving.clone(), Item::Uninstall]);
        assert_eq!(items_for(&hat, None, &member), [Item::Uninstall]);
        assert_eq!(joining.label(), tv("mods.row.addTo", &[("profile", Arg::Text("Raid".into()))]));
        assert_eq!(leaving.label(), t("mods.row.removeFromProfile"));
        assert_eq!((leaving.ask(), Item::Uninstall.ask()), (None, Some(Ask::Uninstall)));
        assert_eq!(question(Ask::Uninstall), t("overlay.mods.uninstallConfirm"));
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    // ------------ Overlay Settings Tests ------------
    // The helper's lines for each state with the keys it names, each shortcut button's name and its looks, and when a
    // row offers its default back.

    fn status(state: &str, unregistered: &[&str], invalid: &[&str], error: Option<&str>) -> OverlayStatus {
        OverlayStatus {
            state: Some(state.to_string()),
            unregistered: unregistered.iter().map(|key| key.to_string()).collect(),
            invalid: invalid.iter().map(|key| key.to_string()).collect(),
            error: error.map(str::to_string),
            ..OverlayStatus::default()
        }
    }

    #[test]
    fn the_helper_box_says_its_state_and_the_keys_it_could_not_take() {
        assert_eq!(helper_lines(None), (Vec::new(), None));
        assert_eq!(helper_lines(Some(&status("running", &[], &[], Some("")))), (Vec::new(), None));
        let (lines, _) = helper_lines(Some(&status("failed", &[], &[], None)));
        assert_eq!(lines, vec![t("overlay.settings.helperFailed")]);
        let unknown = OverlayStatus { state: None, ..OverlayStatus::default() };
        assert_eq!(helper_lines(Some(&unknown)).0, vec![t("overlay.settings.helperIdle")]);
        let (lines, error) = helper_lines(Some(&status("running", &["Alt+P", "Alt+S"], &["Alt+Nope"], Some("Lost."))));
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("Alt + P, Alt + S") && lines[0].contains("holds them"));
        assert!(lines[1].contains("Alt + Nope") && lines[1].contains("as a shortcut"));
        assert_eq!(error.as_deref(), Some("Lost."));
    }

    #[test]
    fn a_shortcut_button_names_its_shortcut_and_what_pressing_does() {
        assert_eq!(shortcut_name("Screenshot", "Alt+S", false), "Screenshot: Alt + S. Press to change");
        assert_eq!(shortcut_name("Screenshot", "", false), "Screenshot: not set. Press to change");
        assert!(shortcut_name("Screenshot", "Alt+S", true).starts_with("Screenshot: press the new shortcut"));
        let (rest, hover, ink) = shortcut_frame(true, true);
        assert_eq!((rest.shadows, hover.fill, ink), (vec![RING], plate(white(0.16), None, 6.0).fill, white(1.0)));
        let (rest, _, ink) = shortcut_frame(false, true);
        assert_eq!((rest.fill, ink), (plate(tinted(RED, 0.15), None, 6.0).fill, DANGER_SOFT));
        let (rest, hover, ink) = shortcut_frame(false, false);
        assert_eq!(
            (rest.fill, hover.fill, ink.a),
            (plate(white(0.08), None, 6.0).fill, plate(white(0.14), None, 6.0).fill, 0.75)
        );
    }

    #[test]
    fn a_row_offers_its_default_back_only_when_it_differs() {
        assert_eq!(shortcut_fallback("Alt+P", Some("Alt+P"), false), None);
        assert_eq!(shortcut_fallback("Alt+O", Some("Alt+P"), false).as_deref(), Some("Alt+P"));
        assert_eq!(shortcut_fallback("F10", Some(""), true), None);
        assert_eq!(shortcut_fallback("", Some("F10"), true).as_deref(), Some("F10"));
        assert_eq!(shortcut_fallback("F9", None, true), None);
        let mut stores = Stores::default();
        stores.settings.values.insert("overlayShotFormat".into(), "png".into());
        stores.settings.values.insert("language".into(), "en".into());
        let kept = watched(&stores);
        assert!(kept.contains(&("overlayShotFormat".to_string(), "png".to_string())));
        assert!(
            kept.iter().all(|(key, _)| key.starts_with("overlay")) && kept.windows(2).all(|pair| pair[0] <= pair[1])
        );
    }
}

#[cfg(test)]
mod capture_library_tests {
    use crate::views::ipc::MediaKind;

    use super::*;

    // ------------ Overlay Capture Library Tests ------------
    // This session's captures of the game against all of them, the page that holds the viewed capture and the capture
    // shown after a delete.

    fn item(path: &str, game: Option<&str>, taken_at: f64) -> MediaItem {
        let (path, name, game_id) = (path.to_string(), path.to_string(), game.map(str::to_string));
        let (kind, favourite, duration_ms) = (MediaKind::Screenshot, false, None);
        let (thumb_path, read_only) = (None, false);
        let size_bytes = 1000.0;
        MediaItem { path, kind, game_id, name, size_bytes, taken_at, thumb_path, favourite, duration_ms, read_only }
    }

    fn paths(items: &[MediaItem]) -> Vec<&str> {
        items.iter().map(|item| item.path.as_str()).collect()
    }

    #[test]
    fn this_session_is_the_games_captures_since_it_started_and_all_is_everything() {
        let library = vec![
            item("new.png", Some("wuwa"), 5_000.0),
            item("other.png", Some("zzz"), 4_000.0),
            item("start.png", Some("wuwa"), 1_000.0),
            item("old.png", Some("wuwa"), 999.0),
            item("loose.png", None, 6_000.0),
        ];
        assert_eq!(paths(&in_scope(&library, Scope::Session, GameId::Wuwa, Some(1_000.0))), ["new.png", "start.png"]);
        assert_eq!(paths(&in_scope(&library, Scope::Session, GameId::Wuwa, None)), ["new.png", "start.png", "old.png"]);
        assert_eq!(in_scope(&library, Scope::All, GameId::Wuwa, Some(1_000.0)), library);
        assert!(in_scope(&library, Scope::Session, GameId::Genshin, None).is_empty());
        assert_eq!(SCOPES.map(|(scope, value, _)| (scope, value)), [(Scope::Session, "session"), (Scope::All, "all")]);
    }

    #[test]
    fn viewing_past_the_page_shows_enough_pages_to_hold_it() {
        let many: Vec<MediaItem> = (0..200).map(|at| item(&format!("{at}.png"), None, 0.0)).collect();
        assert_eq!(limit_for(&many, "10.png", PAGE), PAGE);
        assert_eq!(limit_for(&many, "60.png", PAGE), 120);
        assert_eq!(limit_for(&many, "119.png", PAGE), 120);
        assert_eq!(limit_for(&many, "120.png", PAGE), 180);
        assert_eq!(limit_for(&many, "gone.png", PAGE), PAGE);
        assert_eq!(limit_for(&many, "5.png", 180), 180);
    }

    #[test]
    fn a_delete_shows_the_next_capture_then_the_one_before_then_any_other() {
        let order = vec![item("a", None, 0.0), item("b", None, 0.0), item("c", None, 0.0)];
        assert_eq!(after_delete(&order, "a").as_deref(), Some("b"));
        assert_eq!(after_delete(&order, "c").as_deref(), Some("b"));
        assert_eq!(after_delete(&order, "gone").as_deref(), Some("a"));
        assert_eq!(after_delete(&order[..1], "a"), None);
        assert_eq!(after_delete(&[], "a"), None);
    }
}
