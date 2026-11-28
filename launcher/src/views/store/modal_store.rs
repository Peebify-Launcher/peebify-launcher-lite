// ------------ Modal Store ------------
// Which dialog is open: a confirm box or the install dialog for a game. Only one is open at a time.

use super::notifications_store::Run;
use super::{Changed, Stores};
use crate::views::app::Cx;
use crate::views::data::games::GameId;
use crate::views::lib::install_preload::{install_ready, warm_install, when_install_ready};

#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<Option<String>>,
    pub danger: bool,
    pub on_confirm: Run,
}

#[derive(Clone)]
pub enum Modal {
    Confirm(Confirm),
    Install(GameId),
}

#[derive(Default)]
pub struct ModalStore {
    pub modal: Option<Modal>,
    install_token: u64,
}

// Opens the dialog, replacing whichever one was open.
pub fn open(stores: &mut Stores, modal: Modal) {
    stores.modal.modal = Some(modal);
    stores.changed.insert(Changed::MODAL);
}

// Opens a confirm box in place of any open dialog.
pub fn open_confirm(stores: &mut Stores, confirm: Confirm) {
    open(stores, Modal::Confirm(confirm));
}

// Closes the open dialog, doing nothing when none is open.
pub fn close(stores: &mut Stores) {
    if stores.modal.modal.take().is_none() {
        return;
    }
    stores.changed.insert(Changed::MODAL);
}

// ------------ The Install Dialog ------------
// A game whose dialog data (a managed game's) or pictures are not ready yet waits up to a second for them, then opens
// only if no other dialog opened meanwhile and no newer install was asked for; a ready one opens at once.

// Opens a game's install dialog at once when ready, else after its data loads if nothing else opened.
pub fn open_install(cx: &mut Cx<'_>, id: GameId) {
    cx.stores.modal.install_token += 1;
    let token = cx.stores.modal.install_token;
    if install_ready(cx, id) {
        warm_install(cx, id);
        open(cx.stores, Modal::Install(id));
        return;
    }
    when_install_ready(cx, id, move |cx, _| {
        if token == cx.stores.modal.install_token && cx.stores.modal.modal.is_none() {
            open(cx.stores, Modal::Install(id));
        }
    });
}

// ------------ Tests ------------
// One dialog at a time, and closing one that is open marks the modal bit.

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn a_new_dialog_replaces_the_open_one_and_closing_marks_the_bit() {
        let mut stores = Stores::default();
        open(&mut stores, Modal::Install(GameId::Wuwa));
        let confirm = Confirm {
            title: "Sure?".to_string(),
            message: String::new(),
            confirm_label: None,
            cancel_label: Some(None),
            danger: false,
            on_confirm: Rc::new(|_, _| {}),
        };
        open_confirm(&mut stores, confirm);
        assert!(matches!(&stores.modal.modal, Some(Modal::Confirm(c)) if c.cancel_label == Some(None)));
        stores.changed.clear();
        close(&mut stores);
        assert!(stores.modal.modal.is_none() && stores.changed.meets(Changed::MODAL));
        stores.changed.clear();
        close(&mut stores);
        assert!(!stores.changed.meets(Changed::MODAL));
    }
}
