// ------------ Selection Bar ------------
// The floating bar at the bottom of the gallery while captures are selected: how many, Copy, Favourite (or
// Unfavourite when every one already is), Delete and Clear. It rises and fades in, and sinks and fades out.

use std::time::Duration;

use peebify_ui::event::{Event, Hit, Input};
use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Align, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};

use super::super::media::{absolute, drop_node, group, put};
use super::super::media_viewer::DeleteButton;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size};
use crate::views::components::ui::tooltip::IconButton;
use crate::views::components::ui::{flow, pad, plain_text, plate};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{COPY, STAR};
use crate::views::lib::motion::tween;
use crate::views::theme::{self, white, Recipe, RADIUS_UI, SHADOW_2XL};
use super::{clear_props, labelled, row, tabular, BAR_DROP, BAR_MS};

pub(super) enum BarOut {
    Copy,
    Favourite,
    Clear,
}

pub(super) struct SelectionBar {
    node: NodeId,
    glass: NodeId,
    count: NodeId,
    copy: ActionButton,
    favourite: ActionButton,
    pub(super) delete: DeleteButton,
    clear: IconButton,
}

// Returns the shadowed panel glass of the selection bar.
fn bar_glass() -> Content {
    let look = theme::glass(Recipe::Panel);
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), shadows: vec![SHADOW_2XL], ..look })
}

// Animates the bar rising and fading in, or sinking and fading out.
fn slide(scene: &mut Scene, node: NodeId, shown: bool) {
    let (opacity, y) = if shown { (1.0, 0.0) } else { (0.0, BAR_DROP) };
    scene.animate(node, &[(Property::Opacity, opacity)], tween(Property::Opacity, BAR_MS));
    scene.animate(node, &[(Property::OffsetY, y)], tween(Property::OffsetY, BAR_MS));
}

// Builds the props of a small selection bar button with a label and icon.
fn small(label: String, shape: &'static [&'static str]) -> ButtonProps {
    ButtonProps { size: Size::Sm, ..labelled(label, shape) }
}

impl SelectionBar {
    // Plants the selection bar with its count, Copy, Favourite, Delete and Clear, and slides it in.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, chosen: &[String], all_favourite: bool) -> Option<SelectionBar> {
        let look = bar_glass();
        let scene = cx.scene()?;
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(22.0), left: Dim::Px(0.0) };
        let style =
            Style { direction: Direction::Row, justify: Align::Center, padding: pad(24.0, 0.0), ..absolute(inset) };
        let node = group(scene, parent, style);
        let glass = scene.add(node, look);
        let padding = Edges { top: 8.0, right: 8.0, bottom: 8.0, left: 16.0 };
        scene.set_style(glass, Style { wrap: true, padding, max: (Dim::Pct(100.0), Dim::Auto), ..row(6.0) });
        scene.set_input(glass, Input { hit: Hit::Box, ..Input::default() });
        let margin = Edges { right: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        let count = put(scene, glass, plain_text(), Style { margin, ..flow() });
        scene.set(node, Property::Opacity, 0.0);
        scene.set(node, Property::OffsetY, BAR_DROP);
        slide(scene, node, true);
        let copy = ActionButton::plant(cx, glass, ButtonProps::default());
        let favourite = ActionButton::plant(cx, glass, ButtonProps::default());
        let delete = DeleteButton::plant(cx, glass, chosen.to_vec());
        if let Some(scene) = cx.scene() {
            let margin = Edges { left: Dim::Px(4.0), right: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
            let size = (Dim::Px(1.0), Dim::Px(22.0));
            put(scene, glass, Content::Box(plate(white(0.1), None, 0.0)), Style { size, margin, ..flow() });
        }
        let clear = IconButton::plant(cx, glass, clear_props());
        let mut bar = SelectionBar { node, glass, count, copy, favourite, delete, clear };
        bar.dress(cx, chosen, all_favourite);
        Some(bar)
    }

    // Updates the bar's count, its Favourite or Unfavourite label and the paths Delete acts on.
    pub(super) fn dress(&mut self, cx: &mut Cx, chosen: &[String], all_favourite: bool) {
        let look = bar_glass();
        let count = tv("gallery.selection.selected", &[("count", Arg::Number(chosen.len() as f64))]);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.glass, look);
            scene.set_content(self.count, tabular(&count, 14.0, 500, white(1.0)));
        }
        self.copy.set(cx, small(t("gallery.copy"), COPY));
        let favourite = if all_favourite { t("gallery.unfavourite") } else { t("gallery.favourite") };
        self.favourite.set(cx, small(favourite, STAR));
        self.delete.set(cx, chosen.to_vec());
        self.clear.set(cx, clear_props());
    }

    // Tells whether Copy, Favourite or Clear was pressed, leaving Delete to handle its own press.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<BarOut> {
        if self.delete.event(cx, event) {
            return None;
        }
        if self.clear.event(cx, event).is_some() {
            return Some(BarOut::Clear);
        }
        if self.copy.event(cx, event).is_some() {
            return Some(BarOut::Copy);
        }
        self.favourite.event(cx, event).map(|()| BarOut::Favourite)
    }

    // Slides the bar out, stops it taking presses and returns the timer that ends its exit.
    pub(super) fn leave(&mut self, cx: &mut Cx) -> u32 {
        if let Some(scene) = cx.scene() {
            slide(scene, self.node, false);
            scene.set_input(self.node, Input { hit: Hit::None, ..Input::default() });
        }
        cx.timer(Duration::from_millis(u64::from(BAR_MS)))
    }

    // Removes the selection bar and its buttons from the page.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.delete.remove(cx);
        self.clear.remove(cx);
        drop_node(cx, self.node);
    }
}
