// ------------ Bottom Right Actions ------------
// The Home screen's two corner menus that open upwards: Community tools (the game's wiki, maps and other links) and
// Quick settings (updates, repair, folders, locate, move, uninstall, DirectX and download quality).

use std::collections::HashMap;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::text::LineHeight;
use peebify_ui::{window, Color};

use crate::views::app::Cx;
use crate::views::components::ui::expand_up::{ExpandProps, ExpandUp, Trigger};
use crate::views::components::ui::popover_menu::{light, menu_icon, menu_row, plant_highlight, TileLook};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{
    activated, flow, glyph, ink_to, label, lit, plain_box, plain_text, plate, pressable,
};
use crate::views::components::ui::{Icon, Ink};
use crate::views::data::games::{game, supports_quick_repair, GameId, GraphicsApi, GRAPHICS_APIS};
use crate::views::lib::game_actions::{
    apply_quality, job_active_blocker, load_mods_force_dx11, load_quality, load_steam, mods_force_dx11, quality_label,
    quality_state, set_quality, GameActions,
};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{
    BOOK_OPEN, CPU, EXTERNAL_LINK, FOLDER_INPUT, FOLDER_OPEN, FOLDER_SEARCH, GLOBE, HAMMER, IMAGES, LAYERS, LINE_CHART,
    MAP, NEWSPAPER, REFRESH_CW, SETTINGS, SHARE_2, TRASH_2, USERS, WRENCH, ZAP,
};
use crate::views::lib::ipc::{get_custom_launcher, open_external, RESOURCE_QUALITY_OPTIONS};
use crate::views::lib::ipc_games::{open_game_folder, open_screenshot_folder};
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::store::{customization_store, Changed};
use crate::views::theme::{self, black, white, HOME_MENUS, RADIUS_TILE};

const NARROW: f32 = 200.0;
const WIDE: f32 = 236.0;
const MENU_TOP_ROOM: f32 = 124.0;
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// Returns the corner menus' width, wider once the window reaches the Home menus breakpoint.
pub fn menu_width(window_width: f32) -> f32 {
    if window_width >= HOME_MENUS {
        WIDE
    } else {
        NARROW
    }
}

// ------------ Community Tools ------------
// A tool's label loses the game's name or short name in front (and the separator after it); "Official" becomes the
// official site's words. Its icon comes from words in its name.

// Picks a community tool's icon from words in its name, with a plain link icon as the fallback.
pub fn tool_icon(name: &str) -> &'static [&'static str] {
    let lower = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&["official", "homepage", "site"]) {
        GLOBE
    } else if has(&["news", "notice", "blog"]) {
        NEWSPAPER
    } else if has(&["track"]) {
        LINE_CHART
    } else if has(&["map"]) {
        MAP
    } else if has(&["build", "guide", "tier"]) {
        HAMMER
    } else if has(&["wiki", "database"]) {
        BOOK_OPEN
    } else if has(&["network", "hub", "community"]) {
        SHARE_2
    } else {
        EXTERNAL_LINK
    }
}

// Returns the text after a prefix matched without regard to case, or nothing when it does not match.
fn strip_prefix_folded<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    (!prefix.is_empty() && head.to_lowercase() == prefix.to_lowercase()).then(|| &text[prefix.len()..])
}

// Shortens a tool's label by dropping the game's name in front, and turns Official into the site words.
pub fn tool_label(raw: &str, name: &str, short: &str, official: &str) -> String {
    let mut label = raw.trim().to_string();
    for prefix in [name, short] {
        let Some(rest) = strip_prefix_folded(&label, prefix) else {
            continue;
        };
        let stripped = rest.trim_start_matches(|c: char| c.is_whitespace() || ":·–—-".contains(c)).trim();
        if !stripped.is_empty() {
            label = stripped.to_string();
            break;
        }
    }
    if label.eq_ignore_ascii_case("official") {
        label = official.to_string();
    }
    label
}

// ------------ Menu Rows ------------
// A row of either menu: an icon tile, its label (and a reason under it when one is given), and for a link a small
// arrow shown on hover. A disabled row is dimmed and takes no hover.

#[derive(Clone, Debug, PartialEq)]
struct RowItem {
    icon: &'static [&'static str],
    label: String,
    hint: Option<String>,
    disabled: bool,
}

// Returns the icon tile's look for a row, dimmed when the row is disabled.
fn tile_look(item: &RowItem) -> TileLook {
    if item.disabled {
        TileLook { fill: Ink::fixed(white(0.04)), ink: Ink::fixed(white(0.25)), ..menu_icon(false) }
    } else {
        menu_icon(false)
    }
}

// Returns the label colour for a row, faded when the row is disabled.
fn row_ink(item: &RowItem) -> Color {
    if item.disabled {
        white(0.3)
    } else {
        menu_row(false).ink
    }
}

struct ActionRow {
    node: NodeId,
    highlight: NodeId,
    fill: NodeId,
    icon: NodeId,
    text: NodeId,
    hint: NodeId,
    arrow: Option<NodeId>,
    item: Option<RowItem>,
    hovered: bool,
}

impl ActionRow {
    // Builds an empty menu row with its tile, label, reason line and, for a link, the hover arrow.
    fn plant(scene: &mut Scene, parent: NodeId, link: bool) -> ActionRow {
        let look = menu_row(false);
        let node = scene.add(parent, plain_box());
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (look.gap, 0.0),
            padding: look.padding,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        let highlight = plant_highlight(scene, node, Edges { top: 1.0, right: 4.0, bottom: 1.0, left: 4.0 });
        let tile = scene.add(node, Content::Group);
        let side = (Dim::Px(28.0), Dim::Px(28.0));
        scene
            .set_style(tile, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
        let fill = scene.add(tile, Content::Box(plate(white(0.06), None, RADIUS_TILE)));
        let inset = Edges::all(Dim::Px(0.0));
        scene.set_style(fill, Style { position: Position::Absolute, inset, ..Style::default() });
        let icon = scene.add(tile, Content::Path(glyph(EXTERNAL_LINK, white(0.65))));
        scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
        let words = scene.add(node, Content::Group);
        let column = Style {
            direction: Direction::Column,
            min: (Dim::Px(0.0), Dim::Auto),
            grow: if link { 1.0 } else { 0.0 },
            ..flow()
        };
        scene.set_style(words, column);
        let text = scene.add(words, plain_text());
        scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let hint = scene.add(words, plain_text());
        let arrow = link.then(|| {
            let arrow = scene.add(node, Content::Path(glyph(EXTERNAL_LINK, white(0.85))));
            scene.set_style(arrow, Style { size: (Dim::Px(12.0), Dim::Px(12.0)), shrink: 0.0, ..flow() });
            scene.set(arrow, Property::Opacity, 0.0);
            arrow
        });
        for still in [tile, words] {
            scene.set_input(still, Input { hit: Hit::None, ..Input::default() });
        }
        ActionRow { node, highlight, fill, icon, text, hint, arrow, item: None, hovered: false }
    }

    // Shows an item in the row, doing nothing when it already shows the same item.
    fn set(&mut self, scene: &mut Scene, item: RowItem) {
        if self.item.as_ref() == Some(&item) {
            return;
        }
        let tile = tile_look(&item);
        scene.set_input(self.node, pressable(Focus::Stop, item.disabled));
        scene
            .set_access(self.node, Access { description: item.hint.clone(), ..Access::new(Role::Button, &item.label) });
        scene.set_content(self.fill, Content::Box(plate(tile.fill.drawn(true), None, tile.radius)));
        scene.set_content(self.icon, Content::Path(glyph(item.icon, tile.ink.drawn(true))));
        let mut text = label(&item.label, theme::sans(menu_row(false).size, 400), row_ink(&item));
        text.trim = Trim::Ellipsis;
        scene.set_content(self.text, Content::Text(text));
        let hint_style = match &item.hint {
            Some(hint) => {
                let mut look = label(hint, theme::sans(11.0, 400), white(0.35));
                (look.wrap, look.line_height) = (Some(WIDE), theme::LEADING_SNUG);
                scene.set_content(self.hint, Content::Text(look));
                flow()
            }
            None => Style { display: Display::None, ..flow() },
        };
        scene.set_style(self.hint, hint_style);
        if item.disabled {
            self.hovered = false;
        }
        self.item = Some(item);
        self.shade(scene);
    }

    // Fades the row's highlight, tile and arrow to match its hover, never lighting a disabled row.
    fn shade(&self, scene: &mut Scene) {
        let Some(item) = &self.item else {
            return;
        };
        let lit = self.hovered && !item.disabled;
        light(scene, self.highlight, lit);
        let tile = tile_look(item);
        let fade = css(HOVER_MS);
        scene.animate(self.fill, &[(Property::Opacity, tile.fill.opacity(lit))], fade);
        scene.animate(self.icon, &[(Property::Opacity, tile.ink.opacity(lit))], fade);
        if let Some(arrow) = self.arrow {
            scene.animate(arrow, &[(Property::Opacity, if lit { 0.5 } else { 0.0 })], fade);
        }
    }

    // Tracks hover on the row and tells whether an enabled row was activated.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return false;
        }
        let enabled = self.item.as_ref().is_some_and(|item| !item.disabled);
        enabled && activated(cx, self.node, event)
    }
}

// ------------ Pill Switch ------------
// A small capsule of choices (DX11 / DX12, SD / HD / UHD); the chosen one is lit. Dimmed and inert when locked.

struct PillSwitch {
    options: Vec<(String, NodeId, NodeId)>,
    disabled: bool,
}

const OPTION_INK: Ink = Ink { rest: white(0.45), hover: white(0.8) };

// Returns the input for a pill option, pressable or inert with a plain cursor when locked.
fn option_input(disabled: bool) -> Input {
    if disabled {
        Input { hit: Hit::Box, focus: Focus::None, cursor: Cursor::Default, disabled: true, drag: false, inert: false }
    } else {
        pressable(Focus::Stop, false)
    }
}

impl PillSwitch {
    // Builds the capsule of choices with the current value lit, dimmed and inert when locked.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        options: &[(String, String)],
        value: &str,
        disabled: bool,
    ) -> PillSwitch {
        let capsule = BoxLook { border: Some(theme::hairline(white(0.09))), ..plate(black(0.3), None, 7.0) };
        let node = scene.add(parent, Content::Box(capsule));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (2.0, 0.0),
            padding: Edges::all(2.0),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        scene.set(node, Property::Opacity, if disabled { 0.45 } else { 1.0 });
        let options = options
            .iter()
            .map(|(id, words)| {
                let on = id == value;
                let fill = if on { white(0.14) } else { white(0.0) };
                let button = scene.add(node, Content::Box(plate(fill, None, 5.0)));
                let padding = Edges { top: 3.0, right: 6.0, bottom: 3.0, left: 6.0 };
                scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
                scene.set_input(button, option_input(disabled));
                scene.set_access(button, Access { checked: Some(on), ..Access::new(Role::Button, words) });
                let color = match (on, disabled) {
                    (true, _) => white(1.0),
                    (false, true) => white(0.3),
                    (false, false) => OPTION_INK.drawn(false),
                };
                let mut look = label(words, theme::sans(10.0, 600), color);
                (look.line_height, look.tracking_em) = (LineHeight::Times(1.0), 0.01);
                let text = scene.add(button, Content::Text(look));
                scene.set_style(text, flow());
                scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                if !on && !disabled {
                    scene.set(text, Property::Opacity, OPTION_INK.opacity(false));
                }
                (id.clone(), button, text)
            })
            .collect();
        PillSwitch { options, disabled }
    }

    // Lights options on hover and returns the option picked, or nothing while the switch is locked.
    fn event(&mut self, cx: &mut Cx, event: &Event, value: &str) -> Option<String> {
        if let Event::Hover { node, on } = event {
            let text = self.options.iter().find(|(id, button, _)| button == node && id != value).map(|option| option.2);
            if let (Some(text), Some(scene)) = (text.filter(|_| !self.disabled), cx.scene()) {
                ink_to(scene, text, OPTION_INK, *on);
            }
            return None;
        }
        if self.disabled {
            return None;
        }
        self.options.iter().find(|(_, button, _)| activated(cx, *button, event)).map(|(id, _, _)| id.clone())
    }
}

// ------------ DirectX And Quality ------------
// The DirectX and Quality rows under the quick actions, shown only for games that offer the choice.
// DirectX locks before install, while mods need DX11 or with a custom launcher. Quality locks for a Steam copy too.

#[derive(Clone, Debug, PartialEq)]
struct ApiLook {
    value: String,
    locked: bool,
    tip: Option<String>,
    note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct QualityLook {
    value: String,
    locked: bool,
    tip: Option<String>,
    line: Option<String>,
    apply: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
struct Extras {
    api: Option<ApiLook>,
    quality: Option<QualityLook>,
}

struct GameRow {
    hint: Hint,
    pills: PillSwitch,
    apply: Option<NodeId>,
}

// Draws a game row's icon tile, dimmed when the row is locked.
fn tile(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], locked: bool) {
    let (fill, ink) = if locked { (white(0.04), white(0.25)) } else { (white(0.06), white(0.65)) };
    let node = scene.add(parent, Content::Box(plate(fill, None, RADIUS_TILE)));
    let side = (Dim::Px(28.0), Dim::Px(28.0));
    scene.set_style(node, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    let icon = scene.add(node, Content::Path(glyph(shape, ink)));
    scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
}

// Adds a small wrapped note line to a game row at the given strength.
fn note(scene: &mut Scene, parent: NodeId, text: &str, alpha: f32, grow: bool) {
    let mut look = label(text, theme::sans(11.0, 400), white(alpha));
    (look.wrap, look.line_height) = (Some(WIDE), theme::LEADING_SNUG);
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { grow: if grow { 1.0 } else { 0.0 }, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
}

// Builds a game row's tooltip holder and padded block, returning nothing when there is no scene.
fn row_frame(cx: &mut Cx, parent: NodeId, tip: Option<String>) -> Option<(Hint, NodeId)> {
    let hint = Hint::plant(cx, parent, HintProps { tip, placement: Placement::Left, wrap: None });
    let scene = cx.scene()?;
    scene.set_style(hint.node, Style { direction: Direction::Column, align: Align::Stretch, shrink: 0.0, ..flow() });
    let block = scene.add(hint.node, Content::Group);
    let padding = Edges { top: 7.0, right: 12.0, bottom: 7.0, left: 12.0 };
    scene.set_style(block, Style { direction: Direction::Column, padding, ..flow() });
    Some((hint, block))
}

// Adds the row that holds a game row's tile, name and pills.
fn top_row(scene: &mut Scene, block: NodeId) -> NodeId {
    let row = scene.add(block, Content::Group);
    scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), ..flow() });
    row
}

// Returns a game row's name colour, faded when the row is locked.
fn row_text(locked: bool) -> Color {
    if locked {
        white(0.3)
    } else {
        white(0.85)
    }
}

// Builds the DirectX row with its DX11 and DX12 pills and the note shown with a custom launcher.
fn plant_api_row(cx: &mut Cx, parent: NodeId, look: &ApiLook) -> Option<GameRow> {
    let (hint, block) = row_frame(cx, parent, look.tip.clone())?;
    let scene = cx.scene()?;
    let row = top_row(scene, block);
    tile(scene, row, CPU, look.locked);
    let words = scene.add(row, Content::Group);
    scene.set_style(words, Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let mut name = label("DirectX", theme::sans(13.0, 400), row_text(look.locked));
    name.trim = Trim::Ellipsis;
    let text = scene.add(words, Content::Text(name));
    scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    if let Some(text) = &look.note {
        note(scene, words, text, 0.35, false);
    }
    let options: Vec<(String, String)> =
        GRAPHICS_APIS.iter().map(|(api, words)| (api.as_str().to_string(), words.to_string())).collect();
    let pills = PillSwitch::plant(scene, row, &options, &look.value, look.locked);
    Some(GameRow { hint, pills, apply: None })
}

// Builds the Quality row with its pills and, when needed, the line under it with an Apply button.
fn plant_quality_row(cx: &mut Cx, parent: NodeId, look: &QualityLook) -> Option<GameRow> {
    let (hint, block) = row_frame(cx, parent, look.tip.clone())?;
    let scene = cx.scene()?;
    let row = top_row(scene, block);
    tile(scene, row, LAYERS, look.locked);
    let mut name = label(&t("home.quickSettings.quality"), theme::sans(13.0, 400), row_text(look.locked));
    name.trim = Trim::Ellipsis;
    let text = scene.add(row, Content::Text(name));
    scene.set_style(text, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let options: Vec<(String, String)> =
        RESOURCE_QUALITY_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
    let pills = PillSwitch::plant(scene, row, &options, &look.value, look.locked);
    let mut apply = None;
    if let Some(line) = &look.line {
        let under = scene.add(block, Content::Group);
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { left: 38.0, ..Edges::all(0.0) };
        scene.set_style(
            under,
            Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), margin, padding, ..flow() },
        );
        note(scene, under, line, 0.45, true);
        if let Some(blocked) = look.apply {
            let rest = plate(white(0.12), None, 6.0);
            let button = scene.add(under, Content::Box(rest.clone()));
            let padding = Edges { top: 5.0, right: 9.0, bottom: 5.0, left: 9.0 };
            scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
            scene.set_input(button, Input { disabled: false, inert: blocked, ..option_input(blocked) });
            scene.set_states(button, lit(&rest, plate(white(0.2), None, 6.0), None));
            scene.set(button, Property::Opacity, if blocked { 0.4 } else { 1.0 });
            let words = t("home.quickSettings.apply");
            scene.set_access(button, Access::new(Role::Button, &words));
            let mut look = label(&words, theme::sans(11.0, 600), white(1.0));
            look.line_height = LineHeight::Times(1.0);
            let text = scene.add(button, Content::Text(look));
            scene.set_style(text, flow());
            apply = Some(button).filter(|_| !blocked);
        }
    }
    Some(GameRow { hint, pills, apply })
}

// ------------ Quick Settings ------------
// The actions for the selected game, each disabled with its reason when it cannot run: repairs need a managed
// install and no job, a Steam copy cannot be moved, and uninstalling waits for the game and its jobs.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickKind {
    CheckUpdates,
    QuickRepair,
    FullRepair,
    GameFolder,
    Screenshots,
    Locate,
    Move,
    Uninstall,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuickItem {
    pub kind: QuickKind,
    pub label: String,
    pub hint: Option<String>,
    pub disabled: bool,
}

// Lists the quick actions for a game, each disabled with its reason when it cannot run now.
pub fn quick_items(actions: &GameActions) -> Vec<QuickItem> {
    let GameActions { id, managed, installed, partial, running, job_active, steam_copy, .. } = *actions;
    let blocker = actions.uninstall_blocker.clone();
    let item = |kind, label: String, disabled: bool| QuickItem { kind, label, hint: None, disabled };
    let quick_hint = match (installed && managed, supports_quick_repair(id), job_active) {
        (true, false, _) => Some(t("home.quickSettings.onlyFullRepair")),
        (true, true, true) => Some(job_active_blocker()),
        _ => None,
    };
    vec![
        item(QuickKind::CheckUpdates, t("home.quickSettings.checkUpdates"), !installed || !managed),
        QuickItem {
            hint: quick_hint,
            ..item(
                QuickKind::QuickRepair,
                t("home.quickSettings.quickRepair"),
                !installed || !managed || !supports_quick_repair(id) || job_active,
            )
        },
        QuickItem {
            hint: (installed && managed && job_active).then(job_active_blocker),
            ..item(QuickKind::FullRepair, t("home.quickSettings.fullRepair"), !installed || !managed || job_active)
        },
        item(QuickKind::GameFolder, t("home.quickSettings.gameFolder"), !installed),
        item(QuickKind::Screenshots, t("common.screenshots"), false),
        item(QuickKind::Locate, t("home.quickSettings.locateInstall"), false),
        QuickItem {
            hint: if installed && !steam_copy { blocker.clone() } else { None },
            ..item(QuickKind::Move, t("home.quickSettings.moveGame"), !installed || steam_copy || running || job_active)
        },
        QuickItem {
            hint: if installed || partial { blocker.clone() } else { None },
            ..item(
                QuickKind::Uninstall,
                if partial { t("home.quickSettings.discardDownload") } else { t("home.quickSettings.uninstallGame") },
                (!installed && !partial) || blocker.is_some(),
            )
        },
    ]
}

// Returns the icon for a quick action.
fn quick_icon(kind: QuickKind) -> &'static [&'static str] {
    match kind {
        QuickKind::CheckUpdates => REFRESH_CW,
        QuickKind::QuickRepair => ZAP,
        QuickKind::FullRepair => WRENCH,
        QuickKind::GameFolder => FOLDER_OPEN,
        QuickKind::Screenshots => IMAGES,
        QuickKind::Locate => FOLDER_SEARCH,
        QuickKind::Move => FOLDER_INPUT,
        QuickKind::Uninstall => TRASH_2,
    }
}

// Runs the picked quick action for the game, asking first for full repair, move and uninstall.
fn run_quick(cx: &mut Cx, kind: QuickKind, id: GameId) {
    let actions = GameActions::of(cx, id);
    match kind {
        QuickKind::CheckUpdates => actions.check_updates(cx),
        QuickKind::QuickRepair => actions.quick_repair(cx),
        QuickKind::FullRepair => actions.confirm_full_repair(cx),
        QuickKind::GameFolder => open_game_folder(cx, id),
        QuickKind::Screenshots => open_screenshot_folder(cx, id),
        QuickKind::Locate => actions.locate(cx),
        QuickKind::Move => actions.confirm_move(cx),
        QuickKind::Uninstall => actions.confirm_uninstall(cx),
    }
}

#[derive(Default)]
struct CustomLaunchers(HashMap<GameId, bool>);

// Works out what the DirectX and Quality rows show and lock for the game, if it offers them.
fn extras_of(cx: &mut Cx, id: GameId, actions: &GameActions) -> Extras {
    let shown = game(id);
    let custom = cx.ui.slot::<CustomLaunchers>().0.get(&id).copied().unwrap_or(false);
    let force = mods_force_dx11(cx.ui, id);
    let api = shown.graphics_api_choice.then(|| {
        let chosen = cx.stores.customization.graphics_api.get(&id).copied().unwrap_or(shown.graphics_api_default);
        let value = if force { GraphicsApi::Dx11 } else { chosen };
        ApiLook {
            value: value.as_str().to_string(),
            locked: !actions.installed || force || custom,
            tip: (force && !custom).then(|| t("home.quickSettings.modsNeedDx11")),
            note: custom.then(|| t("home.quickSettings.notUsedWithCustomLauncher")),
        }
    });
    let quality = shown.resource_quality_choice.then(|| {
        let state = quality_state(cx, id, actions.installed, false, None);
        let locked = custom || state.steam_locked;
        let named = quality_label(state.quality);
        let line = if custom {
            t("home.quickSettings.notUsedWithCustomLauncher")
        } else if state.steam_locked {
            tv("home.quickSettings.qualitySteam", &[("quality", Arg::Text(named.clone()))])
        } else {
            let vars = [("installed", Arg::Text(state.installed_label.clone())), ("quality", Arg::Text(named.clone()))];
            tv("home.quickSettings.qualityPending", &vars)
        };
        QualityLook {
            value: state.quality.as_str().to_string(),
            locked,
            tip: (!custom && !state.pending && !actions.installed).then(|| t("home.quickSettings.qualityHint")),
            line: (locked || state.pending).then_some(line),
            apply: (state.pending && !custom).then_some(actions.job_active || actions.running),
        }
    });
    Extras { api, quality }
}

struct Quick {
    expand: ExpandUp,
    scroll: NodeId,
    rows: Vec<(QuickKind, ActionRow)>,
    extras: NodeId,
    api: Option<GameRow>,
    quality: Option<GameRow>,
    drawn: Option<Extras>,
    loaded: Option<(GameId, bool, bool)>,
    game: Option<GameId>,
}

// Returns the quick menu's scroll style, capped so the menu never grows past the window top.
fn scroll_style(window_height: f32) -> Style {
    let most = (window_height - MENU_TOP_ROOM).max(0.0);
    let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
    Style { direction: Direction::Column, max: (Dim::Auto, Dim::Px(most)), padding, shrink: 0.0, ..flow() }
}

// Returns the props for a menu trigger with an icon and words at the given width.
fn labelled(icon: &'static [&'static str], words: String, width: f32) -> ExpandProps {
    ExpandProps {
        width: Dim::Px(width),
        trigger: Trigger::Labelled { icon: Icon { shape: icon, size: 15.0, spin: false }, label: words },
    }
}

impl Quick {
    // Builds the Quick settings menu with its scroll list, its action rows and room for the game rows.
    fn plant(cx: &mut Cx, parent: NodeId, window: (f32, f32)) -> Quick {
        let props = labelled(SETTINGS, t("home.quickSettings.title"), menu_width(window.0));
        let expand = ExpandUp::plant(cx, parent, props);
        let body = expand.body();
        let mut quick = Quick {
            expand,
            scroll: body,
            rows: Vec::new(),
            extras: body,
            api: None,
            quality: None,
            drawn: None,
            loaded: None,
            game: None,
        };
        if let Some(scene) = cx.scene() {
            quick.scroll = scene.add(body, Content::Scroll(SCROLL));
            scene.set_style(quick.scroll, scroll_style(window.1));
            let list = scene.add(quick.scroll, Content::Group);
            scene.set_style(list, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
            for kind in [
                QuickKind::CheckUpdates,
                QuickKind::QuickRepair,
                QuickKind::FullRepair,
                QuickKind::GameFolder,
                QuickKind::Screenshots,
                QuickKind::Locate,
                QuickKind::Move,
                QuickKind::Uninstall,
            ] {
                quick.rows.push((kind, ActionRow::plant(scene, list, false)));
            }
            quick.extras = scene.add(list, Content::Group);
            scene.set_style(quick.extras, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        }
        quick
    }

    // Refreshes the rows for the selected game, loading its Steam, mods and quality state on a change.
    fn update(&mut self, cx: &mut Cx, window: (f32, f32)) {
        let id = cx.stores.ui.active_game;
        self.expand.set(cx, labelled(SETTINGS, t("home.quickSettings.title"), menu_width(window.0)));
        let actions = GameActions::of(cx, id);
        if self.game != Some(id) {
            self.game = Some(id);
            load_steam(cx, id);
            load_mods_force_dx11(cx, id);
            get_custom_launcher(cx, id, move |cx, _, path| {
                cx.ui.slot::<CustomLaunchers>().0.insert(id, !path.is_empty());
                cx.stores.changed.insert(Changed::GAMES);
            });
        }
        let loaded = (id, actions.installed, actions.job_active);
        if self.loaded != Some(loaded) {
            self.loaded = Some(loaded);
            load_quality(cx, id, false);
        }
        let items = quick_items(&actions);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.scroll, scroll_style(window.1));
            for ((_, row), item) in self.rows.iter_mut().zip(items) {
                let look = RowItem {
                    icon: quick_icon(item.kind),
                    label: item.label,
                    hint: item.hint,
                    disabled: item.disabled,
                };
                row.set(scene, look);
            }
        }
        let extras = extras_of(cx, id, &actions);
        if self.drawn.as_ref() != Some(&extras) {
            self.draw_extras(cx, &extras);
            self.drawn = Some(extras);
        }
    }

    // Rebuilds the DirectX and Quality rows from scratch for the new state.
    fn draw_extras(&mut self, cx: &mut Cx, extras: &Extras) {
        for row in [self.api.take(), self.quality.take()].into_iter().flatten() {
            row.hint.remove(cx);
        }
        if cx.scene().is_none() {
            return;
        }
        if let Some(look) = &extras.api {
            self.api = plant_api_row(cx, self.extras, look);
        }
        if let Some(look) = &extras.quality {
            self.quality = plant_quality_row(cx, self.extras, look);
        }
    }

    // Handles the menu's events, running a picked action or applying a DirectX or quality choice.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.expand.event(cx, event).is_some();
        let id = cx.stores.ui.active_game;
        let picked = self.rows.iter_mut().find_map(|(kind, row)| row.event(cx, event).then_some(*kind));
        if let Some(kind) = picked {
            self.expand.close(cx);
            run_quick(cx, kind, id);
            return true;
        }
        let drawn = self.drawn.clone();
        if let (Some(row), Some(look)) = (self.api.as_mut(), drawn.as_ref().and_then(|extras| extras.api.as_ref())) {
            took |= row.hint.event(cx, event);
            if let Some(value) = row.pills.event(cx, event, &look.value) {
                let api = GRAPHICS_APIS.iter().map(|(api, _)| *api).find(|api| api.as_str() == value);
                if let Some(api) = api {
                    customization_store::set_graphics_api(cx, id, api);
                }
                return true;
            }
        }
        if let (Some(row), Some(look)) =
            (self.quality.as_mut(), drawn.as_ref().and_then(|extras| extras.quality.as_ref()))
        {
            took |= row.hint.event(cx, event);
            if let Some(value) = row.pills.event(cx, event, &look.value) {
                if let Ok(quality) = value.parse() {
                    set_quality(cx, id, quality, false);
                }
                return true;
            }
            if row.apply.is_some_and(|apply| activated(cx, apply, event)) {
                apply_quality(cx, id, false);
                return true;
            }
        }
        took
    }

    // Removes the game rows' tooltips and the Quick settings menu.
    fn remove(self, cx: &mut Cx) {
        for row in [self.api, self.quality].into_iter().flatten() {
            row.hint.remove(cx);
        }
        self.expand.remove(cx);
    }
}

// ------------ The Corner ------------
// The pair of menus at the bottom right, 200 px wide each, 236 px once the window is at least 1000 px wide.

struct Community {
    expand: ExpandUp,
    list: NodeId,
    rows: Vec<(String, ActionRow)>,
    drawn: Option<Vec<(String, String)>>,
}

impl Community {
    // Builds the Community tools menu with an empty list.
    fn plant(cx: &mut Cx, parent: NodeId, window: (f32, f32)) -> Community {
        let props = labelled(USERS, t("home.communityTools.title"), menu_width(window.0));
        let expand = ExpandUp::plant(cx, parent, props);
        let body = expand.body();
        let list = cx.scene().map_or(body, |scene| {
            let list = scene.add(body, Content::Group);
            let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
            scene.set_style(list, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
            list
        });
        Community { expand, list, rows: Vec::new(), drawn: None }
    }

    // Rebuilds the tool rows from the game's community links, skipping the work when nothing changed.
    fn update(&mut self, cx: &mut Cx, window: (f32, f32)) {
        self.expand.set(cx, labelled(USERS, t("home.communityTools.title"), menu_width(window.0)));
        let id = cx.stores.ui.active_game;
        let shown = game(id);
        let official = t("home.communityTools.officialSite");
        let tools: Vec<(String, String)> = cx
            .stores
            .remote
            .links
            .get(id.as_str())
            .map(|links| links.community_tools.iter().map(|tool| (tool.name.clone(), tool.url.clone())).collect())
            .unwrap_or_default();
        let drawn: Vec<(String, String)> = tools
            .iter()
            .map(|(name, url)| (tool_label(name, shown.name, shown.short, &official), url.clone()))
            .collect();
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        for (_, row) in self.rows.drain(..) {
            scene.remove(row.node);
        }
        for ((name, url), (words, _)) in tools.iter().zip(&drawn) {
            let mut row = ActionRow::plant(scene, self.list, true);
            let item = RowItem { icon: tool_icon(name), label: words.clone(), hint: None, disabled: false };
            row.set(scene, item);
            self.rows.push((url.clone(), row));
        }
        self.drawn = Some(drawn);
    }

    // Handles the menu's events and opens a picked tool's link in the browser.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let took = self.expand.event(cx, event).is_some();
        let picked = self.rows.iter_mut().find_map(|(url, row)| row.event(cx, event).then(|| url.clone()));
        if let Some(url) = picked {
            self.expand.close(cx);
            open_external(cx, &url);
            return true;
        }
        took
    }
}

pub struct BottomRightActions {
    node: NodeId,
    community: Community,
    quick: Quick,
    window: (f32, f32),
}

impl BottomRightActions {
    // Builds the pair of corner menus at the bottom right of Home, sized to the current window.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> BottomRightActions {
        let client = window::client(cx.ui, cx.window);
        let window = (client.w, client.h);
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let inset = Edges { top: Dim::Auto, right: Dim::Px(16.0), bottom: Dim::Px(22.0), left: Dim::Auto };
            let style = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Row,
                align: Align::End,
                gap: (10.0, 0.0),
                ..Style::default()
            };
            scene.set_style(node, style);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let community = Community::plant(cx, node, window);
        let quick = Quick::plant(cx, node, window);
        let mut actions = BottomRightActions { node, community, quick, window };
        actions.update(cx);
        actions
    }

    // Refreshes both menus for the selected game.
    pub fn update(&mut self, cx: &mut Cx) {
        let window = self.window;
        self.community.update(cx, window);
        self.quick.update(cx, window);
    }

    // Refreshes the menus for a new window size, ignoring a zero width and an unchanged size.
    pub fn resized(&mut self, cx: &mut Cx, window: (f32, f32)) {
        if window != self.window && window.0 > 0.0 {
            self.window = window;
            self.update(cx);
        }
    }

    // Passes an event to both menus and tells whether either took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let community = self.community.event(cx, event);
        let quick = self.quick.event(cx, event);
        community || quick
    }

    // Removes both menus and their corner holder.
    pub fn remove(self, cx: &mut Cx) {
        self.community.expand.remove(cx);
        self.quick.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The menus' width breakpoint, the tools' labels and icons, and which quick actions are open for each game state.

#[cfg(test)]
mod tests;
