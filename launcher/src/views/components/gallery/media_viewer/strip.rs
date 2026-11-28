// ------------ Error Strip ------------
// A delete that failed in the overlay's viewer shows at the bottom middle of the window, above the viewer, for five
// seconds or until it is dismissed.

use peebify_ui::event::{Access, Hit, Input, LayerId, Role};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Edges, Shadow, Style};
use peebify_ui::scene::NodeId;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::Color;

use super::{filled, quiet, text};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{flow, label, plate, Ink};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::X;
use crate::views::theme::{self, white, DANGER_SOFT, RADIUS_SMALL, RED};

const STRIP_Z: i32 = 130;
const STRIP_FILL: Color = Color { r: 26, g: 13, b: 16, a: 0.95 };
const STRIP_SHADOW: Shadow =
    Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: Color { r: 0, g: 0, b: 0, a: 0.8 }, inset: false };

pub(super) struct Strip {
    layer: LayerId,
    words: NodeId,
    pub(super) dismiss: IconButton,
    said: String,
}

// Builds the props of the strip's Dismiss button.
fn dismiss_props() -> IconButtonProps {
    let ink = Ink { rest: Color { a: 0.7, ..DANGER_SOFT }, hover: DANGER_SOFT };
    let look = IconLook {
        side: 26.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.08),
        ink,
        press_scale: None,
    };
    quiet(t("common.dismiss"), X, 14.0, look)
}

impl Strip {
    // Opens the strip on its own layer at the bottom middle of the window, or nothing without a scene.
    pub(super) fn plant(cx: &mut Cx) -> Option<Strip> {
        let scene = cx.scene()?;
        let (layer, root) = layer::open_layer(scene, STRIP_Z, Dismiss::default());
        let bottom = Edges { bottom: 24.0, ..Edges::all(0.0) };
        let column = Style { direction: Direction::Column, justify: Align::End, align: Align::Center, ..filled() };
        scene.set_style(root, Style { padding: bottom, ..column });
        scene.set_input(root, Input { hit: Hit::Children, ..Input::default() });
        let look =
            BoxLook { shadows: vec![STRIP_SHADOW], ..plate(STRIP_FILL, Some((Color { a: 0.4, ..RED }, false)), 10.0) };
        let node = scene.add(root, Content::Box(look));
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        let max = (Dim::Px(560.0), Dim::Auto);
        scene.set_style(node, Style { align: Align::Start, gap: (12.0, 0.0), padding, max, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        let words = text(scene, node, Style { grow: 1.0, shrink: 1.0, ..flow() });
        let dismiss = IconButton::plant(cx, node, dismiss_props());
        Some(Strip { layer, words, dismiss, said: String::new() })
    }

    // Shows the error's words in the strip, skipping them when unchanged.
    pub(super) fn dress(&mut self, cx: &mut Cx, words: &str) {
        self.dismiss.set(cx, dismiss_props());
        if words == self.said {
            return;
        }
        if let Some(scene) = cx.scene() {
            let look = TextLook {
                wrap: Some(100_000.0),
                line_height: LineHeight::Times(1.625),
                ..label(words, theme::sans(12.5, 400), DANGER_SOFT)
            };
            scene.set_content(self.words, Content::Text(look));
            scene.set_access(self.words, Access::new(Role::Alert, words));
        }
        self.said = words.to_string();
    }

    // Removes the Dismiss button and closes the strip's layer.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.dismiss.remove(cx);
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}
