// ------------ Rail Button ------------
// A 40 px button with its tooltip to the right: white/60 at rest, white on hover and while active, a faint plate under
// it, pressing in a little; a count badge or an update dot in its corner.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;

use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, label, lit, plain_box, plate, Ink};
use crate::views::lib::i18n::t;
use crate::views::lib::reorder::KEY_HINT;
use crate::views::theme::{self, accent_grad, white, ON_ACCENT, RADIUS_UI};
use super::{BUTTON, DOT_RING, PRESS};

pub(super) struct RailButton {
    pub(super) hint: Hint,
    pub(super) node: NodeId,
    plate: NodeId,
    pub(super) mark: NodeId,
    badge: Option<(NodeId, NodeId)>,
    dot: Option<NodeId>,
    pub(super) active: bool,
    hovered: bool,
    game: bool,
    look: Option<ButtonLook>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ButtonLook {
    pub(super) label: String,
    pub(super) spoken: String,
    pub(super) active: bool,
    pub(super) badge: usize,
    pub(super) dot: bool,
    pub(super) described: bool,
}

impl RailButton {
    // Adds a rail button with its right-side tooltip, letting the caller plant its icon.
    pub(super) fn plant(
        cx: &mut Cx,
        parent: NodeId,
        game: bool,
        mark: impl FnOnce(&mut Scene, NodeId) -> NodeId,
    ) -> RailButton {
        let hint = Hint::plant(cx, parent, HintProps { tip: None, placement: Placement::Right, wrap: None });
        let (node, active_plate, mark) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(hint.node, plain_box());
                let style = Style {
                    size: (Dim::Px(BUTTON), Dim::Px(BUTTON)),
                    align: Align::Center,
                    justify: Align::Center,
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(node, style);
                let input = Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Pointer, drag: game, ..Default::default() };
                scene.set_input(node, input);
                let active_plate = scene.add(node, Content::Box(plate(white(0.08), None, RADIUS_UI)));
                scene.set_style(
                    active_plate,
                    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
                );
                scene.set_input(active_plate, Input { hit: Hit::None, ..Input::default() });
                scene.set(active_plate, Property::Opacity, 0.0);
                let mark = mark(scene, node);
                (node, active_plate, mark)
            }
            None => (hint.node, hint.node, hint.node),
        };
        let mut button = RailButton {
            hint,
            node,
            plate: active_plate,
            mark,
            badge: None,
            dot: None,
            active: false,
            hovered: false,
            game,
            look: None,
        };
        button.hint.focus_with(node);
        button
    }

    // Updates the button's tooltip, active plate, spoken name, badge and dot, skipping when unchanged.
    pub(super) fn dress(&mut self, cx: &mut Cx, look: &ButtonLook) {
        if self.look.as_ref() == Some(look) {
            return;
        }
        let first = self.look.is_none();
        let switched = first || self.active != look.active;
        self.look = Some(look.clone());
        self.hint.set(cx, HintProps { tip: Some(look.label.clone()), placement: Placement::Right, wrap: None });
        self.active = look.active;
        let Some(scene) = cx.scene() else {
            return;
        };
        let rest = plate(white(0.0), None, RADIUS_UI);
        let hover = plate(if look.active { white(0.0) } else { white(0.06) }, None, RADIUS_UI);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        let shown = if look.active { 1.0 } else { 0.0 };
        if first {
            scene.set(self.plate, Property::Opacity, shown);
        } else if switched {
            scene.animate(self.plate, &[(Property::Opacity, shown)], motion_css());
        }
        let access = Access {
            current: look.active,
            description: look.described.then(|| t(KEY_HINT)),
            ..Access::new(Role::Button, &look.spoken)
        };
        scene.set_access(self.node, access);
        match (look.badge, self.badge) {
            (0, Some((badge, _))) => {
                scene.remove(badge);
                self.badge = None;
            }
            (0, None) => {}
            (count, kept) => {
                let (badge, text) = kept.unwrap_or_else(|| plant_badge(scene, self.node));
                scene.set_content(text, Content::Text(label(&count.to_string(), theme::sans(9.0, 500), ON_ACCENT)));
                self.badge = Some((badge, text));
            }
        }
        match (look.dot, self.dot) {
            (true, None) => self.dot = Some(plant_dot(scene, self.node)),
            (false, Some(dot)) => {
                scene.remove(dot);
                self.dot = None;
            }
            _ => {}
        }
        self.shade(scene);
    }

    // Brightens a page button's icon on hover or while active, leaving game icons alone.
    fn shade(&self, scene: &mut Scene) {
        if self.game {
            return;
        }
        let ink = if self.active { Ink::fixed(white(1.0)) } else { Ink { rest: white(0.6), hover: white(1.0) } };
        scene.animate(self.mark, &[(Property::Opacity, ink.opacity(self.hovered))], motion_css());
    }

    // Tracks hover and reports when the button was pressed.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        self.hint.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        activated(cx, self.node, event).then_some(())
    }

    // Removes the chip together with its tooltip.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

// Returns the hover-length motion the grip fades with.
fn motion_css() -> Motion {
    crate::views::lib::motion::css(crate::views::lib::motion::HOVER_MS)
}

// Adds the accent count badge in a button's top right corner.
fn plant_badge(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let badge = scene
        .add(parent, Content::Box(BoxLook { fill: accent_grad(), radius: Corners::all(7.5), ..BoxLook::default() }));
    let inset = Edges { top: Dim::Px(-2.0), right: Dim::Px(-2.0), bottom: Dim::Auto, left: Dim::Auto };
    let style = Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Auto, Dim::Px(15.0)),
        min: (Dim::Px(15.0), Dim::Auto),
        padding: Edges { top: 0.0, right: 3.0, bottom: 0.0, left: 3.0 },
        align: Align::Center,
        justify: Align::Center,
        ..Style::default()
    };
    scene.set_style(badge, style);
    let text = scene.add(badge, Content::Text(label("", theme::sans(9.0, 500), ON_ACCENT)));
    (badge, text)
}

// Adds the ringed update dot in a button's top right corner.
fn plant_dot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let ring = scene.add(parent, Content::Box(plate(DOT_RING, None, 6.5)));
    let inset = Edges { top: Dim::Px(-1.0), right: Dim::Px(-1.0), bottom: Dim::Auto, left: Dim::Auto };
    let style = Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Px(13.0), Dim::Px(13.0)),
        align: Align::Center,
        justify: Align::Center,
        ..Style::default()
    };
    scene.set_style(ring, style);
    let dot = scene.add(ring, Content::Box(plate(white(1.0), None, 4.5)));
    scene.set_style(dot, Style { size: (Dim::Px(9.0), Dim::Px(9.0)), ..flow() });
    ring
}
