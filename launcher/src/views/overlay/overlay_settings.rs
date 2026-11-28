// ------------ Overlay Settings ------------
// The overlay's Settings tab: mod support, NSFW and Discord switches, the helper's status and a way to the launcher.
// Overlay shortcuts and the mod loader's keys can be rebound here, each with a Reset to its default.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use peebify_ui::event::{Access, Event, Focus, Key, Role};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Display, Edges, Shadow, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::Color;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::overlay_app::{PanelProps, Room};
use super::overlay_chrome::{heading, title};
use super::overlay_mods::words;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{Toggle, ToggleProps};
use crate::views::components::ui::panels::{BoxProps, CardProps, GroupBox, GroupLabel, LabelProps, SettingCard};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plant_icon, plate, pressable, Icon, Ink};
use crate::views::data::games::GameId;
use crate::views::lib::hotkeys::{accelerator_of, capture_hint, spaced_accelerator, ShortcutCapture};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::ALERT_TRIANGLE;
use crate::views::lib::ipc_mods::{set_loader_setting, LoaderSettingKind};
use crate::views::lib::ipc_overlay::{get_overlay_status, hotkey_label, set_overlay_hotkey, OverlayStatus};
use crate::views::lib::rpc;
use crate::views::store::mods_store::MOD_RISK_WARNING;
use crate::views::store::{overlay_store, settings_store, Changed, Stores};
use crate::views::theme::{self, white, AMBER, DANGER_SOFT, RADIUS_SMALL, RADIUS_TILE, RED, WARNING};

const RELAXED: LineHeight = LineHeight::Times(1.625);
const WRAPS: f32 = 100_000.0;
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

// Returns the colour with its opacity replaced.
fn tinted(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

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
pub fn fallback(accelerator: &str, default: Option<&str>, loader: bool) -> Option<String> {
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
        overlay_store::set_status(cx.stores, status);
        if !read.replace(true) {
            cx.stores.changed.insert(Changed::OVERLAY);
        }
    });
}

// Reads the overlay config, the helper's status and the game's loader settings again.
fn refresh(cx: &mut Cx, game: GameId, read: &Rc<Cell<bool>>) {
    overlay_store::reload_config(cx);
    reload_status(cx, read);
    overlay_store::reload_loader(cx, game);
}

// ------------ Small Pieces ------------
// Text that wraps in its column, a slot that keeps a part's place and shows only while it holds something, the
// amber and red notice boxes, and a plain button whose words brighten on hover.

// Builds a text look that wraps in its column with relaxed line spacing.
fn wrapped(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, theme::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPS), RELAXED);
    look
}

// Returns a column style with the given gap between children.
fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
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
        let text = words(scene, node, label("", theme::sans(12.0, 400), white(1.0)));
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
        let title = words(scene, left, label("", theme::sans(12.5, 400), white(0.78)));
        let right = scene.add(node, Content::Group);
        scene.set_style(right, Style { align: Align::Center, gap: (8.0, 0.0), shrink: 0.0, ..flow() });
        let button = scene.add(right, Content::Box(plate(white(0.08), None, RADIUS_SMALL)));
        let padding = Edges { top: 4.0, right: 9.0, bottom: 4.0, left: 9.0 };
        scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
        scene.set_input(button, pressable(Focus::Stop, false));
        let shown = words(scene, button, label("", theme::mono(11.0, 400), white(0.75)));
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
        scene.set_content(self.title, Content::Text(label(&look.title, theme::sans(12.5, 400), white(0.78))));
        match (&look.description, self.description) {
            (Some(text), at) => {
                let node =
                    at.unwrap_or_else(|| words(scene, self.left, label("", theme::sans(11.5, 400), white(0.55))));
                let room = DESCRIPTION_MEASURE * measure;
                let mut line = label(text, theme::sans(11.5, 400), white(0.55));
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
                reset.dress(scene, &t("overlay.settings.reset"), theme::sans(11.0, 400), SOFT_INK, &name);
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
        let mut text = label(&shown, theme::mono(11.0, 400), ink);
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

struct Switch {
    key: &'static str,
    title: &'static str,
    description: &'static str,
    card: SettingCard,
    toggle: Toggle,
}

impl Switch {
    // Plants a setting card with a compact switch for the given setting.
    fn plant(cx: &mut Cx, parent: NodeId, key: &'static str, title: &'static str, description: &'static str) -> Switch {
        let card = SettingCard::plant(cx, parent, CardProps { compact: true, ..CardProps::default() });
        let toggle = Toggle::plant(cx, card.control, ToggleProps { compact: true, ..ToggleProps::default() });
        Switch { key, title, description, card, toggle }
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
        cancel.dress(scene, &no, theme::sans(12.0, 400), CANCEL_INK, &no);
        enable.dress(scene, &yes, theme::sans(12.0, 500), Ink::fixed(DANGER_SOFT), &yes);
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
struct Drawn {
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
    mod_support: Switch,
    confirm_slot: NodeId,
    confirm: Option<Confirm>,
    nsfw: Switch,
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
    drawn: Option<Drawn>,
}

// Returns the store changes the Settings tab redraws on.
pub fn reads() -> Changed {
    Changed::OVERLAY | Changed::LOADER | Changed::SETTINGS | Changed::LANGUAGE
}

// Returns the rest and hover boxes of the Open launcher button.
fn launcher_looks() -> (BoxLook, BoxLook) {
    let line = Some((white(0.15), false));
    (plate(white(0.06), line, RADIUS_TILE), plate(white(0.1), line, RADIUS_TILE))
}

// Returns the width of one digit in the note font, never below one.
fn measure_of(cx: &mut Cx) -> f32 {
    Stage::of(cx.ui).measure(&label("0", theme::sans(11.5, 400), white(1.0)), 1.0).width.max(1.0)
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
        let mod_support = Switch::plant(
            cx,
            group,
            "modsEnabled",
            "overlay.settings.modSupport",
            "overlay.settings.modSupportDescription",
        );
        let confirm_slot = slot(cx.scene().ok_or_else(gone)?, group);
        let nsfw =
            Switch::plant(cx, group, "showNsfwMods", "overlay.settings.nsfw", "overlay.settings.nsfwDescription");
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
        let else_title = words(scene, left, label("", theme::sans(13.0, 500), white(1.0)));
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
            overlay_store::reload_loader(cx, self.game);
        }
        self.usable = props.mods_usable;
        self.dress(cx);
    }

    // Redraws on store changes and reads the overlay state again when shown or its settings changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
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
        self.launcher.dress(scene, &open, theme::sans(12.0, 500), Ink::fixed(white(1.0)), &open);
        scene.set_content(
            self.note,
            Content::Text(wrapped(&t("overlay.settings.capturingNote"), 11.5, 400, white(0.55))),
        );
        let title = t("overlay.settings.everythingElse");
        scene.set_content(self.else_title, Content::Text(label(&title, theme::sans(13.0, 500), white(1.0))));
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
        let wanted = Drawn {
            helper: helper_lines(status.as_ref()),
            said: self.said.try_borrow().map(|said| said.clone()).unwrap_or_default(),
            capturing: self.capture.capturing().is_some(),
            confirm: self.confirm_mods && cx.stores.settings.value("modsEnabled") != "true",
        };
        self.mod_support.dress(cx, false);
        self.nsfw.dress(cx, !self.usable);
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
        let measure = measure_of(cx);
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
                    fallback: fallback(&hotkey.accelerator, Some(&hotkey.default), false),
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
                    fallback: fallback(&accelerator, row.default_accelerator.as_deref(), true),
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
                settings_store::set(cx, "modsEnabled", "false");
            }
            self.dress(cx);
            return true;
        }
        if let Some(confirm) = self.confirm.as_mut() {
            let enable = confirm.enable.event(cx, event);
            if confirm.cancel.event(cx, event) || enable {
                self.confirm_mods = false;
                if enable {
                    settings_store::set(cx, "modsEnabled", "true");
                }
                self.dress(cx);
                return true;
            }
        }
        if let Some(on) = self.nsfw.toggle.event(cx, event) {
            settings_store::set(cx, self.nsfw.key, if on { "true" } else { "false" });
            return true;
        }
        if self.launcher.event(cx, event) {
            rpc::action(cx, None, "overlay-open-launcher", Vec::new(), |_, _, _| {});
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
                overlay_store::reload_loader(cx, game);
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
            overlay_store::reload_config(cx);
            overlay_store::reload_status(cx);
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
// The helper's lines for each state with the keys it names, each shortcut button's name and its looks, and when a
// row offers its default back.

#[cfg(test)]
mod tests;
