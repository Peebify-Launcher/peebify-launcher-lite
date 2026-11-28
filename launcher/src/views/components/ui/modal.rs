// ------------ Modals ------------
// The dialog shell (it dims the window, keeps the focus inside, closes on Escape or a press on the dim, grows from its
// opener), the confirm body, the dialog buttons every body shares, and the root showing the modal store's dialog.

use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, LayerId, Role, TrapId};
use peebify_ui::glass::GlassLook;
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Edges, Position, Style};
use peebify_ui::motion::{self, Timed};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::spring::{Driven, Motion, Spring};
use peebify_ui::text::LineHeight;
use peebify_ui::{focus, window, Color, Rect};

use super::{activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::components::dialogs::install_modal_body::{InstallModalBody, InstallProps};
use crate::views::data::games::GameId;
use crate::views::lib::i18n;
use crate::views::lib::icons::ALERT_TRIANGLE;
use crate::views::lib::motion::{EASE_IN, EASE_STANDARD, SPRING_FLOW, SPRING_POUR};
use crate::views::store::modal_store::{self, Confirm, Modal as StoreModal};
use crate::views::store::notifications_store::Run;
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, Recipe, BACKDROP, RADIUS_UI, Z_MODAL};

const ENTER: Timed = Timed { curve: EASE_STANDARD, ms: 180 };
const EXIT: Timed = Timed { curve: EASE_IN, ms: 140 };
const CONTENT_DELAY_MS: u64 = 80;
const RISE: (f32, f32) = (0.96, 10.0);
const SINK: (f32, f32) = (0.97, 8.0);
const GROW_LEAST: f32 = 0.15;
const GROW_MOST: f32 = 0.6;
const SIDE_ROOM: f32 = 24.0;
const TALLEST: f32 = 88.0;
const LONGEST_MS: u64 = 4000;
const WRAPS: f32 = 100_000.0;
const PRESS: f32 = 0.97;
const DIALOG_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ Growing Out Of The Opener ------------
// A dialog starts from the focused opener's centre, scaled by its width over the dialog's, kept between 0.15 and 0.6.
// With no opener it rises in place, and shrinking back lasts as long as the pour spring, at least the fade.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grow {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

// Returns where the dialog grows from and its starting scale, or nothing when it should rise in place.
pub fn grow_from(opener: Option<Rect>, window: (f32, f32), width: f32) -> Option<Grow> {
    let rect = opener.filter(|rect| rect.w > 0.0 && width > 0.0)?;
    let x = rect.x + rect.w / 2.0 - window.0 / 2.0;
    let y = rect.y + rect.h / 2.0 - window.1 / 2.0;
    Some(Grow { x, y, scale: (rect.w / width).clamp(GROW_LEAST, GROW_MOST) })
}

// Returns how many milliseconds the spring takes to settle over the distance, capped at four seconds.
fn settle_ms(spring: Spring, distance: f32) -> u64 {
    let start = peebify_ui::clock::now();
    let mut probe = Driven::new(0.0);
    probe.go(distance, Motion::Spring(spring), start);
    (0..=LONGEST_MS / 10)
        .map(|step| step * 10)
        .find(|ms| probe.settled(start + Duration::from_millis(*ms)))
        .unwrap_or(LONGEST_MS)
}

// Returns how long closing takes: the pour spring back to the opener, at least the fade.
fn exit_ms(from: Option<Grow>) -> u64 {
    let pour = from.map_or(0, |grow| settle_ms(SPRING_POUR, grow.x.abs().max(grow.y.abs())));
    pour.max(u64::from(EXIT.ms))
}

// Returns the dialog's glass look with the interface radius.
fn dialog_look() -> GlassLook {
    GlassLook { radius: Corners::all(RADIUS_UI), ..theme::glass(Recipe::Dialog) }
}

// ------------ Modal ------------
// The dialog sits in a modal layer: a dim over the window and a glass panel at most 88 % tall, scrolling past that.
// Closing plays the entry back, returns the focus to the opener and reports Gone once finished.

#[derive(Clone, Debug, PartialEq)]
pub struct ModalProps {
    pub width: f32,
    pub labelled_by: Option<NodeId>,
    pub description: Option<String>,
    pub dismiss_on_backdrop: bool,
    pub grow: bool,
}

impl Default for ModalProps {
    // Returns the default dialog: 430 wide, closing on a press on the dim and growing from its opener.
    fn default() -> ModalProps {
        ModalProps { width: 430.0, labelled_by: None, description: None, dismiss_on_backdrop: true, grow: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalOut {
    Close,
    Gone,
}

pub struct Modal {
    pub body: NodeId,
    layer: LayerId,
    backdrop: NodeId,
    panel: NodeId,
    trap: Option<TrapId>,
    from: Option<Grow>,
    leaving: Option<u32>,
    props: ModalProps,
}

impl Modal {
    // Opens the dialog layer with its dim and glass panel and starts the entry animation.
    pub fn open(cx: &mut Cx, props: ModalProps) -> Option<Modal> {
        let client = window::client(cx.ui, cx.window);
        let look = dialog_look();
        let scene = cx.scene()?;
        let opener = focus::focused(scene).and_then(|node| scene.bounds(node));
        let from =
            if props.grow && !motion::reduced() { grow_from(opener, (client.w, client.h), props.width) } else { None };
        let (layer, group) = layer::open_layer(scene, Z_MODAL, Dismiss { escape: true, ..Dismiss::default() });
        let whole = Edges::all(Dim::Px(0.0));
        let room = Edges { top: 0.0, right: SIDE_ROOM, bottom: 0.0, left: SIDE_ROOM };
        let middle = Align::Center;
        let frame = Style {
            position: Position::Absolute,
            inset: whole,
            align: middle,
            justify: middle,
            padding: room,
            ..Style::default()
        };
        scene.set_style(group, frame);
        let backdrop = scene.add(group, Content::Box(plate(BACKDROP, None, 0.0)));
        scene.set_style(backdrop, Style { position: Position::Absolute, inset: whole, ..Style::default() });
        scene.set_input(backdrop, Input { hit: Hit::Box, ..Input::default() });
        let panel = scene.add(group, Content::Glass(look));
        let inner = scene.add(panel, Content::Group);
        let scroll = scene.add(inner, Content::Scroll(DIALOG_SCROLL));
        let body = scene.add(scroll, Content::Group);
        scene.set_input(panel, Input { hit: Hit::Box, ..Input::default() });
        let shrinking = Style { direction: Direction::Column, shrink: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(inner, shrinking.clone());
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        scene.set_style(scroll, shrinking);
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let modal = Modal { body, layer, backdrop, panel, trap: None, from, leaving: None, props: props.clone() };
        modal.dress(scene, &props);
        modal.enter(scene);
        Some(modal)
    }

    // Takes new props and dresses the panel again when they changed.
    pub fn set(&mut self, cx: &mut Cx, props: ModalProps) {
        if props == self.props {
            return;
        }
        let look = dialog_look();
        if let Some(scene) = cx.scene() {
            scene.set_content(self.panel, Content::Glass(look));
            self.dress(scene, &props);
        }
        self.props = props;
    }

    // Keeps Tab inside the dialog and focuses the given control, keeping focus rings when keys were used.
    pub fn trap(&mut self, cx: &mut Cx, first: Option<NodeId>) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let unpointed = focus::keyboard_driven(scene) || !focus::pointer_used(scene);
        let keyboard = focus::focused(scene).map_or(unpointed, |node| scene.state(node).keyboard);
        if self.trap.is_none() && self.leaving.is_none() {
            self.trap = Some(focus::trap(scene, self.panel));
        }
        if let Some(node) = first {
            focus::focus(scene, Some(node), keyboard);
        }
    }

    // Tells whether the dialog is closing.
    pub fn leaving(&self) -> bool {
        self.leaving.is_some()
    }

    // Plays the dialog's exit and starts the timer that reports it gone, once only.
    pub fn close(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            layer::set_dismiss(scene, self.layer, Dismiss::default());
            scene.animate(self.backdrop, &[(Property::Opacity, 0.0)], EXIT);
            scene.animate(self.panel, &[(Property::Glass, 0.0)], EXIT);
            scene.animate(self.body, &[(Property::Opacity, 0.0)], EXIT);
            match self.from {
                Some(grow) => {
                    let to = [(Property::OffsetX, grow.x), (Property::OffsetY, grow.y), (Property::Scale, grow.scale)];
                    scene.animate(self.panel, &to, SPRING_POUR);
                }
                None => scene.animate(self.panel, &[(Property::Scale, SINK.0), (Property::OffsetY, SINK.1)], EXIT),
            }
        }
        self.leaving = Some(cx.timer(Duration::from_millis(exit_ms(self.from))));
    }

    // Returns Close on Escape or a press on the dim, and Gone once the exit has finished.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ModalOut> {
        match event {
            Event::Timer(id) if self.leaving == Some(*id) => {
                if let Some(scene) = cx.scene() {
                    layer::close_layer(scene, self.layer);
                }
                Some(ModalOut::Gone)
            }
            _ if self.leaving.is_some() => None,
            Event::Dismiss(layer) if *layer == self.layer => Some(ModalOut::Close),
            Event::Press { node, on: true } if *node == self.backdrop && self.props.dismiss_on_backdrop => {
                Some(ModalOut::Close)
            }
            _ => None,
        }
    }

    // Releases the focus trap and closes the layer at once, with no exit animation.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            layer::close_layer(scene, self.layer);
        }
    }

    // Sets the panel's width, height cap and its dialog role and labels.
    fn dress(&self, scene: &mut Scene, props: &ModalProps) {
        let style = Style {
            direction: Direction::Column,
            size: (Dim::Px(props.width), Dim::Auto),
            max: (Dim::Pct(100.0), Dim::Pct(TALLEST)),
            padding: Edges::all(1.0),
            shrink: 1.0,
            ..flow()
        };
        scene.set_style(self.panel, style);
        let access = Access {
            modal: true,
            labelled_by: props.labelled_by,
            description: props.description.clone(),
            ..Access::new(Role::Dialog, "")
        };
        scene.set_access(self.panel, access);
    }

    // Starts the entry: fading in the glass, dim and contents while the panel grows or rises.
    fn enter(&self, scene: &mut Scene) {
        scene.set(self.panel, Property::Glass, 0.0);
        scene.animate(self.panel, &[(Property::Glass, 1.0)], ENTER);
        scene.set(self.backdrop, Property::Opacity, 0.0);
        scene.animate(self.backdrop, &[(Property::Opacity, 1.0)], ENTER);
        scene.set(self.body, Property::Opacity, 0.0);
        let shown = [(Property::Opacity, 1.0)];
        match self.from {
            Some(grow) => {
                scene.set(self.panel, Property::OffsetX, grow.x);
                scene.set(self.panel, Property::OffsetY, grow.y);
                scene.set(self.panel, Property::Scale, grow.scale);
                let home = [(Property::OffsetX, 0.0), (Property::OffsetY, 0.0), (Property::Scale, 1.0)];
                scene.animate(self.panel, &home, SPRING_FLOW);
                scene.animate_after(self.body, &shown, ENTER, Duration::from_millis(CONTENT_DELAY_MS));
            }
            None => {
                scene.set(self.panel, Property::Scale, RISE.0);
                scene.set(self.panel, Property::OffsetY, RISE.1);
                scene.animate(self.panel, &[(Property::Scale, 1.0), (Property::OffsetY, 0.0)], ENTER);
                scene.animate(self.body, &shown, ENTER);
            }
        }
    }
}

// ------------ Dialog Buttons ------------
// The buttons at the bottom of every dialog: the quiet secondary (Cancel), the white primary and the red danger
// one, all pressing in a little and fading to 40 % while off.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    Primary,
    #[default]
    Secondary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DialogButtonProps {
    pub label: String,
    pub tone: Tone,
    pub icon: Option<Icon>,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ToneLook {
    fill: Color,
    hover: Color,
    ink: Ink,
    weight: u16,
    pad_x: f32,
}

// Returns the fill, hover, ink, weight and padding of a dialog button tone.
fn tone_look(tone: Tone) -> ToneLook {
    match tone {
        Tone::Secondary => ToneLook {
            fill: white(0.0),
            hover: white(0.08),
            ink: Ink { rest: white(0.7), hover: white(1.0) },
            weight: 500,
            pad_x: 16.0,
        },
        Tone::Primary => {
            ToneLook { fill: white(1.0), hover: white(0.9), ink: Ink::fixed(black(1.0)), weight: 600, pad_x: 18.0 }
        }
    }
}

pub struct DialogButton {
    pub node: NodeId,
    icon: Option<NodeId>,
    label: NodeId,
    props: DialogButtonProps,
    hovered: bool,
}

impl DialogButton {
    // Plants a dialog button with the given props.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: DialogButtonProps) -> DialogButton {
        let Some(scene) = cx.scene() else {
            return DialogButton { node: parent, icon: None, label: parent, props, hovered: false };
        };
        let node = scene.add(parent, plain_box());
        let label = scene.add(node, plain_text());
        let mut button = DialogButton { node, icon: None, label, props: DialogButtonProps::default(), hovered: false };
        button.dress(scene, props);
        button
    }

    // Dresses the button again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: DialogButtonProps) {
        if props == self.props {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Follows hover on the button and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        (!self.props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the button's box, input, states and icon for its tone, faded to 40 % while off.
    fn dress(&mut self, scene: &mut Scene, props: DialogButtonProps) {
        let look = tone_look(props.tone);
        let rest = plate(look.fill, None, RADIUS_UI);
        let hover = plate(look.hover, None, RADIUS_UI);
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            justify: Align::Center,
            gap: (8.0, 0.0),
            padding: Edges { top: 8.0, right: look.pad_x, bottom: 8.0, left: look.pad_x },
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let input = pressable(Focus::Stop, props.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: props.disabled, ..input });
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        scene.set_access(self.node, Access::new(Role::Button, &props.label));
        scene.set(self.node, Property::Opacity, if props.disabled { 0.4 } else { 1.0 });
        if props.icon != self.props.icon || props.tone != self.props.tone {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = props.icon.map(|icon| {
                let node = plant_icon(scene, self.node, icon, look.ink.drawn(true));
                scene.reorder(node, 0);
                node
            });
        }
        self.props = props;
        self.shade(scene);
    }

    // Draws the label and icon ink for the hover state.
    fn shade(&self, scene: &mut Scene) {
        let look = tone_look(self.props.tone);
        let text = label(&self.props.label, theme::sans(13.0, look.weight), look.ink.drawn(self.hovered));
        scene.set_content(self.label, Content::Text(text));
        ink_to(scene, self.label, look.ink, self.hovered);
        if let Some(icon) = self.icon {
            ink_to(scene, icon, look.ink, self.hovered);
        }
    }
}

// ------------ Confirm Body ------------
// A question with a title, a message and Cancel beside the confirm button; with no cancel label it is a notice.
// The confirm button takes the focus, except on a dangerous question, where Cancel does.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfirmProps {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<Option<String>>,
    pub danger: bool,
}

impl ConfirmProps {
    // Tells whether the question is a notice, with no cancel button at all.
    fn notice(&self) -> bool {
        self.cancel_label == Some(None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmOut {
    Confirmed,
    Close,
}

pub struct ConfirmBody {
    pub node: NodeId,
    pub title: NodeId,
    head: NodeId,
    warning: Option<NodeId>,
    message: NodeId,
    buttons: NodeId,
    cancel: Option<DialogButton>,
    confirm: Option<DialogButton>,
    props: ConfirmProps,
}

// Returns the Cancel button props, or nothing for a notice.
fn cancel_props(props: &ConfirmProps) -> Option<DialogButtonProps> {
    let label = match &props.cancel_label {
        Some(None) => return None,
        Some(Some(label)) => label.clone(),
        None => i18n::t("common.cancel"),
    };
    Some(DialogButtonProps { label, tone: Tone::Secondary, icon: None, disabled: false })
}

// Returns the primary confirm button props, labelled Confirm unless another label is given.
fn confirm_props(props: &ConfirmProps) -> DialogButtonProps {
    let label = props.confirm_label.clone().unwrap_or_else(|| i18n::t("common.confirm"));
    DialogButtonProps { label, tone: Tone::Primary, icon: None, disabled: false }
}

impl ConfirmBody {
    // Plants the confirm body with its heading, message and button row.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ConfirmProps) -> ConfirmBody {
        let Some(scene) = cx.scene() else {
            let gone = |node| ConfirmBody {
                node,
                title: node,
                head: node,
                warning: None,
                message: node,
                buttons: node,
                cancel: None,
                confirm: None,
                props: ConfirmProps::default(),
            };
            return gone(parent);
        };
        let node = scene.add(parent, Content::Group);
        let head = scene.add(node, Content::Group);
        let title = scene.add(head, plain_text());
        let message = scene.add(node, plain_text());
        let buttons = scene.add(node, Content::Group);
        let none = Edges::all(Dim::Px(0.0));
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(22.0), ..flow() });
        let under = |gap: f32| Edges { bottom: Dim::Px(gap), ..none };
        let row =
            Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), margin: under(8.0), ..flow() };
        scene.set_style(head, row);
        scene.set_style(title, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_style(message, Style { margin: under(20.0), ..flow() });
        let end = Style { direction: Direction::Row, justify: Align::End, gap: (10.0, 0.0), ..flow() };
        scene.set_style(buttons, end);
        let mut body = ConfirmBody {
            node,
            title,
            head,
            warning: None,
            message,
            buttons,
            cancel: None,
            confirm: None,
            props: ConfirmProps::default(),
        };
        body.dress(cx, props);
        body
    }

    // Returns the confirm button to focus first, or nothing on a dangerous question so Cancel takes it.
    pub fn first(&self) -> Option<NodeId> {
        let wanted = !self.props.danger || self.props.notice();
        self.confirm.as_ref().filter(|_| wanted).map(|button| button.node)
    }

    // Returns what closing the dialog means: confirmed for a notice, else closed.
    pub fn dismissed(&self) -> ConfirmOut {
        if self.props.notice() {
            ConfirmOut::Confirmed
        } else {
            ConfirmOut::Close
        }
    }

    // Dresses the body again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: ConfirmProps) {
        if props != self.props {
            self.dress(cx, props);
        }
    }

    // Returns Close for Cancel and Confirmed for the confirm button.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ConfirmOut> {
        if self.cancel.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return Some(ConfirmOut::Close);
        }
        self.confirm.as_mut().and_then(|button| button.event(cx, event)).map(|_| ConfirmOut::Confirmed)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the title, message and warning sign and adds or drops the Cancel and confirm buttons.
    fn dress(&mut self, cx: &mut Cx, props: ConfirmProps) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut title = label(&props.title, theme::display(16.0, 600), white(1.0));
        title.wrap = Some(WRAPS);
        scene.set_content(self.title, Content::Text(title));
        scene.set_access(self.title, Access::new(Role::Heading(2), &props.title));
        let mut message = label(&props.message, theme::sans(13.0, 400), white(0.65));
        (message.wrap, message.line_height) = (Some(WRAPS), LineHeight::Times(1.55));
        scene.set_content(self.message, Content::Text(message));
        match (props.danger, self.warning) {
            (true, None) => {
                let sign = Icon { shape: ALERT_TRIANGLE, size: 18.0, spin: false };
                let node = plant_icon(scene, self.head, sign, white(0.7));
                scene.reorder(node, 0);
                self.warning = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.warning = None;
            }
            _ => {}
        }
        match (cancel_props(&props), self.cancel.as_mut()) {
            (Some(wanted), Some(button)) => button.set(cx, wanted),
            (Some(wanted), None) => {
                let button = DialogButton::plant(cx, self.buttons, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.cancel = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.cancel.take() {
                    button.remove(cx);
                }
            }
        }
        match self.confirm.as_mut() {
            Some(button) => button.set(cx, confirm_props(&props)),
            None => self.confirm = Some(DialogButton::plant(cx, self.buttons, confirm_props(&props))),
        }
        self.props = props;
    }
}

// ------------ Modal Root ------------
// The one dialog slot showing what the modal store holds; the same dialog for the same thing stays and redraws.
// Anything else closes it and opens the new one, and a closing dialog keeps its body drawn until gone.

enum Shown {
    Confirm { body: ConfirmBody, run: Run },
    Install(InstallModalBody),
}

impl Shown {
    // Removes the shown dialog's body from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Shown::Confirm { body, .. } => body.remove(cx),
            Shown::Install(body) => body.remove(cx),
        }
    }
}

const CONFIRM_WIDTH: f32 = 420.0;
const INSTALL_WIDTH: f32 = 780.0;

// Returns the store changes the dialog root redraws for.
pub fn reads() -> Changed {
    Changed::MODAL | Changed::LANGUAGE | Changed::CUSTOMIZATION | Changed::GAMES | Changed::SETTINGS | Changed::NOW
}

// Tells whether the wanted dialog is the one already shown, for the same thing.
fn same(wanted: &StoreModal, shown: &Shown) -> bool {
    match (wanted, shown) {
        (StoreModal::Confirm(confirm), Shown::Confirm { run, .. }) => Rc::ptr_eq(&confirm.on_confirm, run),
        (StoreModal::Install(id), Shown::Install(body)) => body.game() == *id,
        _ => false,
    }
}

// Returns the dialog frame for a store dialog: its width, dim behaviour, growth and description.
fn frame_of(wanted: &StoreModal) -> ModalProps {
    let width = match wanted {
        StoreModal::Install(_) => INSTALL_WIDTH,
        StoreModal::Confirm(_) => CONFIRM_WIDTH,
    };
    let dismiss_on_backdrop = true;
    let grow = !matches!(wanted, StoreModal::Install(_));
    let description = match wanted {
        StoreModal::Confirm(confirm) => Some(confirm.message.clone()),
        _ => None,
    };
    ModalProps { width, labelled_by: None, description, dismiss_on_backdrop, grow }
}

// Returns the confirm body props for a store confirm.
fn confirm_of(confirm: &Confirm) -> ConfirmProps {
    ConfirmProps {
        title: confirm.title.clone(),
        message: confirm.message.clone(),
        confirm_label: confirm.confirm_label.clone(),
        cancel_label: confirm.cancel_label.clone(),
        danger: confirm.danger,
    }
}

#[derive(Default)]
pub struct ModalRoot {
    open: Option<(Modal, Shown)>,
    leaving: Vec<(Modal, Shown)>,
}

impl ModalRoot {
    // Keeps and redraws the shown dialog when it is the wanted one, else closes it and opens the new one.
    pub fn update(&mut self, cx: &mut Cx) {
        let wanted = cx.stores.modal.modal.clone();
        let kept = match (&wanted, &self.open) {
            (Some(wanted), Some((_, shown))) => same(wanted, shown),
            (None, None) => true,
            _ => false,
        };
        if kept {
            self.refresh(cx, wanted);
            return;
        }
        self.dismiss(cx);
        if let Some(wanted) = wanted {
            self.show(cx, wanted);
        }
    }

    // Handles the open dialog, running a confirmed action and closing it, and tells whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(at) = self.leaving.iter_mut().position(|(modal, _)| modal.event(cx, event) == Some(ModalOut::Gone))
        {
            let (_, shown) = self.leaving.remove(at);
            shown.remove(cx);
            return true;
        }
        let Some((modal, shown)) = self.open.as_mut() else {
            return false;
        };
        let closing = modal.event(cx, event) == Some(ModalOut::Close);
        let closed = match shown {
            Shown::Confirm { body, run } => {
                let out = if closing { Some(body.dismissed()) } else { body.event(cx, event) };
                if out == Some(ConfirmOut::Confirmed) {
                    let run = run.clone();
                    cx.after(Duration::ZERO, move |cx, screens| run(cx, screens));
                }
                out.is_some()
            }
            Shown::Install(body) => closing || body.event(cx, event).is_some(),
        };
        if closed {
            modal_store::close(cx.stores);
            self.dismiss(cx);
        }
        closed
    }

    // Returns the open install dialog's body when it is for this game.
    pub fn install(&mut self, id: GameId) -> Option<&mut InstallModalBody> {
        match self.open.as_mut()? {
            (_, Shown::Install(body)) if body.game() == id => Some(body),
            _ => None,
        }
    }

    // Draws the shown install dialog's body again from the store's current props.
    fn refresh(&mut self, cx: &mut Cx, wanted: Option<StoreModal>) {
        let (Some((_, shown)), Some(wanted)) = (self.open.as_mut(), wanted) else {
            return;
        };
        if let (Shown::Install(body), StoreModal::Install(id)) = (shown, wanted) {
            body.set(cx, InstallProps { id });
        }
    }

    // Opens a dialog for the store's wanted modal, plants its body and traps the focus.
    fn show(&mut self, cx: &mut Cx, wanted: StoreModal) {
        let props = frame_of(&wanted);
        let Some(mut modal) = Modal::open(cx, props.clone()) else {
            return;
        };
        let (title, first, shown) = match wanted {
            StoreModal::Confirm(confirm) => {
                let body = ConfirmBody::plant(cx, modal.body, confirm_of(&confirm));
                (body.title, body.first(), Shown::Confirm { body, run: confirm.on_confirm.clone() })
            }
            StoreModal::Install(id) => {
                let body = InstallModalBody::plant(cx, modal.body, InstallProps { id });
                (body.title, None, Shown::Install(body))
            }
        };
        modal.set(cx, ModalProps { labelled_by: Some(title), ..props });
        modal.trap(cx, first);
        self.open = Some((modal, shown));
    }

    // Starts closing the open dialog and keeps it drawn until it has gone.
    fn dismiss(&mut self, cx: &mut Cx) {
        if let Some((mut modal, shown)) = self.open.take() {
            modal.close(cx);
            self.leaving.push((modal, shown));
        }
    }
}

// ------------ Tests ------------
// Where a dialog grows from and how long it takes to shrink back, the dialog button tones, and the confirm body's
// labels, focus and what closing it means; the size and manners of each dialog the root shows.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_grows_from_its_openers_centre_at_a_kept_scale() {
        let opener = Rect { x: 100.0, y: 50.0, w: 120.0, h: 40.0 };
        let grow = grow_from(Some(opener), (1000.0, 700.0), 420.0);
        assert_eq!(grow, Some(Grow { x: -340.0, y: -280.0, scale: 120.0 / 420.0 }));
        let tiny = Rect { w: 10.0, ..opener };
        assert_eq!(grow_from(Some(tiny), (1000.0, 700.0), 420.0).map(|grow| grow.scale), Some(0.15));
        let wide = Rect { w: 400.0, ..opener };
        assert_eq!(grow_from(Some(wide), (1000.0, 700.0), 420.0).map(|grow| grow.scale), Some(0.6));
        assert_eq!(grow_from(Some(Rect { w: 0.0, ..opener }), (1000.0, 700.0), 420.0), None);
        assert_eq!(grow_from(None, (1000.0, 700.0), 420.0), None);
    }

    #[test]
    fn shrinking_back_waits_for_the_pour_spring_and_at_least_the_fade() {
        assert_eq!(exit_ms(None), 140);
        let far = exit_ms(Some(Grow { x: -340.0, y: -280.0, scale: 0.3 }));
        if motion::reduced() {
            assert_eq!(far, 140);
        } else {
            assert!(far > 300 && far < LONGEST_MS, "{far}");
        }
    }

    #[test]
    fn the_dialog_buttons_follow_the_modal_button_styles() {
        let secondary = tone_look(Tone::Secondary);
        assert_eq!(
            (secondary.fill, secondary.hover, secondary.ink.rest, secondary.pad_x),
            (white(0.0), white(0.08), white(0.7), 16.0)
        );
        let primary = tone_look(Tone::Primary);
        assert_eq!(
            (primary.fill, primary.hover, primary.ink, primary.weight),
            (white(1.0), white(0.9), Ink::fixed(black(1.0)), 600)
        );
        assert_eq!(Tone::default(), Tone::Secondary);
        assert_eq!(dialog_look().blur, 20.0);
        assert_eq!(dialog_look().radius, Corners::all(9.0));
    }

    #[test]
    fn a_confirm_without_a_cancel_label_is_a_notice_and_labels_fall_back_to_common() {
        let props =
            ConfirmProps { title: "Remove?".into(), message: "Gone for good.".into(), ..ConfirmProps::default() };
        assert_eq!(cancel_props(&props).map(|button| button.label), Some(i18n::t("common.cancel")));
        assert_eq!(confirm_props(&props).label, i18n::t("common.confirm"));
        assert_eq!(confirm_props(&props).tone, Tone::Primary);
        let danger = ConfirmProps { danger: true, confirm_label: Some("Delete".into()), ..props.clone() };
        assert_eq!((confirm_props(&danger).tone, confirm_props(&danger).label.as_str()), (Tone::Primary, "Delete"));
        let notice = ConfirmProps { cancel_label: Some(None), ..props.clone() };
        assert!(notice.notice() && cancel_props(&notice).is_none());
        let named = ConfirmProps { cancel_label: Some(Some("Keep".into())), ..props };
        assert_eq!(cancel_props(&named).map(|button| button.label), Some("Keep".to_string()));
        assert!(!named.notice());
    }

    #[test]
    fn each_dialog_has_its_width_and_only_install_rises() {
        let frame = |wanted: StoreModal| {
            let props = frame_of(&wanted);
            (props.width, props.grow, props.dismiss_on_backdrop)
        };
        assert_eq!(frame(StoreModal::Install(GameId::Wuwa)), (780.0, false, true));
        assert!(reads().meets(Changed::MODAL) && reads().meets(Changed::NOW));
    }
}
