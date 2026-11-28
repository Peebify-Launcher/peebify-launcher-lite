// ------------ Filmstrip ------------
// The row of nearby captures along the viewer's foot: as many as fit, up to nine, in the viewer's order with the shown
// one in the middle where it can be, ringed and at full strength. Pressing one shows it.

use std::ops::Range;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Shadow, Style};
use peebify_ui::scene::{NodeId, Property, Scene};

use super::{filled, put};
use crate::views::app::Cx;
use crate::views::components::gallery::media::{displayed, tile_picture};
use crate::views::components::ui::{activated, flow, plate, pressable};
use crate::views::lib::i18n::{tv, Arg};
use crate::views::lib::ipc_overlay::MediaItem;
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::theme::{white, RADIUS_KEY};

const WIDTH: f32 = 86.0;
const HEIGHT: f32 = 48.0;
const GAP: f32 = 6.0;
const SIDES: f32 = 16.0;
const MOST: usize = 9;
const DIM: f32 = 0.55;
const HOVERED: f32 = 0.9;

// Returns how many frames fit in the given width, at least one and at most nine.
pub(super) fn fits(width: f32) -> usize {
    (((width - 2.0 * SIDES + GAP) / (WIDTH + GAP)).floor().max(1.0) as usize).min(MOST)
}

// Returns the range of captures to show with the given one in the middle where it can be.
pub(super) fn window(total: usize, index: usize, room: usize) -> Range<usize> {
    let count = room.min(total);
    let start = index.saturating_sub(count / 2).min(total - count);
    start..start + count
}

// Returns a frame's look, ringed in white for the shown capture.
fn frame_look(current: bool) -> BoxLook {
    let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 2.0, color: white(1.0), inset: false };
    BoxLook { shadows: if current { vec![ring] } else { Vec::new() }, ..plate(white(0.05), None, RADIUS_KEY) }
}

// Returns the strip's row layout, hidden when there is nothing to show.
fn strip_style(shown: bool) -> Style {
    let padding = Edges { top: 10.0, right: SIDES, bottom: 14.0, left: SIDES };
    let style = Style { direction: Direction::Row, justify: Align::Center, gap: (GAP, 0.0), padding, ..flow() };
    displayed(Style { shrink: 0.0, ..style }, shown)
}

struct Frame {
    path: String,
    name: String,
    node: NodeId,
    hovered: bool,
}

pub(super) struct Filmstrip {
    pub node: NodeId,
    frames: Vec<Frame>,
    items: Vec<MediaItem>,
    index: usize,
    width: f32,
    current: Option<String>,
}

impl Filmstrip {
    // Plants the empty filmstrip and watches its width.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Filmstrip {
        let node = put(scene, parent, Content::Group, strip_style(false));
        scene.watch_size(node, true);
        scene.set_access(node, Access::new(Role::Group, ""));
        Filmstrip { node, frames: Vec::new(), items: Vec::new(), index: 0, width: 0.0, current: None }
    }

    // Sets the captures and the shown one, then lays out the frames.
    pub fn dress(&mut self, cx: &mut Cx, items: &[MediaItem], index: usize) {
        self.items = items.to_vec();
        self.index = index;
        self.lay(cx);
    }

    // Lays out again on a width change, lights frames on hover and returns the pressed capture's path.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match event {
            Event::Sized { node, rect } if *node == self.node => {
                if fits(rect.w) != fits(self.width) {
                    self.width = rect.w;
                    self.lay(cx);
                }
                self.width = rect.w;
                None
            }
            Event::Hover { node, on } => {
                let at = self.frames.iter().position(|frame| frame.node == *node)?;
                self.frames[at].hovered = *on;
                let strength = self.strength(&self.frames[at]);
                if let Some(scene) = cx.scene() {
                    scene.animate(*node, &[(Property::Opacity, strength)], css(HOVER_MS));
                }
                None
            }
            _ => {
                let nodes: Vec<(NodeId, String)> =
                    self.frames.iter().map(|frame| (frame.node, frame.path.clone())).collect();
                nodes.into_iter().find(|(node, _)| activated(cx, *node, event)).map(|(_, path)| path)
            }
        }
    }

    // Returns a frame's opacity, full for the shown capture and brighter on hover.
    fn strength(&self, frame: &Frame) -> f32 {
        match (self.current.as_deref() == Some(frame.path.as_str()), frame.hovered) {
            (true, _) => 1.0,
            (false, true) => HOVERED,
            (false, false) => DIM,
        }
    }

    // Plants the frames again when the window of captures changed, then rings and names the shown one.
    fn lay(&mut self, cx: &mut Cx) {
        let total = self.items.len();
        let room = if self.width > 0.0 { fits(self.width) } else { MOST };
        let range = if total > 1 { window(total, self.index.min(total - 1), room) } else { 0..0 };
        let wanted: Vec<MediaItem> = self.items[range].to_vec();
        let current = self.items.get(self.index).map(|item| item.path.clone());
        let same = |item: &MediaItem, frame: &Frame| item.path == frame.path;
        let kept =
            wanted.len() == self.frames.len() && wanted.iter().zip(&self.frames).all(|(item, frame)| same(item, frame));
        if !kept {
            let gone: Vec<NodeId> = self.frames.drain(..).map(|frame| frame.node).collect();
            let sources: Vec<_> = wanted.iter().map(|item| tile_picture(cx.ui, item)).collect();
            let Some(scene) = cx.scene() else {
                return;
            };
            for node in gone {
                scene.remove(node);
            }
            scene.set_style(self.node, strip_style(!wanted.is_empty()));
            let size = (Dim::Px(WIDTH), Dim::Px(HEIGHT));
            for (item, source) in wanted.iter().zip(sources) {
                let node =
                    put(scene, self.node, Content::Box(frame_look(false)), Style { size, shrink: 0.0, ..flow() });
                scene.set_input(node, pressable(Focus::Stop, false));
                if let Some(source) = source {
                    let inner = put(scene, node, Content::Group, filled());
                    scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_KEY)));
                    scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
                    let look = ImageLook { fit: Fit::Cover, thumb: true, ..ImageLook::of(source) };
                    put(scene, inner, Content::Image(look), filled());
                }
                let (path, name) = (item.path.clone(), item.name.clone());
                self.frames.push(Frame { path, name, node, hovered: false });
            }
            self.current = None;
        }
        if self.current == current {
            return;
        }
        self.current = current;
        let looks: Vec<(NodeId, bool, f32, String)> = self
            .frames
            .iter()
            .map(|frame| {
                let on = self.current.as_deref() == Some(frame.path.as_str());
                (
                    frame.node,
                    on,
                    self.strength(frame),
                    tv("gallery.tile.open", &[("name", Arg::Text(frame.name.clone()))]),
                )
            })
            .collect();
        if let Some(scene) = cx.scene() {
            for (node, on, strength, name) in looks {
                scene.set_content(node, Content::Box(frame_look(on)));
                scene.set(node, Property::Opacity, strength);
                scene.set_access(node, Access { current: on, ..Access::new(Role::Button, &name) });
            }
        }
    }
}
