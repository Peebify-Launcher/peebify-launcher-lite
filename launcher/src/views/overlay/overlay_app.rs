// ------------ Overlay ------------
// The in-game overlay: a light veil over the game, a glass bar that names the game and switches between the Capture,
// Mods and Settings sections, and the section's glass cards under it. It follows whichever game is running.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Hit, Input, Key, LayerId, Role};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Content, Dim, Direction, Display, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::TextLook;
use peebify_ui::{field, focus};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::overlay_captures::OverlayCaptures;
use super::overlay_chrome::{close_props, filled, heading, label_look, measure_of, room_guess, room_in, row_of_cards};
use super::overlay_chrome::{session, text, title, Card, Crash, Tree, RELAXED};
use super::overlay_mods::OverlayMods;
use super::overlay_settings::OverlaySettings;
use crate::views::app::{self, Cx};
use crate::views::components::layout::toast_layer;
use crate::views::components::mods::browse_mods::{BrowseMods, BrowseProps};
use crate::views::components::ui::controls::SegmentProps;
use crate::views::components::ui::{flow, label};
use crate::views::data::games::GameId;
use crate::views::lib::hooks;
use crate::views::lib::i18n::t;
use crate::views::lib::ipc_mods::{get_mods_status, ModsStatus};
use crate::views::lib::ipc_overlay::{close_overlay, get_overlay_status, OverlayStatus};
use crate::views::lib::motion::{tween, EASE_OUT_SOFT};
use crate::views::lib::page_preload;
use crate::views::store::mods_store::{self, progress_outlived};
use crate::views::store::{overlay_store, settings_store, Changed};
use crate::views::theme::{self, white, Z_TOAST, Z_VIEWER};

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
                let mut look = label(&t("overlay.gallery.modsOff"), theme::sans(13.0, 400), white(0.45));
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
    Changed::OVERLAY | Changed::SETTINGS | Changed::MODS | Changed::NOW | Changed::LANGUAGE | toast_layer::reads()
}

// Returns the mods master switch and the saved mods setting, to notice when either changes.
fn master_of(cx: &Cx) -> (bool, String) {
    (cx.stores.mods.master_enabled, cx.stores.settings.value("modsEnabled").to_string())
}

// Returns the look of the session line under the game's name, with tabular digits.
fn line_look(words: &str) -> TextLook {
    TextLook { tabular: true, ..label_look(words, theme::sans(11.5, 500), white(0.55)) }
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
        page_preload::start_drawer(cx);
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
        if changed.meets(toast_layer::reads()) {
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
            hooks::watch_now(cx.ui);
        } else {
            hooks::unwatch_now(cx.ui);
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
            hooks::unwatch_now(cx.ui);
        }
        if let Some((_, frame)) = self.leaving.take() {
            gone(cx, frame);
        }
        if let Some(frame) = self.frame.take() {
            gone(cx, frame);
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
        settings_store::hydrate(cx);
        overlay_store::reload_config(cx);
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
            overlay_store::set_status(cx.stores, status);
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
            mods_store::set_progress(cx, None);
        }
        if next.supports_mods {
            mods_store::load_reload_key(cx, id);
        }
        if refresh && mods_usable(Some(&next)) {
            mods_store::refresh(cx, game);
            mods_store::refresh_profiles(cx, game);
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
        let (title, line) = session(self.game, self.started_ms, hooks::now(cx.ui));
        let wanted = Drawn { tabs: shown, title, line };
        let options = wanted.tabs.iter().map(|id| (entry(*id).1.to_string(), t(entry(*id).2))).collect();
        let value = entry(self.active).1.to_string();
        let aria = Some(t("overlay.app.sections"));
        self.tree.sections.set(cx, SegmentProps { options, value, aria, ..SegmentProps::default() });
        self.tree.close.set(cx, close_props());
        if let Some(scene) = cx.scene() {
            let tree = &self.tree;
            if wanted.title != self.drawn.title {
                let look = label_look(&wanted.title, theme::sans(13.5, 600), white(1.0));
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
            gone(cx, frame);
        }
        if let Some(frame) = self.frame.take() {
            gone(cx, frame);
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
                    gone(cx, frame);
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
        text(scene, left.body, label(&t("overlay.app.noGameBody"), theme::sans(13.0, 400), white(0.55)));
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
fn gone(cx: &mut Cx, frame: PanelFrame) {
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

// ------------ Tests ------------
// The section Mods leaves, which mods can be used, and each section's switch value, label and left card.

#[cfg(test)]
mod tests {
    use super::*;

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
}
