// ------------ Game Launch Options ------------
// The "Launch options" and "Danger zone" groups of Settings, Games: DirectX, download quality, Steam, launch arguments,
// a custom launcher, and uninstalling. Also the card row the settings parts draw their controls with.

use peebify_ui::event::{Access, Cursor, Event, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::look::{BoxLook, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::NodeId;
use peebify_ui::Color;

use super::game_maintenance::{config_of, remember_config, Facts};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, SegmentProps, SegmentedControl, Toggle};
use crate::views::components::ui::controls::ToggleProps;
use crate::views::components::ui::panels::{CardProps, GroupProps, SettingCard, SettingsGroup};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{flow, label, plate, Icon};
use crate::views::data::games::{GameId, GRAPHICS_APIS};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::game_actions::{apply_quality, check_quality, load_quality, quality_label, set_quality};
use crate::views::lib::game_actions::{set_steam, QualityState};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CPU, GAMEPAD_2, LAYERS, ROCKET, TERMINAL_SQUARE, TRASH_2};
use crate::views::lib::ipc::RESOURCE_QUALITY_OPTIONS;
use crate::views::lib::ipc::{default_graphics_api, set_config_value, set_custom_launcher, SteamInstall};
use crate::views::store::customization_store::set_graphics_api;
use crate::views::theme::{self, InputLook, TEXT_INPUT};
use serde_json::json;

const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const ARGS_WIDTH: f32 = 220.0;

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

// ------------ Card Rows ------------
// A setting card that comes and goes in its own slot, so it keeps its place in the box, with a row of controls:
// buttons (each with an optional tip), segments and switches. Each control has an id; the event says which was used.

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Button { id: &'static str, props: ButtonProps, tip: Option<String> },
    Segments { id: &'static str, props: SegmentProps },
    Toggle { id: &'static str, props: ToggleProps },
}

impl Control {
    // Returns the control's id and kind, so a change of kind or tip plants it again.
    fn key(&self) -> (&'static str, u8) {
        match self {
            Control::Button { id, tip, .. } => (id, if tip.is_some() { 1 } else { 0 }),
            Control::Segments { id, .. } => (id, 2),
            Control::Toggle { id, .. } => (id, 3),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Pressed(&'static str),
    Segment(&'static str, String),
    Toggled(&'static str, bool),
}

enum Planted {
    Button(Option<Hint>, ActionButton),
    Segments(SegmentedControl),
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
                Planted::Toggle(toggle) => toggle.remove(cx),
            }
        }
    }

    // Returns which control was pressed, switched or set to a new segment, or nothing.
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

// ------------ Launch Arguments ------------
// A one-line box 220 px wide, saved when it loses the focus or on Enter (never mid-composition); dimmed while a custom
// launcher takes over.

// Returns the arguments box's frame, outlined in the focus color while focused.
fn args_frame(look: InputLook, focused: bool) -> BoxLook {
    plate(look.fill, Some((if focused { look.focused } else { look.border }, false)), look.radius)
}

// Returns the arguments field's text, placeholder, caret and selection looks.
fn args_look() -> FieldLook {
    FieldLook {
        text: label("", theme::sans(12.5, 400), TEXT_INPUT.text),
        placeholder: t("maintenance.launchArgs.placeholder"),
        placeholder_color: TEXT_INPUT.placeholder,
        caret: TEXT_INPUT.text,
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

struct Args {
    row: CardRow,
    frame: Option<(NodeId, NodeId)>,
    loaded: Option<GameId>,
    saved: String,
    focused: bool,
    worded: String,
}

impl Args {
    // Shows the launch arguments card and box, loading the game's saved arguments when the game changes.
    fn dress(&mut self, cx: &mut Cx<'_>, props: CardProps, disabled: bool, id: GameId) {
        self.row.set(cx, Some((props, Vec::new())));
        let control = self.row.card.as_ref().map(|card| card.control);
        let saved = config_of(cx, id).map(|config| config.launch_args);
        let (Some(control), Some(scene)) = (control, cx.scene()) else {
            return;
        };
        let (frame, input) = *self.frame.get_or_insert_with(|| {
            let frame = scene.add(control, Content::Box(args_frame(TEXT_INPUT, false)));
            let padding = Edges { top: 9.0, right: 13.0, bottom: 9.0, left: 13.0 };
            scene.set_style(frame, Style { size: (Dim::Px(ARGS_WIDTH), Dim::Auto), padding, shrink: 0.0, ..flow() });
            let input = scene.add(frame, Content::Field(args_look()));
            let size = (Dim::Auto, Dim::Px(18.75));
            scene.set_style(input, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), size, ..flow() });
            (frame, input)
        });
        let cursor = if disabled { Cursor::NotAllowed } else { Cursor::Text };
        scene.set_input(frame, Input { hit: Hit::Box, cursor, disabled, ..Input::default() });
        scene.set_input(input, Input { disabled, ..field::INPUT });
        let look = args_look();
        if look.placeholder != self.worded {
            self.worded = look.placeholder.clone();
            scene.set_content(input, Content::Field(look));
        }
        scene.set_access(input, Access::new(Role::TextInput, &t("maintenance.launchArgs.title")));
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

    // Saves the arguments on Enter or when the box loses focus, never mid-composition, unless unchanged.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event, id: GameId) -> bool {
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
        remember_config(cx, id, |config| config.launch_args = trimmed.clone());
        set_config_value(cx, &format!("games.{}.launchArgs", id.as_str()), json!(trimmed), |_, _, _| {});
        matches!(event, Event::Submit { .. })
    }
}

// ------------ The Groups ------------

pub struct LaunchOptions {
    launch: SettingsGroup,
    danger: SettingsGroup,
    directx: CardRow,
    quality: CardRow,
    steam: CardRow,
    args: Args,
    launcher: CardRow,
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

impl LaunchOptions {
    // Builds the Launch options and Danger zone groups with an empty slot for each card.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> LaunchOptions {
        let launch = SettingsGroup::plant(cx, parent, GroupProps::default());
        let body = launch.body.node;
        let directx = CardRow::plant(cx, body);
        let quality = CardRow::plant(cx, body);
        let steam = CardRow::plant(cx, body);
        let args = Args {
            row: CardRow::plant(cx, body),
            frame: None,
            loaded: None,
            saved: String::new(),
            focused: false,
            worded: String::new(),
        };
        let launcher = CardRow::plant(cx, body);
        let danger = SettingsGroup::plant(cx, parent, GroupProps::default());
        let uninstall = CardRow::plant(cx, danger.body.node);
        LaunchOptions { launch, danger, directx, quality, steam, args, launcher, uninstall }
    }

    // Refreshes the DirectX, quality, Steam, arguments and custom launcher cards for the game.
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
        self.args.dress(cx, args, custom, id);
        let chosen = [("path", Arg::Text(facts.custom_launcher.clone()))];
        let description = if custom {
            tv("maintenance.customLauncher.chosen", &chosen)
        } else {
            t("maintenance.customLauncher.description")
        };
        let pick = if custom { "maintenance.customLauncher.change" } else { "maintenance.customLauncher.choose" };
        let launcher = CardProps {
            title: t("maintenance.customLauncher.title"),
            description: Some(description),
            icon: icon(ROCKET),
            ..CardProps::default()
        };
        let controls = vec![
            Control::Button { id: "choose", props: button(t(pick), false), tip: None },
            Control::Button { id: "clear", props: button(t("maintenance.customLauncher.clear"), !custom), tip: None },
        ];
        self.launcher.set(cx, Some((launcher, controls)));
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
        if self.args.event(cx, event, id) {
            return true;
        }
        let picked = [&mut self.directx, &mut self.quality, &mut self.steam, &mut self.launcher, &mut self.uninstall]
            .into_iter()
            .find_map(|row| row.event(cx, event));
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
            Picked::Pressed("apply") => apply_quality(cx, id, true),
            Picked::Pressed("check") => check_quality(cx, id, true),
            Picked::Toggled("steam", on) => {
                if let Some(steam) = facts.actions.steam.clone() {
                    set_steam(cx, id, SteamInstall { launch_via_steam: on, ..steam });
                }
                let key = format!("games.{}.launchViaSteam", id.as_str());
                set_config_value(cx, &key, json!(on), move |cx, _, _| load_quality(cx, id, true));
            }
            Picked::Pressed(which @ ("choose" | "clear")) => {
                set_custom_launcher(cx, id, which == "choose", move |cx, _, path| {
                    if let Some(path) = path {
                        remember_config(cx, id, |config| config.custom_launcher = path.clone());
                    }
                });
            }
            Picked::Pressed("uninstall") => facts.actions.confirm_uninstall(cx),
            _ => return false,
        }
        true
    }

    // Removes every card row and both groups.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in [self.directx, self.quality, self.steam, self.args.row, self.launcher, self.uninstall] {
            row.remove(cx);
        }
        self.launch.remove(cx);
        self.danger.remove(cx);
    }
}

// ------------ Tests ------------
// The download sizes line under the quality row, and a control's identity, which replants when a tip comes or goes.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::views::data::games::ResourceQuality;
    use crate::views::lib::ipc::QualitySize;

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
}
