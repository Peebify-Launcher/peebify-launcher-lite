// ------------ Dragging Between Mod Lists ------------
// A press on a draggable row becomes a drag once the pointer moves 6 px; a chip with the mod's picture and name follows
// the pointer, and a release over the other list drops the mod there. Escape or a lost pointer calls it off.

use peebify_ui::event::{Cursor, Event, Hit, Input, LayerId, Phase};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Content, Dim, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::{Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::mods_hub_row::{filled, inert, Thumb};
use crate::views::app::Cx;
use crate::views::components::ui::popover_menu::menu_panel;
use crate::views::components::ui::{flow, label, pad, plain_text, plate};
use crate::views::lib::ipc_mods::ModEntry;
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::theme::{self, white, SHADOW_2XL, Z_BANNER};

const DRAG_THRESHOLD: f32 = 6.0;
const GHOST_OFFSET: f32 = 14.0;
const ROOM_GHOST: Color = Color { r: 8, g: 8, b: 11, a: 0.86 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Profile,
    Installed,
}

struct Press {
    mod_id: String,
    from: ListKind,
    at: (f32, f32),
    started: bool,
}

struct Ghost {
    layer: Option<LayerId>,
    chip: NodeId,
    thumb: Thumb,
}

#[derive(Default)]
pub struct ModDrag {
    press: Option<Press>,
    over: bool,
    ghost: Option<Ghost>,
    room: Option<NodeId>,
}

// Tells whether a point lies inside a list's rectangle, false when there is none.
pub fn inside(rect: Option<Rect>, (x, y): (f32, f32)) -> bool {
    rect.is_some_and(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
}

// Tells whether the pointer has moved at least 6 px from the press.
pub fn past_threshold(from: (f32, f32), to: (f32, f32)) -> bool {
    (to.0 - from.0).hypot(to.1 - from.1) >= DRAG_THRESHOLD
}

// Returns the list a drag from the given list drops into.
pub fn other(from: ListKind) -> ListKind {
    match from {
        ListKind::Profile => ListKind::Installed,
        ListKind::Installed => ListKind::Profile,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOut {
    Moved,
    Dropped { from: ListKind },
    Ended,
}

impl ModDrag {
    // Returns a drag that plants its chip in the room the drawer lends.
    pub fn in_room(room: NodeId) -> ModDrag {
        ModDrag { room: Some(room), ..ModDrag::default() }
    }

    // Returns the mod being dragged and its list, once the press has become a drag.
    pub fn dragging(&self) -> Option<(&str, ListKind)> {
        self.press.as_ref().filter(|press| press.started).map(|press| (press.mod_id.as_str(), press.from))
    }

    // Returns the mod pressed, whether or not it has become a drag yet.
    pub fn pressed(&self) -> Option<&str> {
        self.press.as_ref().map(|press| press.mod_id.as_str())
    }

    // Tells whether the dragged chip is over the other list.
    pub fn over(&self) -> bool {
        self.over
    }

    // Records a press on a row, which becomes a drag once the pointer moves far enough.
    pub fn start(&mut self, mod_id: &str, from: ListKind, at: (f32, f32)) {
        self.press = Some(Press { mod_id: mod_id.to_string(), from, at, started: false });
        self.over = false;
    }

    // Moves the chip with the pointer and reports a move, a drop on the other list or a drag called off.
    pub fn event(
        &mut self,
        cx: &mut Cx,
        event: &Event,
        (profile, installed): (Option<Rect>, Option<Rect>),
        entry: Option<&ModEntry>,
    ) -> Option<DragOut> {
        let target = |kind: ListKind| if kind == ListKind::Profile { profile } else { installed };
        match event {
            Event::Key(key) if key.vk == VK_ESCAPE && key.down && self.press.is_some() => {
                let was = self.dragging().is_some();
                self.end(cx);
                was.then_some(DragOut::Ended)
            }
            Event::Drag { phase: Phase::Move, x, y, .. } => {
                let press = self.press.as_mut()?;
                if !press.started && !past_threshold(press.at, (*x, *y)) {
                    return None;
                }
                let first = !std::mem::replace(&mut press.started, true);
                let from = press.from;
                if first {
                    self.ghost = entry.and_then(|entry| open_ghost(cx, entry, self.room));
                }
                if let Some(ghost) = &self.ghost {
                    place_ghost(cx, ghost.chip, (*x, *y));
                }
                let over = inside(target(other(from)), (*x, *y));
                let changed = first || over != self.over;
                self.over = over;
                changed.then_some(DragOut::Moved)
            }
            Event::Drag { phase: Phase::End, x, y, .. } => {
                let press = self.press.as_ref()?;
                let dropped = press.started && inside(target(other(press.from)), (*x, *y));
                let out = dropped.then_some(DragOut::Dropped { from: press.from });
                let was = press.started;
                self.end(cx);
                out.or(was.then_some(DragOut::Ended))
            }
            Event::Drag { phase: Phase::Cancel, .. } if self.press.is_some() => {
                let was = self.dragging().is_some();
                self.end(cx);
                was.then_some(DragOut::Ended)
            }
            _ => None,
        }
    }

    // Passes an event to the chip's thumbnail, telling whether it took it.
    pub fn ghost_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.ghost.as_mut().is_some_and(|ghost| ghost.thumb.event(cx, event))
    }

    // Refreshes the chip's thumbnail from the mod's latest entry.
    pub fn refresh(&mut self, cx: &mut Cx, entry: Option<&ModEntry>) {
        if let (Some(ghost), Some(entry)) = (self.ghost.as_mut(), entry) {
            ghost.thumb.set(cx, entry.thumbnail_url.as_deref(), false);
        }
    }

    // Ends the press or drag and removes the chip.
    pub fn end(&mut self, cx: &mut Cx) {
        self.press = None;
        self.over = false;
        let (Some(ghost), Some(scene)) = (self.ghost.take(), cx.scene()) else {
            return;
        };
        match ghost.layer {
            Some(layer) => layer::close_layer(scene, layer),
            None => scene.remove(ghost.chip),
        }
    }
}

// ------------ The Ghost ------------
// On a page it is a glass chip in its own layer; in the drawer it is the darker compact chip, planted in the
// full-window room the drawer lends, with a smaller thumbnail.

// Returns the chip's look, glass on a page and a darker box in the drawer.
fn chip_look(compact: bool) -> Content {
    if !compact {
        return Content::Glass(menu_panel());
    }
    let mut look = plate(ROOM_GHOST, Some((white(0.15), false)), 10.0);
    look.shadows = vec![SHADOW_2XL];
    Content::Box(look)
}

// Plants the chip with the mod's picture and name, in its own layer or the drawer's room.
fn open_ghost(cx: &mut Cx, entry: &ModEntry, room: Option<NodeId>) -> Option<Ghost> {
    let look = chip_look(room.is_some());
    let (layer, chip, name) = {
        let scene = cx.scene()?;
        let (layer, group) = match room {
            Some(room) => (None, room),
            None => {
                let (layer, group) = layer::open_layer(scene, Z_BANNER, Dismiss::default());
                scene.set_style(group, filled());
                scene.set_input(group, inert());
                (Some(layer), group)
            }
        };
        let chip = scene.add(group, look);
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(0.0) };
        let widest = if room.is_some() { 260.0 } else { 280.0 };
        let style = Style {
            position: Position::Absolute,
            inset,
            max: (Dim::Px(widest), Dim::Auto),
            align: Align::Center,
            gap: (8.0, 0.0),
            padding: pad(13.0, 9.0),
            ..Style::default()
        };
        scene.set_style(chip, style);
        scene.set_input(chip, inert());
        (layer, chip, scene.add(chip, plain_text()))
    };
    let thumb = match room {
        Some(_) => Thumb::sized(cx, chip, entry.thumbnail_url.as_deref(), false, 28.0),
        None => Thumb::plant(cx, chip, entry.thumbnail_url.as_deref(), false),
    };
    let scene = cx.scene()?;
    scene.reorder(thumb.node, 0);
    let mut text = label(&entry.name, theme::sans(12.5, 500), white(1.0));
    text.trim = Trim::Ellipsis;
    scene.set_content(name, Content::Text(text));
    scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    Some(Ghost { layer, chip, thumb })
}

// Moves the chip just below and right of the pointer.
fn place_ghost(cx: &mut Cx, chip: NodeId, (x, y): (f32, f32)) {
    if let Some(scene) = cx.scene() {
        scene.set(chip, Property::OffsetX, x + GHOST_OFFSET);
        scene.set(chip, Property::OffsetY, y + GHOST_OFFSET);
    }
}

// ------------ Rows ------------
// A draggable row takes the grab cursor and the kit's drag, and the closed hand while the pointer holds it; a row
// being carried fades to 40 %.

// Returns a row's input, with the grab cursor and drag only when it can be dragged.
pub fn drag_input(draggable: bool) -> Input {
    let cursor = if draggable { Cursor::Grab } else { Cursor::Default };
    Input { hit: Hit::Box, cursor, drag: draggable, ..Input::default() }
}

// Returns a draggable row's input, with the closed hand while it is held.
pub fn held_input(held: bool) -> Input {
    let cursor = if held { Cursor::Grabbing } else { Cursor::Grab };
    Input { cursor, ..drag_input(true) }
}

// Fades a row to 40 % while it is carried and back when it is not.
pub fn fade_dragged(scene: &mut Scene, node: NodeId, dragged: bool) {
    scene.animate(node, &[(Property::Opacity, if dragged { 0.4 } else { 1.0 })], motion::css(HOVER_MS));
}

// ------------ Tests ------------
// The drag threshold, the drop test, the list a drag goes to and the held row's cursor.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_starts_past_six_pixels_and_drops_inside_the_other_list() {
        assert!(!past_threshold((10.0, 10.0), (13.0, 14.0)));
        assert!(past_threshold((10.0, 10.0), (16.0, 10.0)));
        let rect = Some(Rect { x: 0.0, y: 100.0, w: 200.0, h: 50.0 });
        assert!(inside(rect, (200.0, 150.0)) && !inside(rect, (201.0, 120.0)) && !inside(None, (0.0, 0.0)));
        assert_eq!((other(ListKind::Profile), other(ListKind::Installed)), (ListKind::Installed, ListKind::Profile));
    }

    #[test]
    fn a_new_drag_is_pressed_but_not_dragging_until_it_moves() {
        let mut drag = ModDrag::default();
        drag.start("m1", ListKind::Installed, (4.0, 4.0));
        assert_eq!((drag.pressed(), drag.dragging(), drag.over()), (Some("m1"), None, false));
        assert_eq!(drag.room, None);
    }

    #[test]
    fn a_held_row_shows_the_closed_hand_and_keeps_its_drag() {
        assert_eq!((held_input(true).cursor, held_input(false).cursor), (Cursor::Grabbing, Cursor::Grab));
        assert!(held_input(true).drag && held_input(false).drag);
        assert_eq!(drag_input(false).cursor, Cursor::Default);
    }
}
