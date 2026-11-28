// ------------ Viewer Buttons ------------
// The Delete button for one capture or many, which asks first: a small red button in the selection bar, an icon
// button in the viewer's header that turns red on hover.

use std::rc::Rc;

use peebify_ui::event::Event;
use peebify_ui::scene::NodeId;
use peebify_ui::Color;

use super::{ask, forget, start_delete, Answers};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size, Variant};
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{Icon, Ink};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{LOADER_2, TRASH_2};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::theme::{white, CLEAR, DANGER_SOFT, RADIUS_TILE, RED};

// Returns the look of the viewer's Delete button, which turns red on hover.
pub(super) fn delete_look() -> IconLook {
    let ink = Ink { rest: white(0.45), hover: DANGER_SOFT };
    IconLook {
        side: 34.0,
        radius: RADIUS_TILE,
        fill: CLEAR,
        hover_fill: Color { a: 0.15, ..RED },
        ink,
        press_scale: None,
    }
}

// ------------ Delete Capture Button ------------
// It asks first; once confirmed it spins while the files go to the Recycle Bin, and tells its owner how many went.

enum Face {
    Action(ActionButton),
    Icon(IconButton),
}

pub(in crate::views::components::gallery) struct DeleteButton {
    face: Face,
    paths: Vec<String>,
    token: u64,
    pending: bool,
}

impl DeleteButton {
    // Plants the small red Delete button of the selection bar for the given captures.
    pub fn plant(cx: &mut Cx, parent: NodeId, paths: Vec<String>) -> DeleteButton {
        let button = ActionButton::plant(cx, parent, ButtonProps::default());
        DeleteButton::wear(cx, Face::Action(button), paths)
    }

    // Plants the viewer header's Delete icon button, with no captures yet.
    pub(super) fn in_viewer(cx: &mut Cx, parent: NodeId) -> DeleteButton {
        let button =
            IconButton::plant(cx, parent, IconButtonProps { look: delete_look(), ..IconButtonProps::default() });
        DeleteButton::wear(cx, Face::Icon(button), Vec::new())
    }

    // Gives a planted face its own reply number and draws it.
    fn wear(cx: &mut Cx, face: Face, paths: Vec<String>) -> DeleteButton {
        let token = ask(cx);
        let mut delete = DeleteButton { face, paths, token, pending: false };
        delete.dress(cx);
        delete
    }

    // Sets the captures the button deletes and redraws it.
    pub fn set(&mut self, cx: &mut Cx, paths: Vec<String>) {
        self.paths = paths;
        self.dress(cx);
    }

    // Asks to delete when the button is pressed and tells whether it was.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let pressed = match &mut self.face {
            Face::Action(button) => button.event(cx, event).is_some(),
            Face::Icon(button) => button.event(cx, event).is_some(),
        };
        if pressed {
            self.ask(cx);
        }
        pressed
    }

    // Opens the confirm dialog that deletes the captures, unless there are none or a delete is running.
    pub fn ask(&mut self, cx: &mut Cx) {
        let count = self.paths.len();
        if count == 0 || self.pending {
            return;
        }
        let (token, paths) = (self.token, self.paths.clone());
        let message = if count == 1 { t("gallery.delete.messageOne") } else { t("gallery.delete.messageMany") };
        let confirm = Confirm {
            title: tv("gallery.delete.title", &[("count", Arg::Number(count as f64))]),
            message,
            confirm_label: Some(t("common.delete")),
            cancel_label: None,
            danger: true,
            on_confirm: Rc::new(move |cx, _| start_delete(cx, token, paths.clone())),
        };
        modal_store::open_confirm(cx.stores, confirm);
    }

    // Picks up the delete's start and end, spinning meanwhile, and returns how many files went once done.
    pub fn settled(&mut self, cx: &mut Cx) -> Option<usize> {
        let answers = cx.ui.slot::<Answers>();
        let started = answers.started.remove(&self.token);
        let deleted = answers.deleted.remove(&self.token);
        if started {
            self.pending = true;
        }
        if deleted.is_some() {
            self.pending = false;
        }
        if started || deleted.is_some() {
            self.dress(cx);
        }
        deleted
    }

    // Drops the button's replies and removes it from the page.
    pub fn remove(self, cx: &mut Cx) {
        forget(cx, self.token);
        match self.face {
            Face::Action(button) => button.remove(cx),
            Face::Icon(button) => button.remove(cx),
        }
    }

    // Draws the button, spinning and off while a delete runs and off when there is nothing to delete.
    fn dress(&mut self, cx: &mut Cx) {
        let (shape, spin) = if self.pending { (LOADER_2, true) } else { (TRASH_2, false) };
        let (disabled, label) = (self.pending || self.paths.is_empty(), t("common.delete"));
        match &mut self.face {
            Face::Action(button) => {
                let icon = Some(Icon { shape, size: 14.0, spin });
                let (variant, size) = (Variant::Danger, Size::Sm);
                button.set(cx, ButtonProps { label, variant, size, icon, disabled, ..ButtonProps::default() });
            }
            Face::Icon(button) => {
                let icon = Some(Icon { shape, size: 16.0, spin });
                button.set(
                    cx,
                    IconButtonProps { label, icon, disabled, look: delete_look(), ..IconButtonProps::default() },
                );
            }
        }
    }
}
