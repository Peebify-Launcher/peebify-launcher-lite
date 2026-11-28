// ------------ Setting Row ------------
// One settings row drawn from the settings table, and the controls only settings rows use: the number field and the
// expander that opens to show more settings.

use std::rc::Rc;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::focus;
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Edges, Position, Style};
use peebify_ui::motion::reduced;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::Color;

use crate::views::app::{Cx, Screens};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, SegmentProps, SegmentedControl, Toggle};
use crate::views::components::ui::controls::ToggleProps;
use crate::views::components::ui::panels::{CardProps, SettingCard};
use crate::views::components::ui::popover_menu::Fold;
use crate::views::components::ui::select::{Select, SelectProps};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::data::settings::{self, Choices, Kind, Setting, SettingOption};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{self, t};
use crate::views::lib::icons::{self, CHEVRON_DOWN, LOADER_2};
use crate::views::lib::ipc_games::{open_logs_folder, wipe_launcher_data};
use crate::views::lib::motion;
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::settings_store::Held;
use crate::views::store::{settings_store, Changed, Stores};
use crate::views::theme::{self, black, white, RADIUS_TILE, RADIUS_UI};

const NSFW: &str = "showNsfwMods";
const CLEAR_DATA: &str = "clearData";
const DRAFT_DIGITS: usize = 5;
const MEASURE: f32 = 56.0;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const CHEVRON_INK: Ink = Ink { rest: white(0.5), hover: white(1.0) };
const CHEVRON_MS: u32 = 200;
const FOCUS_LINE: f32 = 0.15 / 0.85;

// ------------ Row Rules ------------
// A row dims while its parent switch is off, its own rule holds, or for the NSFW mods row, while mods are off.
// A row marked to fold hides instead, and a value the list does not hold (from an older version) is still offered.

// Tells whether a switch setting is on, reading the value the other way for inverted ones.
pub fn setting_on(setting: &Setting, value: &str) -> bool {
    match setting.kind {
        Kind::Toggle { invert } => (value == "true") != invert,
        _ => false,
    }
}

// Returns the value to save for a switch turned on or off, flipped for inverted settings.
fn toggle_value(invert: bool, on: bool) -> &'static str {
    if on != invert {
        "true"
    } else {
        "false"
    }
}

// Tells whether the setting's parent switch exists and is not on.
fn parent_off<'a>(setting: &Setting, value_of: &impl Fn(&str) -> Option<&'a str>) -> bool {
    let parent = setting.parent.and_then(|id| settings::setting(id).map(|found| (id, found)));
    parent.is_some_and(|(id, found)| matches!(found.kind, Kind::Toggle { .. }) && value_of(id) != Some("true"))
}

// Tells whether a row is dimmed by its parent, its own disable rule or mods being off for the NSFW row.
fn row_disabled<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>, mods_enabled: bool) -> bool {
    parent_off(setting, &value_of) || setting.disabled(&value_of) || (setting.id == NSFW && !mods_enabled)
}

// Tells whether a folding row is hidden because its parent switch is off.
fn row_folded<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>) -> bool {
    setting.folds && parent_off(setting, &value_of)
}

// Returns the options as value and translated label pairs.
fn listed(options: &[SettingOption]) -> Vec<(String, String)> {
    options.iter().map(|option| (option.value.to_string(), option.label.text())).collect()
}

// Returns a dropdown's choices, listing the system language first and then every shipped language.
fn choices(options: Choices) -> Vec<(String, String)> {
    match options {
        Choices::List(options) => listed(options),
        Choices::Languages { system } => {
            let shipped = i18n::languages().into_iter().map(|language| (language.code, language.name));
            listed(&[system]).into_iter().chain(shipped).collect()
        }
    }
}

// Adds the current value to the choices when the list does not hold it, with its unit beside it.
fn options_for(mut list: Vec<(String, String)>, current: &str, unit: Option<&str>) -> Vec<(String, String)> {
    if !current.is_empty() && !list.iter().any(|(value, _)| value == current) {
        let shown = unit.map_or_else(|| current.to_string(), |unit| format!("{current} {unit}"));
        list.push((current.to_string(), shown));
    }
    list
}

// ------------ Clearing Launcher Data ------------
// Clear data asks first, then shows a toast and a spinning button on every row until the backend is done. Only one
// clear runs at a time.

#[derive(Default)]
struct Wiping(bool);

// Tells whether a launcher data clear is running.
fn wiping(cx: &mut Cx<'_>) -> bool {
    cx.ui.slot::<Wiping>().0
}

// Records whether a data clear is running and marks the settings as changed so rows redraw.
fn set_wiping(cx: &mut Cx<'_>, on: bool) {
    cx.ui.slot::<Wiping>().0 = on;
    cx.stores.changed.insert(Changed::SETTINGS);
}

// Starts clearing launcher data with a toast, doing nothing while a clear is already running.
fn clear_launcher_data(cx: &mut Cx<'_>) {
    if wiping(cx) {
        return;
    }
    set_wiping(cx, true);
    let notice = Notice::new(NotifType::Info, t("settings.clearData.toastTitle"), t("settings.clearData.toastText"));
    cx.stores.notifications.toast(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
    wipe_launcher_data(cx, |cx, _, _| set_wiping(cx, false));
}

// Runs a settings action button, asking for confirmation before clearing launcher data.
fn on_action(cx: &mut Cx<'_>, id: &str) {
    match id {
        "openLogs" => open_logs_folder(cx),
        CLEAR_DATA if !wiping(cx) => {
            let confirm = Confirm {
                title: t("settings.clearData.confirmTitle"),
                message: t("settings.clearData.confirmMessage"),
                confirm_label: Some(t("settings.items.clearData.button")),
                cancel_label: None,
                danger: true,
                on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| clear_launcher_data(cx)),
            };
            modal_store::open_confirm(cx.stores, confirm);
        }
        _ => {}
    }
}

// ------------ Row ------------
// Draws one setting as a card with its control and saves what is picked through the settings store.
// A new Interface size shows at once but saves only once its dropdown has closed, since saving rescales the window.

enum Control {
    Toggle(Toggle),
    Segmented(SegmentedControl),
    Select(Select),
    Number(NumberField),
    Action(ActionButton),
}

struct Drawn {
    card: CardProps,
    value: String,
    disabled: bool,
    busy: bool,
    folded: bool,
}

pub struct SettingRow {
    pub card: SettingCard,
    setting: &'static Setting,
    control: Control,
    fold: Option<Fold>,
    held: Option<Held>,
}

impl SettingRow {
    // Returns the stores whose changes redraw a settings row.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::LANGUAGE
    }

    // Plants the setting's card with the control for its kind, inside a fold when the row folds.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, setting: &'static Setting) -> SettingRow {
        let drawn = drawn(cx, setting);
        let fold = setting.folds.then(|| match cx.scene() {
            Some(scene) => Fold::plant(scene, parent),
            None => Fold::empty(parent),
        });
        let card = SettingCard::plant(cx, fold.as_ref().map_or(parent, |fold| fold.body), drawn.card.clone());
        let slot = card.control;
        let control = match setting.kind {
            Kind::Toggle { .. } => Control::Toggle(Toggle::plant(cx, slot, toggle_props(setting, &drawn))),
            Kind::Segmented { .. } => {
                Control::Segmented(SegmentedControl::plant(cx, slot, segment_props(setting, &drawn)))
            }
            Kind::Select { .. } => Control::Select(Select::plant(cx, slot, select_props(setting, &drawn))),
            Kind::Number { .. } => Control::Number(NumberField::plant(cx, slot, number_props(setting, &drawn))),
            Kind::Action { .. } => Control::Action(ActionButton::plant(cx, slot, button_props(setting, &drawn))),
        };
        let mut row = SettingRow { card, setting, control, fold, held: None };
        if let Some(fold) = row.fold.as_mut().filter(|_| !drawn.folded) {
            fold.set_now(cx, true);
        }
        row
    }

    // Redraws the card and control, opens or shuts the fold and saves a held value once its list has closed.
    pub fn update(&mut self, cx: &mut Cx<'_>) {
        let setting = self.setting;
        let drawn = drawn(cx, setting);
        self.card.set(cx, drawn.card.clone());
        match &mut self.control {
            Control::Toggle(toggle) => toggle.set(cx, toggle_props(setting, &drawn)),
            Control::Segmented(segments) => segments.set(cx, segment_props(setting, &drawn)),
            Control::Select(select) => select.set(cx, select_props(setting, &drawn)),
            Control::Number(number) => number.set(cx, number_props(setting, &drawn)),
            Control::Action(button) => button.set(cx, button_props(setting, &drawn)),
        }
        if let Some(fold) = self.fold.as_mut() {
            fold.go(cx, !drawn.folded);
        }
        self.save_held(cx);
    }

    // Saves what the control picked, holding a rescaling value while its list is still open.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(fold) = self.fold.as_mut() {
            fold.event(cx, event);
        }
        let id = self.setting.id;
        let picked = match &mut self.control {
            Control::Toggle(toggle) => {
                let invert = matches!(self.setting.kind, Kind::Toggle { invert: true });
                toggle.event(cx, event).map(|on| toggle_value(invert, on).to_string())
            }
            Control::Segmented(segments) => segments.event(cx, event),
            Control::Select(select) => select.event(cx, event),
            Control::Number(number) => number.event(cx, event),
            Control::Action(button) => {
                let pressed = button.event(cx, event).is_some();
                if pressed {
                    on_action(cx, id);
                }
                return pressed;
            }
        };
        let Some(value) = picked else {
            self.save_held(cx);
            return false;
        };
        let pouring = self.list_shown();
        if pouring && (self.held.is_some() || settings_store::rescales(cx.stores, id, &value)) {
            self.held = Some(settings_store::hold(cx, id, &value));
        } else {
            settings_store::set(cx, id, &value);
        }
        !matches!(event, Event::Focus { .. })
    }

    // Removes the control, the card and the fold, saving any value still held.
    pub fn remove(self, cx: &mut Cx<'_>) {
        match self.control {
            Control::Toggle(toggle) => toggle.remove(cx),
            Control::Segmented(segments) => segments.remove(cx),
            Control::Select(select) => select.remove(cx),
            Control::Number(number) => number.remove(cx),
            Control::Action(button) => button.remove(cx),
        }
        if let Some(held) = self.held {
            settings_store::save(cx, held);
        }
        self.card.remove(cx);
        if let Some(mut fold) = self.fold {
            fold.stop(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(fold.clip);
            }
        }
    }

    // Tells whether the row's dropdown list is open.
    fn list_shown(&self) -> bool {
        matches!(&self.control, Control::Select(select) if select.list_shown())
    }

    // Saves the held value once the dropdown list has closed.
    fn save_held(&mut self, cx: &mut Cx<'_>) {
        if self.list_shown() {
            return;
        }
        if let Some(held) = self.held.take() {
            settings_store::save(cx, held);
        }
    }
}

// Works out the row's card, current value, dimming, busy and folded state from the stores.
fn drawn(cx: &mut Cx<'_>, setting: &Setting) -> Drawn {
    let busy = setting.id == CLEAR_DATA && wiping(cx);
    let stores: &Stores = cx.stores;
    let values = &stores.settings.values;
    let disabled = row_disabled(setting, |id| values.get(id).map(String::as_str), stores.mods.master_enabled);
    let folded = row_folded(setting, |id| values.get(id).map(String::as_str));
    let card = CardProps {
        title: setting.title.text(),
        description: Some(t(setting.description)),
        icon: icons::lucide(setting.icon).map(|shape| Icon { shape, size: 18.0, spin: false }),
        disabled,
        danger: false,
        nested: setting.indent,
        compact: false,
    };
    Drawn { card, value: stores.settings.value(setting.id).to_string(), disabled, busy, folded }
}

// Returns the switch's settings from the row's value and dimming.
fn toggle_props(setting: &Setting, drawn: &Drawn) -> ToggleProps {
    let checked = setting_on(setting, &drawn.value);
    ToggleProps { checked, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()), compact: false }
}

// Returns the segmented control's settings, keeping a value the options do not hold.
fn segment_props(setting: &Setting, drawn: &Drawn) -> SegmentProps {
    let (options, width) = match setting.kind {
        Kind::Segmented { options, width } => (options_for(listed(options), &drawn.value, None), width),
        _ => (Vec::new(), None),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    SegmentProps { options, value, width, disabled, aria, compact: false }
}

// Returns the dropdown's settings, keeping a value the choices do not hold.
fn select_props(setting: &Setting, drawn: &Drawn) -> SelectProps {
    let options = match setting.kind {
        Kind::Select { options, unit } => options_for(choices(options), &drawn.value, unit),
        _ => Vec::new(),
    };
    SelectProps { value: drawn.value.clone(), options, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()) }
}

// Returns the number field's settings with the setting's range and unit.
fn number_props(setting: &Setting, drawn: &Drawn) -> NumberProps {
    let (min, max, unit) = match setting.kind {
        Kind::Number { min, max, unit } => (min, max, unit.to_string()),
        _ => (0, 0, String::new()),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    NumberProps { value, min, max, unit, zero_label: String::new(), disabled, aria }
}

// Returns the action button's settings, showing a spinner and Clearing while data is being cleared.
fn button_props(setting: &Setting, drawn: &Drawn) -> ButtonProps {
    let button = match setting.kind {
        Kind::Action { button, .. } => button.text(),
        _ => String::new(),
    };
    let label = if drawn.busy { t("settings.clearData.clearing") } else { button };
    let icon = drawn.busy.then_some(Icon { shape: LOADER_2, size: 15.0, spin: !reduced() });
    ButtonProps { label, icon, disabled: drawn.busy, ..ButtonProps::default() }
}

// ------------ Number Field ------------
// A number box with a unit label, applied on leaving it or Enter and clamped to the allowed range.
// Empty means off where the box has a zero label, and 0 or anything not a number shows as an empty box.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NumberProps {
    pub value: String,
    pub min: u32,
    pub max: u32,
    pub unit: String,
    pub zero_label: String,
    pub disabled: bool,
    pub aria: Option<String>,
}

// Returns the value as the box shows it, empty for zero or anything not a whole number.
pub fn shown_number(value: &str) -> String {
    let number = !value.is_empty() && value.chars().all(|c| c.is_ascii_digit());
    if value == "0" || !number {
        String::new()
    } else {
        value.to_string()
    }
}

// Returns what the box shows after leaving it and the value to save, or nothing when unchanged.
pub fn committed(draft: &str, value: &str, min: u32, max: u32, zero_label: &str) -> (String, Option<String>) {
    let typed = draft.parse::<u64>().ok();
    if draft.is_empty() && zero_label.is_empty() {
        return (shown_number(value), None);
    }
    if draft.is_empty() || (!zero_label.is_empty() && typed == Some(0)) {
        return (String::new(), (value != "0").then(|| "0".to_string()));
    }
    let clamped = typed.unwrap_or(0).clamp(u64::from(min), u64::from(max.max(min))).to_string();
    let change = (clamped != value).then(|| clamped.clone());
    (clamped, change)
}

// Returns the number box's dark frame.
fn number_frame() -> BoxLook {
    plate(black(0.3), Some((white(0.15), false)), RADIUS_UI)
}

// Returns the focus ring that fades in over the number box.
fn number_ring() -> BoxLook {
    plate(white(0.0), Some((white(FOCUS_LINE), false)), RADIUS_UI)
}

// Returns the digits-only field look, showing the zero label as its placeholder.
fn number_look(zero_label: &str) -> FieldLook {
    FieldLook {
        text: label("", theme::sans(13.0, 500), white(1.0)),
        placeholder: zero_label.to_string(),
        placeholder_color: white(0.45),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(DRAFT_DIGITS),
        digits: true,
        hidden: false,
    }
}

pub struct NumberField {
    pub node: NodeId,
    ring: NodeId,
    field: NodeId,
    unit: NodeId,
    props: NumberProps,
    draft: String,
    focused: bool,
}

impl NumberField {
    // Plants the number box with its focus ring, field and unit label.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: NumberProps) -> NumberField {
        let draft = shown_number(&props.value);
        let Some(scene) = cx.scene() else {
            let (node, ring, field, unit) = (parent, parent, parent, parent);
            return NumberField { node, ring, field, unit, props, draft, focused: false };
        };
        let node = scene.add(parent, Content::Box(number_frame()));
        let ring = scene.add(node, Content::Box(number_ring()));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(ring, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(ring, Input { hit: Hit::None, ..Input::default() });
        scene.set(ring, Property::Opacity, 0.0);
        let field = scene.add(node, Content::Field(number_look(&props.zero_label)));
        let unit = scene.add(node, plain_text());
        let padding = Edges { top: 9.0, right: 12.0, bottom: 9.0, left: 15.0 };
        let row =
            Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() };
        scene.set_style(node, row);
        scene.set_style(field, Style { size: (Dim::Px(76.0), Dim::Auto), shrink: 0.0, ..flow() });
        scene.set_style(unit, Style { shrink: 0.0, ..flow() });
        scene.set_input(unit, Input { hit: Hit::None, ..Input::default() });
        field::set_value(scene, field, &draft);
        let mut number = NumberField { node, ring, field, unit, props: NumberProps::default(), draft, focused: false };
        number.dress(scene, props);
        number
    }

    // Applies new settings, replacing the typed text only when the stored value changed.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: NumberProps) {
        if props == self.props {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let external = shown_number(&props.value);
        if external != shown_number(&self.props.value) {
            self.draft = external;
            field::set_value(scene, self.field, &self.draft);
        }
        self.dress(scene, props);
    }

    // Tracks typing and focus, and returns the value to save when the box is left or Enter is pressed.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<String> {
        match event {
            Event::Edited { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.draft = field::value(scene, self.field);
                self.show_unit(scene);
                None
            }
            Event::Submit { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.focused = false;
                self.glow(scene);
                focus::focus(scene, None, false);
                self.commit(scene)
            }
            Event::Focus { node, .. } => {
                let focused = *node == Some(self.field);
                if focused == self.focused {
                    return None;
                }
                self.focused = focused;
                let scene = cx.scene()?;
                self.glow(scene);
                if focused {
                    None
                } else {
                    self.commit(scene)
                }
            }
            _ => None,
        }
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Clamps the typed text, shows the result and returns the value to save when it changed.
    fn commit(&mut self, scene: &mut Scene) -> Option<String> {
        let props = &self.props;
        let (draft, change) = committed(&self.draft, &props.value, props.min, props.max, &props.zero_label);
        self.draft = draft;
        field::set_value(scene, self.field, &self.draft);
        self.show_unit(scene);
        change
    }

    // Fades the focus ring in or out to match the focus.
    fn glow(&self, scene: &mut Scene) {
        let shown = if self.focused { 1.0 } else { 0.0 };
        scene.animate(self.ring, &[(Property::Opacity, shown)], motion::css(motion::HOVER_MS));
    }

    // Applies the dimming, field look and accessible name and redraws the unit.
    fn dress(&mut self, scene: &mut Scene, props: NumberProps) {
        scene.set_input(self.node, Input { hit: Hit::Children, disabled: props.disabled, ..Input::default() });
        scene.set(self.node, Property::Opacity, if props.disabled { 0.5 } else { 1.0 });
        scene.set_content(self.field, Content::Field(number_look(&props.zero_label)));
        scene.set_input(self.field, Input { disabled: props.disabled, ..field::INPUT });
        scene.set_access(self.field, Access::new(Role::TextInput, props.aria.as_deref().unwrap_or_default()));
        self.props = props;
        self.show_unit(scene);
    }

    // Shows the unit beside the number, hiding it while the box is empty.
    fn show_unit(&self, scene: &mut Scene) {
        let unit = if self.draft.is_empty() { "" } else { self.props.unit.as_str() };
        scene.set_content(self.unit, Content::Text(label(unit, theme::sans(13.0, 500), white(0.45))));
    }
}

// ------------ Settings Expander ------------
// A row that opens to show more settings, with a summary while closed and the full description while open.
// The owner plants into control and body. Given open, the owner holds the state and event reports the ask.

#[derive(Clone, Debug, PartialEq)]
pub struct ExpanderProps {
    pub icon: Icon,
    pub title: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub disabled: bool,
    pub open: Option<bool>,
}

// Returns the line under the title, the description while open and the summary while closed.
pub fn expander_line(shown: bool, summary: Option<&str>, description: Option<&str>) -> Option<String> {
    let line = if shown { description.or(summary) } else { summary };
    line.filter(|line| !line.is_empty()).map(str::to_string)
}

struct Head {
    row: NodeId,
    button: NodeId,
    tile: NodeId,
    icon: Option<NodeId>,
    column: NodeId,
    title: NodeId,
    line: Option<NodeId>,
    chevron: NodeId,
}

pub struct SettingsExpander {
    pub node: NodeId,
    pub control: NodeId,
    pub body: NodeId,
    head: Option<Head>,
    fold: Fold,
    props: ExpanderProps,
    own_open: bool,
    shown: bool,
}

impl SettingsExpander {
    // Plants the expander's head, control slot, chevron and folding body, open at once when asked.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: ExpanderProps) -> SettingsExpander {
        let measure = measure_of(cx);
        let empty = |node, props| SettingsExpander {
            node,
            control: node,
            body: node,
            head: None,
            fold: Fold::empty(node),
            props,
            own_open: false,
            shown: false,
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, Content::Group);
        let row = scene.add(node, plain_box());
        let button = scene.add(row, Content::Group);
        let tile = scene.add(button, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let column = scene.add(button, Content::Group);
        let title = scene.add(column, plain_text());
        let right = scene.add(row, Content::Group);
        let control = scene.add(right, Content::Group);
        let knob = scene.add(right, Content::Group);
        let chevron = plant_icon(scene, knob, Icon { shape: CHEVRON_DOWN, size: 16.0, spin: false }, white(1.0));
        let fold = Fold::plant(scene, node);
        let body = scene.add(fold.body, Content::Box(plate(black(0.14), None, 0.0)));
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        let head = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(row, head);
        let rest = BoxLook::default();
        scene.set_states(row, lit(&rest, plate(white(0.04), None, 0.0), None));
        let min = (Dim::Px(0.0), Dim::Auto);
        let line = Style { align: Align::Center, gap: (12.0, 0.0), grow: 1.0, min, ..flow() };
        scene.set_style(button, line);
        let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        scene.set_style(title, flow());
        scene.set_style(right, Style { align: Align::Center, gap: (8.0, 0.0), shrink: 0.0, ..flow() });
        scene.set_style(control, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        let square = (Dim::Px(32.0), Dim::Px(32.0));
        scene.set_style(knob, Style { size: square, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_input(knob, Input { hit: Hit::None, ..Input::default() });
        scene.set(chevron, Property::Rotation, 0.0);
        scene.set(chevron, Property::Opacity, CHEVRON_INK.opacity(false));
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let head = Head { row, button, tile, icon: None, column, title, line: None, chevron };
        let mut expander = SettingsExpander { control, body, head: Some(head), fold, ..empty(node, props.clone()) };
        expander.dress(scene, props, measure);
        let shown = expander.open() && !expander.props.disabled;
        expander.shown = shown;
        if shown {
            expander.fold.set_now(cx, true);
            if let Some(scene) = cx.scene() {
                scene.set(chevron, Property::Rotation, 180.0);
                let props = expander.props.clone();
                expander.dress(scene, props, measure);
            }
        }
        expander
    }

    // Applies new settings and opens or closes the body to match, doing nothing when unchanged.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: ExpanderProps) {
        if props == self.props {
            return;
        }
        let measure = measure_of(cx);
        if let Some(scene) = cx.scene() {
            self.dress(scene, props, measure);
        }
        self.go(cx);
    }

    // Lights the chevron on hover and returns whether a press asked to open or close.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<bool> {
        self.fold.event(cx, event);
        let (row, button, chevron) = self.head.as_ref().map(|head| (head.row, head.button, head.chevron))?;
        if let Event::Hover { node, on } = event {
            if *node == row {
                if let Some(scene) = cx.scene() {
                    ink_to(scene, chevron, CHEVRON_INK, *on);
                }
            }
            return None;
        }
        if self.props.disabled || !(activated(cx, row, event) || activated(cx, button, event)) {
            return None;
        }
        let open = !self.open();
        if self.props.open.is_none() {
            self.own_open = open;
            self.go(cx);
        }
        Some(open)
    }

    // Stops the fold and removes the expander.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.fold.stop(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Tells whether the expander is open, from the owner's state when given.
    fn open(&self) -> bool {
        self.props.open.unwrap_or(self.own_open)
    }

    // Opens or closes the body and turns the chevron, doing nothing when already there.
    fn go(&mut self, cx: &mut Cx<'_>) {
        let shown = self.open() && !self.props.disabled;
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        self.fold.go(cx, shown);
        let measure = measure_of(cx);
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(head) = &self.head {
            let turned = if shown { 180.0 } else { 0.0 };
            scene.animate(head.chevron, &[(Property::Rotation, turned)], motion::css(CHEVRON_MS));
        }
        let props = self.props.clone();
        self.dress(scene, props, measure);
    }

    // Draws the head's dimming, icon, title and the summary or wrapped description line.
    fn dress(&mut self, scene: &mut Scene, props: ExpanderProps, measure: f32) {
        let Some(head) = self.head.as_mut() else {
            return;
        };
        let disabled = props.disabled;
        scene.set_input(self.node, Input { disabled, ..Input::default() });
        scene.set_access(self.node, Access { hidden: disabled, ..Access::new(Role::Group, "") });
        scene.set(self.node, Property::Opacity, if disabled { 0.5 } else { 1.0 });
        scene.set_input(head.row, pressable(Focus::None, disabled));
        scene.set_input(head.button, pressable(Focus::Stop, disabled));
        let access = Access { expanded: Some(self.shown), ..Access::new(Role::Button, &props.title) };
        scene.set_access(head.button, access);
        if head.icon.is_none() || self.props.icon != props.icon {
            if let Some(old) = head.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, head.tile, props.icon, white(0.7));
            scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
            head.icon = Some(icon);
        }
        scene.set_content(head.title, Content::Text(label(&props.title, theme::sans(14.0, 500), white(1.0))));
        let wanted = expander_line(self.shown, props.summary.as_deref(), props.description.as_deref());
        match (wanted, head.line) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.add(head.column, plain_text()));
                let room = MEASURE * measure;
                let mut look = label(&text, theme::sans(12.5, 400), white(0.55));
                look.line_height = theme::LEADING_SNUG;
                if self.shown {
                    look.wrap = Some(room);
                } else {
                    look.trim = Trim::Ellipsis;
                }
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(look));
                scene.set_style(
                    node,
                    Style { margin, max: (Dim::Px(room), Dim::Auto), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
                );
                head.line = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                head.line = None;
            }
            (None, None) => {}
        }
        self.props = props;
    }
}

// Returns the width of one digit in body text, used to size line lengths.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", theme::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ Tests ------------
// The switch value with and without invert, the dimming rules, the choices a row offers, the number box's shown
// value and what leaving it saves, and the expander's line.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn row(id: &str) -> &'static Setting {
        let Some(found) = settings::setting(id) else {
            panic!("{id} is in the settings table");
        };
        found
    }

    fn dimmed(id: &str, values: &[(&str, &str)], mods_enabled: bool) -> bool {
        let values: HashMap<&str, &str> = values.iter().copied().collect();
        row_disabled(row(id), |key| values.get(key).copied(), mods_enabled)
    }

    #[test]
    fn a_switch_is_on_by_its_value_and_an_inverted_one_by_the_opposite() {
        let (plain, shown) = (row("startOnBoot"), row("hideNewsPanel"));
        assert!(setting_on(plain, "true") && !setting_on(plain, "false") && !setting_on(plain, ""));
        assert!(!setting_on(shown, "true") && setting_on(shown, "false") && setting_on(shown, ""));
        assert!(!setting_on(row("launchAction"), "true"));
        assert_eq!((toggle_value(false, true), toggle_value(false, false)), ("true", "false"));
        assert_eq!((toggle_value(true, true), toggle_value(true, false)), ("false", "true"));
    }

    #[test]
    fn a_row_dims_under_an_off_parent_its_own_rule_and_mods_being_off() {
        assert!(dimmed("startOnBootAction", &[("startOnBoot", "false")], true));
        assert!(dimmed("startOnBootAction", &[], true));
        assert!(!dimmed("startOnBootAction", &[("startOnBoot", "true")], true));
        assert!(dimmed("reopenAfterGameClose", &[("launchAction", "close")], true));
        assert!(!dimmed("reopenAfterGameClose", &[("launchAction", "tray")], true));
        assert!(dimmed("showNsfwMods", &[], false) && !dimmed("showNsfwMods", &[], true));
        assert!(!dimmed("startOnBoot", &[("startOnBoot", "false")], false));
        assert!(dimmed("overlayShotQuality", &[("overlayEnabled", "false")], true));
    }

    #[test]
    fn only_a_folding_row_hides_under_its_off_parent() {
        let folded = |id: &str, values: &[(&str, &str)]| {
            let values: HashMap<&str, &str> = values.iter().copied().collect();
            row_folded(row(id), |key| values.get(key).copied())
        };
        assert!(folded("startOnBootAction", &[("startOnBoot", "false")]));
        assert!(folded("startOnBootAction", &[]));
        assert!(!folded("startOnBootAction", &[("startOnBoot", "true")]));
        assert!(!folded("overlayShotQuality", &[("overlayEnabled", "false")]));
        assert!(!folded("startOnBoot", &[]));
    }

    #[test]
    fn a_value_the_list_does_not_hold_is_still_offered_with_its_unit() {
        let list = vec![("0".to_string(), "Unlimited".to_string()), ("5".to_string(), "5 MB/s".to_string())];
        assert_eq!(options_for(list.clone(), "5", Some("MB/s")), list);
        assert_eq!(options_for(list.clone(), "", Some("MB/s")), list);
        let kept = options_for(list.clone(), "7", Some("MB/s"));
        assert_eq!(kept.last(), Some(&("7".to_string(), "7 MB/s".to_string())));
        let plain = options_for(list, "x", None);
        assert_eq!(plain.last(), Some(&("x".to_string(), "x".to_string())));
        let Kind::Select { options, .. } = row("language").kind else {
            panic!("the language row is a dropdown");
        };
        let languages = choices(options);
        assert_eq!(languages.first().map(|(value, _)| value.as_str()), Some("system"));
        assert!(languages.iter().any(|(value, _)| value == "en"));
    }

    #[test]
    fn the_number_box_shows_only_real_numbers_other_than_zero() {
        assert_eq!(shown_number("85"), "85");
        assert_eq!(shown_number("0"), "");
        assert_eq!(shown_number(""), "");
        assert_eq!(shown_number("8.5"), "");
        assert_eq!(shown_number("abc"), "");
    }

    #[test]
    fn leaving_the_number_box_clamps_and_saves_only_a_change() {
        assert_eq!(committed("120", "85", 40, 100, ""), ("100".to_string(), Some("100".to_string())));
        assert_eq!(committed("7", "85", 40, 100, ""), ("40".to_string(), Some("40".to_string())));
        assert_eq!(committed("85", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "0", 40, 100, ""), (String::new(), None));
        assert_eq!(committed("", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("00", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("0", "0", 0, 10000, "0"), (String::new(), None));
        assert_eq!(committed("99999", "250", 0, 10000, "0"), ("10000".to_string(), Some("10000".to_string())));
        assert_eq!(committed("012", "250", 0, 10000, "0"), ("12".to_string(), Some("12".to_string())));
    }

    #[test]
    fn the_expander_shows_its_summary_shut_and_its_description_open() {
        assert_eq!(expander_line(false, Some("On"), Some("Long")), Some("On".to_string()));
        assert_eq!(expander_line(true, Some("On"), Some("Long")), Some("Long".to_string()));
        assert_eq!(expander_line(true, Some("On"), None), Some("On".to_string()));
        assert_eq!(expander_line(false, None, Some("Long")), None);
        assert_eq!(expander_line(false, Some(""), None), None);
    }

    #[test]
    fn rows_read_the_settings_mods_and_language_bits() {
        for bit in [Changed::SETTINGS, Changed::MODS, Changed::LANGUAGE] {
            assert!(SettingRow::reads().meets(bit));
        }
        assert!(!SettingRow::reads().meets(Changed::QUEUE));
        assert_eq!(number_frame().border.map(|line| line.color), Some(white(0.15)));
        let ring = number_ring().border.map_or(0.0, |line| line.color.a);
        assert!((0.15 + ring * (1.0 - 0.15) - 0.3).abs() < 1e-6);
        let look = number_look("0");
        assert_eq!((look.digits, look.max_len, look.placeholder.as_str()), (true, Some(DRAFT_DIGITS), "0"));
    }
}
