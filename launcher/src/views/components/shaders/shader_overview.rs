// ------------ Shader Overview ------------
// The first Shaders view: the navigator on the left and one pane on the right for whatever is picked there (This PC,
// the compile queue or a game). Each side scrolls on its own, and both dim to half while pre-compiling is off.

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};

use super::shader_cards::{dim_pane, put, Go};
use super::shader_game::GamePane;
use super::shader_navigator::{Navigator, Pick};
use super::shader_pc::PcPane;
use super::shader_queue::QueuePane;
use crate::views::app::Cx;
use crate::views::components::ui::flow;
use crate::views::lib::ipc_shaders::{ShaderGameStatus, ShaderQueueState};
use crate::views::lib::motion::{fade, SOLID_FADE_MS};
use crate::views::store::shader_store::master;
use crate::views::store::Changed;

const PANE_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ What Is Picked ------------
// The queue while anything compiles or waits, else This PC; a picked game that is gone falls back the same way.

// Picks the queue while anything compiles or waits, else This PC.
pub fn default_pick(queue: &ShaderQueueState) -> Pick {
    if queue.items.is_empty() {
        Pick::ThisPc
    } else {
        Pick::Queue
    }
}

// Keeps the picked row, falling back to the default pick when nothing is picked or the game is gone.
pub fn settled_pick(picked: Option<Pick>, games: &[ShaderGameStatus], queue: &ShaderQueueState) -> Pick {
    match picked {
        Some(Pick::Game(id)) if games.iter().any(|game| game.game_id == id) => Pick::Game(id),
        Some(Pick::Game(_)) | None => default_pick(queue),
        Some(other) => other,
    }
}

enum Right {
    Pc(PcPane),
    Queue(QueuePane),
    Game(GamePane),
}

impl Right {
    // Plants the right pane for what is picked: This PC, the queue or a game.
    fn plant(cx: &mut Cx, parent: NodeId, picked: &Pick) -> Option<Right> {
        match picked {
            Pick::ThisPc => PcPane::plant(cx, parent).map(Right::Pc),
            Pick::Queue => Some(Right::Queue(QueuePane::plant(cx, parent))),
            Pick::Game(id) => GamePane::plant(cx, parent, id).map(Right::Game),
        }
    }

    // Gives the root node of the shown right pane.
    fn node(&self) -> NodeId {
        match self {
            Right::Pc(pane) => pane.node,
            Right::Queue(pane) => pane.node,
            Right::Game(pane) => pane.node,
        }
    }

    // Redraws the shown right pane from the stores.
    fn update(&mut self, cx: &mut Cx) {
        match self {
            Right::Pc(pane) => pane.update(cx),
            Right::Queue(pane) => pane.update(cx),
            Right::Game(pane) => pane.update(cx),
        }
    }

    // Passes an event to the shown pane and gives back where it asks the page to go.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        match self {
            Right::Pc(pane) => pane.event(cx, event),
            Right::Queue(pane) => pane.event(cx, event),
            Right::Game(pane) => {
                pane.event(cx, event);
                None
            }
        }
    }

    // Removes the shown right pane from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Right::Pc(pane) => pane.remove(cx),
            Right::Queue(pane) => pane.remove(cx),
            Right::Game(pane) => pane.remove(cx),
        }
    }
}

// ------------ The View ------------
// Two columns 20 px apart filling the page's height: the navigator (380 px, at least 300) and the picked pane.

pub struct ShaderOverviewView {
    node: NodeId,
    nav: Option<Navigator>,
    right: NodeId,
    pane: Option<Right>,
    picked: Pick,
    master: bool,
}

impl ShaderOverviewView {
    // Plants the navigator and the scrolling right pane, both at half opacity while pre-compiling is off.
    pub fn plant(cx: &mut Cx, parent: NodeId, picked: Option<Pick>) -> ShaderOverviewView {
        let on = master(&cx.stores.settings.values);
        let games = cx.stores.shaders.overview.as_ref().map(|overview| overview.games.clone()).unwrap_or_default();
        let picked = settled_pick(picked, &games, &cx.stores.shaders.queue);
        let mut view = ShaderOverviewView {
            node: parent,
            nav: None,
            right: parent,
            pane: None,
            picked: picked.clone(),
            master: on,
        };
        let Some(scene) = cx.scene() else {
            return view;
        };
        let style = Style { align: Align::Stretch, gap: (20.0, 0.0), grow: 1.0, basis: Dim::Pct(0.0), ..flow() };
        view.node = put(scene, parent, Content::Group, Style { min: (Dim::Px(0.0), Dim::Px(0.0)), ..style });
        let node = view.node;
        view.nav = Navigator::plant(cx, node, picked.clone());
        if let Some(scene) = cx.scene() {
            view.right = scene.add(node, Content::Scroll(PANE_SCROLL));
            let style = Style {
                direction: Direction::Column,
                grow: 1.0,
                shrink: 1.0,
                basis: Dim::Px(0.0),
                min: (Dim::Px(0.0), Dim::Px(0.0)),
                padding: Edges::all(2.0),
                ..flow()
            };
            scene.set_style(view.right, style);
            if !on {
                for node in [view.right].into_iter().chain(view.nav.as_ref().map(|nav| nav.node)) {
                    scene.set(node, Property::Opacity, 0.5);
                }
            }
        }
        let right = view.right;
        view.pane = Right::plant(cx, right, &picked);
        view
    }

    // Returns what the navigator has picked.
    pub fn picked(&self) -> Pick {
        self.picked.clone()
    }

    // Redraws both sides, swapping panes when the pick falls back and dimming them when the switch flips.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(super::shaders_tab::reads()) {
            return;
        }
        let games = cx.stores.shaders.overview.as_ref().map(|overview| overview.games.clone()).unwrap_or_default();
        let settled = settled_pick(Some(self.picked.clone()), &games, &cx.stores.shaders.queue);
        if settled != self.picked {
            self.show(cx, settled);
        }
        if let Some(nav) = self.nav.as_mut() {
            nav.update(cx);
        }
        if let Some(pane) = self.pane.as_mut() {
            pane.update(cx);
        }
        let on = master(&cx.stores.settings.values);
        if on != self.master {
            self.master = on;
            let nodes = [self.right].into_iter().chain(self.nav.as_ref().map(|nav| nav.node));
            if let Some(scene) = cx.scene() {
                for node in nodes {
                    dim_pane(scene, node, on);
                }
            }
        }
    }

    // Swaps in the pane for a new pick, scrolled to the top and fading in.
    fn show(&mut self, cx: &mut Cx, picked: Pick) {
        self.picked = picked.clone();
        if let Some(old) = self.pane.take() {
            old.remove(cx);
        }
        let right = self.right;
        self.pane = Right::plant(cx, right, &picked);
        let node = self.pane.as_ref().map(Right::node);
        if let Some(scene) = cx.scene() {
            scroll::scroll_to(scene, right, 0.0, false);
            if let Some(node) = node {
                scene.set(node, Property::Opacity, 0.0);
                scene.animate(node, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS));
            }
        }
        if let Some(nav) = self.nav.as_mut() {
            nav.pick(cx, picked);
        }
    }

    // Shows the pane for a row picked in the navigator, else passes the event to the pane.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        if let Some(picked) = self.nav.as_mut().and_then(|nav| nav.event(cx, event)) {
            if picked != self.picked {
                self.show(cx, picked);
            }
            return None;
        }
        self.pane.as_mut().and_then(|pane| pane.event(cx, event))
    }

    // Removes the right pane and the whole view from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(pane) = self.pane.take() {
            pane.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// What is picked when the page opens and when a picked game goes away.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::ShaderQueueItem;

    #[test]
    fn the_queue_is_picked_while_anything_waits_and_this_pc_otherwise() {
        let empty = ShaderQueueState::default();
        let busy = ShaderQueueState { items: vec![ShaderQueueItem::default()], ..ShaderQueueState::default() };
        assert_eq!(default_pick(&empty), Pick::ThisPc);
        assert_eq!(default_pick(&busy), Pick::Queue);
        let games = [ShaderGameStatus { game_id: "zzz".to_string(), ..ShaderGameStatus::default() }];
        assert_eq!(settled_pick(Some(Pick::Game("zzz".into())), &games, &busy), Pick::Game("zzz".into()));
        assert_eq!(settled_pick(Some(Pick::Game("hsr".into())), &games, &busy), Pick::Queue);
        assert_eq!(settled_pick(Some(Pick::ThisPc), &games, &busy), Pick::ThisPc);
        assert_eq!(settled_pick(None, &games, &empty), Pick::ThisPc);
    }
}
