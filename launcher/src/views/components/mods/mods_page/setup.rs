// ------------ Mods Page Setup ------------
// The mod tools setup inside the Mods page's mod support box: the expander and its rows, the loader's own settings,
// and changing the mod tools folder.

use std::rc::Rc;

use peebify_ui::event::Event;
use peebify_ui::scene::NodeId;

use super::{column, icon, push, setup_summary, Ask, Facts};
use crate::views::app::{Cx, Screens};
use crate::views::components::settings::setting_row::{ExpanderProps, NumberField, NumberProps, SettingsExpander};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, SegmentProps, SegmentedControl};
use crate::views::components::ui::controls::{Toggle, ToggleProps};
use crate::views::components::ui::panels::{CardProps, SettingCard};
use crate::views::components::ui::{flow, Icon};
use crate::views::data::games::game;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{EYE, FOLDER_COG, FOLDER_OPEN, LOCK, PUZZLE, REFRESH_CW, SETTINGS_2};
use crate::views::lib::icons::{SLIDERS_HORIZONTAL, TIMER, WAND_2};
use crate::views::lib::ipc_mods::{
    choose_mods_path, get_mods_status, reset_mods_path, LoaderSetting, LoaderSettingKind,
};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::mods_store;
use crate::views::store::notifications_store::{Notice, NotifType};

const MILLIS_MAX: f64 = 10_000.0;

// ------------ A Card With A Switch ------------

pub(super) struct Switch {
    card: SettingCard,
    pub(super) toggle: Toggle,
}

impl Switch {
    // Plants a setting card with a switch in its control slot.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, card: CardProps, toggle: ToggleProps) -> Switch {
        let card = SettingCard::plant(cx, parent, card);
        let toggle = Toggle::plant(cx, card.control, toggle);
        Switch { card, toggle }
    }

    // Updates the card and its switch.
    pub(super) fn set(&mut self, cx: &mut Cx, card: CardProps, toggle: ToggleProps) {
        self.card.set(cx, card);
        self.toggle.set(cx, toggle);
    }
}

// Returns full-size switch props with the given state and spoken label.
pub(super) fn switch(checked: bool, disabled: bool, aria: &str) -> ToggleProps {
    ToggleProps { checked, disabled, aria: Some(aria.to_string()), compact: false }
}

// ------------ Loader Rows ------------
// One card per loader setting the page draws: a switch for on/off, segments for a choice, a millisecond box.

enum LoaderControl {
    Toggle(Toggle),
    Choice(SegmentedControl),
    Millis(NumberField),
}

struct LoaderRow {
    shape: (String, LoaderSettingKind, Vec<(String, String)>),
    card: SettingCard,
    control: LoaderControl,
}

// Returns what decides a loader row's control: its id, kind and choice options.
fn loader_shape(row: &LoaderSetting) -> (String, LoaderSettingKind, Vec<(String, String)>) {
    let options = row.options.iter().flatten().map(|option| (option.value.clone(), option.label.clone())).collect();
    (row.id.clone(), row.kind, options)
}

// Returns a loader setting's card, with an icon that matches its kind.
fn loader_card(row: &LoaderSetting) -> CardProps {
    let shape = match row.kind {
        LoaderSettingKind::Bool => EYE,
        LoaderSettingKind::Choice => SLIDERS_HORIZONTAL,
        LoaderSettingKind::Millis | LoaderSettingKind::Key => TIMER,
    };
    let description =
        tv("mods.page.setup.loaderSettingDescription", &[("description", Arg::Text(row.description.clone()))]);
    CardProps { title: row.label.clone(), description: Some(description), icon: icon(shape), ..CardProps::default() }
}

// Returns a millisecond box's props within the setting's bounds, off while the game is not loaded.
pub(super) fn millis_props(row: &LoaderSetting, current: bool) -> NumberProps {
    let bound = |value: Option<f64>, fallback: f64| value.unwrap_or(fallback).clamp(0.0, f64::from(u32::MAX)) as u32;
    NumberProps {
        value: row.value.clone(),
        min: bound(row.min, 0.0),
        max: bound(row.max, MILLIS_MAX),
        unit: t("mods.page.setup.msUnit"),
        zero_label: "0".to_string(),
        disabled: !current,
        aria: Some(row.label.clone()),
    }
}

impl LoaderRow {
    // Plants a loader setting's card with its switch, segments or millisecond box.
    fn plant(cx: &mut Cx, parent: NodeId, row: &LoaderSetting, current: bool) -> LoaderRow {
        let card = SettingCard::plant(cx, parent, loader_card(row));
        let shape = loader_shape(row);
        let slot = card.control;
        let control = match row.kind {
            LoaderSettingKind::Bool => LoaderControl::Toggle(Toggle::plant(cx, slot, switch(false, true, ""))),
            LoaderSettingKind::Choice => {
                LoaderControl::Choice(SegmentedControl::plant(cx, slot, SegmentProps::default()))
            }
            LoaderSettingKind::Millis | LoaderSettingKind::Key => {
                LoaderControl::Millis(NumberField::plant(cx, slot, millis_props(row, current)))
            }
        };
        let mut drawn = LoaderRow { shape, card, control };
        drawn.set(cx, row, current);
        drawn
    }

    // Updates the loader row's card and control from the setting's current value.
    fn set(&mut self, cx: &mut Cx, row: &LoaderSetting, current: bool) {
        self.card.set(cx, loader_card(row));
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.set(cx, switch(row.value == "1", !current, &row.label)),
            LoaderControl::Choice(segments) => {
                let options = self.shape.2.clone();
                let props = SegmentProps {
                    options,
                    value: row.value.clone(),
                    aria: Some(row.label.clone()),
                    ..SegmentProps::default()
                };
                segments.set(cx, props);
            }
            LoaderControl::Millis(number) => number.set(cx, millis_props(row, current)),
        }
    }

    // Returns the new value the user set on the loader row, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.event(cx, event).map(|on| if on { "1" } else { "0" }.to_string()),
            LoaderControl::Choice(segments) => segments.event(cx, event),
            LoaderControl::Millis(number) => number.event(cx, event),
        }
    }
}

// ------------ Mod Tools Setup ------------
// The expander under the mod support switch: use mods in this game, the DX11 notice, the game's own mod settings,
// refreshing the mod list, the loader's settings and the mod tools folder.

pub(super) struct Tools {
    expander: SettingsExpander,
    use_mods: Switch,
    dx11_slot: NodeId,
    dx11: Option<SettingCard>,
    settings_slot: NodeId,
    settings: Vec<(String, Switch)>,
    rescan: SettingCard,
    rescan_button: ActionButton,
    loader_slot: NodeId,
    loader: Vec<LoaderRow>,
    folder: SettingCard,
    open: ActionButton,
    change: ActionButton,
    reset: ActionButton,
}

// Returns the setup expander's props with its summary line and open state.
fn expander_props(facts: &Facts) -> ExpanderProps {
    ExpanderProps {
        icon: Icon { shape: SETTINGS_2, size: 18.0, spin: false },
        title: t("mods.page.setup.title"),
        summary: Some(setup_summary(&facts.status, facts.name)),
        description: None,
        disabled: false,
        open: Some(facts.show_setup),
    }
}

// Returns the use-mods card and switch, off without mod tools or while the game is not loaded.
fn use_mods_props(facts: &Facts) -> (CardProps, ToggleProps) {
    let title = tv("mods.page.setup.useMods", &facts.game_var());
    let key = match (facts.tools, facts.status.experimental) {
        (false, _) => "mods.page.setup.useModsNoTools",
        (true, true) => "mods.page.setup.useModsExperimental",
        (true, false) => "mods.page.setup.useModsDescription",
    };
    let card = CardProps {
        title: title.clone(),
        description: Some(t(key)),
        icon: icon(PUZZLE),
        disabled: !facts.tools,
        ..CardProps::default()
    };
    (card, switch(facts.status.game_enabled, !facts.tools || !facts.current, &title))
}

// Returns the mod tools folder card, saying when the folder is the default one.
fn folder_props(facts: &Facts) -> CardProps {
    let path = facts.status.toolchain_path.clone();
    let description = if facts.status.is_default {
        tv("mods.page.setup.folderDefault", &[("path", Arg::Text(path))]).trim().to_string()
    } else {
        path
    };
    CardProps {
        title: t("mods.page.setup.folderTitle"),
        description: Some(description),
        icon: icon(FOLDER_COG),
        ..CardProps::default()
    }
}

// Returns the refresh card and its button, spinning and disabled while a refresh runs.
fn rescan_props(facts: &Facts) -> (CardProps, ButtonProps) {
    let card = CardProps {
        title: t("mods.page.setup.rescanTitle"),
        description: Some(t("mods.page.setup.rescanDescription")),
        icon: icon(REFRESH_CW),
        ..CardProps::default()
    };
    let spin = facts.rescanning && !peebify_ui::motion::reduced();
    let button = ButtonProps {
        label: t("common.refresh"),
        icon: Some(Icon { shape: REFRESH_CW, size: 15.0, spin }),
        disabled: facts.rescanning || !facts.current,
        ..ButtonProps::default()
    };
    (card, button)
}

// Returns the folder's open, change and reset buttons, with reset off on the default folder.
fn folder_buttons(facts: &Facts) -> [ButtonProps; 3] {
    let open = ButtonProps {
        label: t("common.open"),
        icon: Some(Icon { shape: FOLDER_OPEN, size: 15.0, spin: false }),
        disabled: !facts.tools || !facts.current,
        ..ButtonProps::default()
    };
    let change = ButtonProps { label: t("mods.page.setup.change"), ..ButtonProps::default() };
    let reset = ButtonProps { label: t("common.reset"), disabled: facts.status.is_default, ..ButtonProps::default() };
    [open, change, reset]
}

impl Tools {
    // Plants the setup expander with every card and button, then fills them.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> Tools {
        let expander = SettingsExpander::plant(cx, parent, expander_props(facts));
        let body = expander.body;
        let (card, toggle) = use_mods_props(facts);
        let use_mods = Switch::plant(cx, body, card, toggle);
        let dx11_slot = column(cx, body, flow());
        let settings_slot = column(cx, body, flow());
        let (card, button) = rescan_props(facts);
        let rescan = SettingCard::plant(cx, body, card);
        let rescan_button = ActionButton::plant(cx, rescan.control, button);
        let loader_slot = column(cx, body, flow());
        let folder = SettingCard::plant(cx, body, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        let open = ActionButton::plant(cx, folder.control, open);
        let change = ActionButton::plant(cx, folder.control, change);
        let reset = ActionButton::plant(cx, folder.control, reset);
        let mut tools = Tools {
            expander,
            use_mods,
            dx11_slot,
            dx11: None,
            settings_slot,
            settings: Vec::new(),
            rescan,
            rescan_button,
            loader_slot,
            loader: Vec::new(),
            folder,
            open,
            change,
            reset,
        };
        tools.set(cx, facts);
        tools
    }

    // Redraws the setup, showing the DX11 notice only when mods force it on a game with an API choice.
    pub(super) fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        self.expander.set(cx, expander_props(facts));
        let (card, toggle) = use_mods_props(facts);
        self.use_mods.set(cx, card, toggle);
        let dx11 = facts.status.forces_dx11 && facts.status.game_enabled && game(facts.shown).graphics_api_choice;
        let dx11_card = CardProps {
            title: t("mods.page.setup.dx11Title"),
            description: Some(tv("mods.page.setup.dx11Description", &facts.game_var())),
            icon: icon(LOCK),
            ..CardProps::default()
        };
        match (dx11, self.dx11.as_mut()) {
            (true, Some(card)) => card.set(cx, dx11_card),
            (true, None) => self.dx11 = Some(SettingCard::plant(cx, self.dx11_slot, dx11_card)),
            (false, _) => {
                if let Some(card) = self.dx11.take() {
                    card.remove(cx);
                }
            }
        }
        self.set_game_settings(cx, facts);
        let (card, button) = rescan_props(facts);
        self.rescan.set(cx, card);
        self.rescan_button.set(cx, button);
        self.set_loader(cx, facts);
        self.folder.set(cx, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        self.open.set(cx, open);
        self.change.set(cx, change);
        self.reset.set(cx, reset);
    }

    // Keeps one switch per game mod setting, replanting them all when the keys change.
    fn set_game_settings(&mut self, cx: &mut Cx, facts: &Facts) {
        let rows = &facts.status.game_settings;
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        if keys != self.settings.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>() {
            for (_, row) in self.settings.drain(..) {
                row.card.remove(cx);
            }
        }
        for (at, row) in rows.iter().enumerate() {
            let card = CardProps {
                title: row.label.clone(),
                description: Some(row.description.clone()),
                icon: icon(WAND_2),
                ..CardProps::default()
            };
            let toggle = switch(row.value, !facts.current, &row.label);
            match self.settings.get_mut(at) {
                Some((_, drawn)) => drawn.set(cx, card, toggle),
                None => {
                    let drawn = Switch::plant(cx, self.settings_slot, card, toggle);
                    self.settings.push((row.key.clone(), drawn));
                }
            }
        }
    }

    // Keeps one row per drawn loader setting, replanting them all when their shapes change.
    fn set_loader(&mut self, cx: &mut Cx, facts: &Facts) {
        let shapes: Vec<_> = facts.loader.iter().map(loader_shape).collect();
        if shapes != self.loader.iter().map(|row| row.shape.clone()).collect::<Vec<_>>() {
            for row in self.loader.drain(..) {
                row.card.remove(cx);
            }
            for row in &facts.loader {
                let drawn = LoaderRow::plant(cx, self.loader_slot, row, facts.current);
                self.loader.push(drawn);
            }
            return;
        }
        for (drawn, row) in self.loader.iter_mut().zip(&facts.loader) {
            drawn.set(cx, row, facts.current);
        }
    }

    // Collects what the user changed in the setup as asks for the page.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) {
        if let Some(open) = self.expander.event(cx, event) {
            asks.push(Ask::Setup(open));
        }
        if let Some(on) = self.use_mods.toggle.event(cx, event) {
            asks.push(Ask::UseMods(on));
        }
        for (key, row) in &mut self.settings {
            if let Some(on) = row.toggle.event(cx, event) {
                asks.push(Ask::GameSetting(key.clone(), on));
            }
        }
        if self.rescan_button.event(cx, event).is_some() {
            asks.push(Ask::Rescan);
        }
        for row in &mut self.loader {
            if let Some(value) = row.event(cx, event) {
                asks.push(Ask::Loader(row.shape.0.clone(), value));
            }
        }
        for (button, ask) in [
            (&mut self.open, Ask::OpenFolder),
            (&mut self.change, Ask::ChangeFolder),
            (&mut self.reset, Ask::ResetFolder),
        ] {
            if button.event(cx, event).is_some() {
                asks.push(ask);
            }
        }
    }

    // Removes the loader rows and the whole expander.
    pub(super) fn remove(self, cx: &mut Cx) {
        for row in self.loader {
            row.card.remove(cx);
        }
        self.expander.remove(cx);
    }
}

pub(super) enum Setup {
    Unsupported(SettingCard),
    Tools(Box<Tools>),
}

// Returns the card shown when no loader supports the game.
pub(super) fn unsupported_props(facts: &Facts) -> CardProps {
    CardProps {
        title: tv("mods.page.unsupported.title", &facts.game_var()),
        description: Some(t("mods.page.unsupported.noLoader")),
        icon: icon(PUZZLE),
        ..CardProps::default()
    }
}

// ------------ Folder Changes ------------
// Changing or resetting the mod tools folder asks first; once it is done the toast says whether the tools are in it.

// Asks before changing or resetting the mod tools folder, then does it and announces the result.
pub(super) fn confirm_folder(cx: &mut Cx, reset: bool, folder: String, variant: String) {
    let (title, message, confirm) = if reset {
        (
            "mods.page.confirm.resetFolderTitle",
            "mods.page.confirm.resetFolderMessage",
            "mods.page.confirm.resetFolderConfirm",
        )
    } else {
        (
            "mods.page.confirm.changeFolderTitle",
            "mods.page.confirm.changeFolderMessage",
            "mods.page.confirm.changeFolderConfirm",
        )
    };
    let on_confirm = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let variant = variant.clone();
        let done = move |cx: &mut Cx<'_>, _: &mut Screens, path: Option<String>| announce_folder(cx, path, variant);
        if reset {
            reset_mods_path(cx, done);
        } else {
            choose_mods_path(cx, done);
        }
    });
    let confirm = Confirm {
        title: t(title),
        message: tv(message, &[("folder", Arg::Text(folder))]),
        confirm_label: Some(t(confirm)),
        cancel_label: None,
        danger: false,
        on_confirm,
    };
    modal_store::open_confirm(cx.stores, confirm);
}

// Refreshes the mods and tells in a toast whether the mod tools are in the new folder.
fn announce_folder(cx: &mut Cx, path: Option<String>, variant: String) {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return;
    };
    let active = cx.stores.ui.active_game;
    mods_store::refresh_if_current(cx, active.as_str());
    get_mods_status(cx, active, move |cx, _, status| {
        let key = if status.toolchain_installed {
            "mods.page.toasts.folderChangedFound"
        } else {
            "mods.page.toasts.folderChangedMissing"
        };
        let text = tv(key, &[("path", Arg::Text(path)), ("variant", Arg::Text(variant))]);
        push(cx, Notice::new(NotifType::Info, t("mods.page.toasts.folderChangedTitle"), text));
    });
}
