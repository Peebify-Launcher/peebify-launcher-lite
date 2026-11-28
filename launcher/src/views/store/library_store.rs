// ------------ Library Store ------------
// Which games are shown in the sidebar and in what order, and whether first run setup is done. A failed read is tried
// once more and never opens setup; a change made before the library was read saves nothing.

use super::{ui_store, Changed};
use crate::views::app::Cx;
use crate::views::data::games::GameId;
use crate::views::lib::ipc::{get_library, save_library, LibraryConfig, LibraryRead};

#[derive(Clone, Debug, PartialEq)]
pub struct LibraryPreview {
    pub source: String,
    pub order: Vec<GameId>,
}

#[derive(Debug, PartialEq)]
pub enum Edit {
    NotReady,
    Nothing,
    Save(u64, LibraryConfig),
}

// ------------ The Store ------------
// Every save applies at once and takes the next number; the last order the backend took is kept, and a failed save
// goes back to it only while it is the newest save and its order still shows.

#[derive(Default)]
pub struct LibraryStore {
    pub visible: Vec<GameId>,
    pub preview: Option<LibraryPreview>,
    pub setup_complete: bool,
    pub hydrated: bool,
    writes: u64,
    pending: u32,
    saved: LibraryConfig,
    saved_seq: u64,
    read_settled: bool,
    detected: Vec<Vec<GameId>>,
}

impl LibraryStore {
    // Returns the shown games and the setup flag as the config that is saved.
    fn config(&self) -> LibraryConfig {
        LibraryConfig { visible: self.visible.clone(), setup_complete: self.setup_complete }
    }

    // Takes the library read and tells whether a failed first read should be tried once more.
    pub fn take_read(&mut self, read: LibraryRead, retried: bool) -> bool {
        let saved = match read {
            LibraryRead::Failed => return !retried,
            LibraryRead::Empty => LibraryConfig::default(),
            LibraryRead::Saved(saved) => saved,
        };
        self.visible = saved.visible;
        self.setup_complete = saved.setup_complete;
        self.hydrated = true;
        false
    }

    // Applies a change at once, drops the preview and returns the numbered save to send.
    fn persist(&mut self, next: LibraryConfig) -> Edit {
        self.writes += 1;
        if self.pending == 0 {
            self.saved = self.config();
        }
        self.pending += 1;
        self.visible = next.visible.clone();
        self.setup_complete = next.setup_complete;
        self.preview = None;
        Edit::Save(self.writes, next)
    }

    // Shows a game in the sidebar, or reports that the library is not read yet or already shows it.
    pub fn show(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.visible.contains(&id) {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.push(id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Hides a game from the sidebar, always keeping at least one shown.
    pub fn hide(&mut self, id: GameId) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        if self.visible.len() <= 1 || !self.visible.contains(&id) {
            return Edit::Nothing;
        }
        let visible = self.visible.iter().copied().filter(|shown| *shown != id).collect();
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Moves a shown game to a new place, clamped to the end of the list.
    pub fn move_to(&mut self, id: GameId, to_index: usize) -> Edit {
        if !self.hydrated {
            return Edit::NotReady;
        }
        let Some(from) = self.visible.iter().position(|shown| *shown == id) else {
            return Edit::Nothing;
        };
        let target = to_index.min(self.visible.len() - 1);
        if from == target {
            return Edit::Nothing;
        }
        let mut visible = self.visible.clone();
        visible.remove(from);
        visible.insert(target, id);
        self.persist(LibraryConfig { visible, setup_complete: self.setup_complete })
    }

    // Finishes setup with the picked games in game order, or every game when none were picked.
    pub fn finish_setup(&mut self, ids: &[GameId]) -> Edit {
        let picked: Vec<GameId> = GameId::ALL.into_iter().filter(|id| ids.contains(id)).collect();
        let visible = if picked.is_empty() { GameId::ALL.to_vec() } else { picked };
        self.persist(LibraryConfig { visible, setup_complete: true })
    }

    // Sets a dragged order preview, or clears it only for the source that set it.
    pub fn set_preview(&mut self, source: &str, order: Option<Vec<GameId>>) -> bool {
        match order {
            Some(order) => {
                self.preview = Some(LibraryPreview { source: source.to_string(), order });
                true
            }
            None if self.preview.as_ref().is_some_and(|preview| preview.source == source) => {
                self.preview = None;
                true
            }
            None => false,
        }
    }

    // Records a save's answer and puts the last saved order back if the newest save failed.
    pub fn settle(&mut self, n: u64, sent: &LibraryConfig, ok: bool) -> bool {
        self.pending = self.pending.saturating_sub(1);
        if ok {
            if n > self.saved_seq {
                self.saved = sent.clone();
                self.saved_seq = n;
            }
            return false;
        }
        if n != self.writes || self.config() != *sent {
            return false;
        }
        self.visible = self.saved.visible.clone();
        self.setup_complete = self.saved.setup_complete;
        true
    }
}

// ------------ Reading and Saving ------------
// After each change the active game is kept among the shown games.

// Switches to the first shown game when the active one is no longer shown.
fn keep_active_game_visible(cx: &mut Cx<'_>) {
    let visible = &cx.stores.library.visible;
    let Some(first) = visible.first().copied() else {
        return;
    };
    if !visible.contains(&cx.stores.ui.active_game) {
        ui_store::set_active_game(cx, first);
    }
}

// Reads the library from the backend at startup.
pub fn hydrate(cx: &mut Cx<'_>) {
    read(cx, false);
}

// Reads the library, trying once more after a failure, then lets waiting detected games join.
fn read(cx: &mut Cx<'_>, retried: bool) {
    get_library(cx, move |cx, _, read_back| {
        let applied = !matches!(read_back, LibraryRead::Failed);
        if cx.stores.library.take_read(read_back, retried) {
            return read(cx, true);
        }
        if applied {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
        settle_read(cx);
    });
}

// ------------ Detected Games ------------
// Games found on disk join a finished library once the startup read has settled, however long it takes.

// Marks the startup read as settled and adds the games detected while it ran.
fn settle_read(cx: &mut Cx<'_>) {
    cx.stores.library.read_settled = true;
    for ids in std::mem::take(&mut cx.stores.library.detected) {
        add_detected(cx, &ids);
    }
}

// Shows games found on disk in the sidebar once setup is done.
fn add_detected(cx: &mut Cx<'_>, ids: &[GameId]) {
    if !cx.stores.library.setup_complete {
        return;
    }
    for id in GameId::ALL.into_iter().filter(|id| ids.contains(id)) {
        show(cx, id);
    }
}

// Shows games found on disk now, or once the startup read has settled.
pub fn show_detected(cx: &mut Cx<'_>, ids: Vec<GameId>) {
    if cx.stores.library.read_settled {
        add_detected(cx, &ids);
    } else {
        cx.stores.library.detected.push(ids);
    }
}

// Sends a library change to the backend, reading the library first when it was not ready.
fn run(cx: &mut Cx<'_>, edit: Edit) {
    let (n, sent) = match edit {
        Edit::NotReady => return hydrate(cx),
        Edit::Nothing => return,
        Edit::Save(n, sent) => (n, sent),
    };
    cx.stores.changed.insert(Changed::LIBRARY);
    keep_active_game_visible(cx);
    save_library(cx, &sent.clone(), move |cx, _, ok| {
        if cx.stores.library.settle(n, &sent, ok) {
            cx.stores.changed.insert(Changed::LIBRARY);
            keep_active_game_visible(cx);
        }
    });
}

// Shows a game in the sidebar and saves the library.
pub fn show(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.show(id);
    run(cx, edit);
}

// Hides a game from the sidebar and saves the library.
pub fn hide(cx: &mut Cx<'_>, id: GameId) {
    let edit = cx.stores.library.hide(id);
    run(cx, edit);
}

// Moves a game in the sidebar and saves the new order.
pub fn move_to(cx: &mut Cx<'_>, id: GameId, to_index: usize) {
    let edit = cx.stores.library.move_to(id, to_index);
    run(cx, edit);
}

// Finishes first run setup with the picked games and saves the library.
pub fn finish_setup(cx: &mut Cx<'_>, ids: &[GameId]) {
    let edit = cx.stores.library.finish_setup(ids);
    run(cx, edit);
}

// Sets or clears the sidebar order preview and marks the library changed when it did.
pub fn set_preview(cx: &mut Cx<'_>, source: &str, order: Option<Vec<GameId>>) {
    if cx.stores.library.set_preview(source, order) {
        cx.stores.changed.insert(Changed::LIBRARY);
    }
}

// ------------ Tests ------------
// Reads that fail or come back empty, and saves that fail.

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(visible: &[GameId], setup_complete: bool) -> LibraryRead {
        LibraryRead::Saved(LibraryConfig { visible: visible.to_vec(), setup_complete })
    }

    fn setup_open(store: &LibraryStore) -> bool {
        store.hydrated && !store.setup_complete
    }

    fn hydrated_wuwa() -> LibraryStore {
        let mut store = LibraryStore::default();
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), false));
        store
    }

    fn settle(store: &mut LibraryStore, edit: Edit, ok: bool) {
        let Edit::Save(n, sent) = edit else {
            panic!("the change did not save: {edit:?}");
        };
        store.settle(n, &sent, ok);
    }

    #[test]
    fn keeps_waiting_after_a_failed_read_trying_once_more_and_never_opens_setup() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert!(!store.hydrated);
        assert!(!setup_open(&store));
    }

    #[test]
    fn keeps_a_finished_setup_when_a_later_read_fails() {
        let mut store = hydrated_wuwa();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(LibraryRead::Failed, true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
        assert!(!setup_open(&store));
    }

    #[test]
    fn saves_nothing_when_the_library_is_changed_after_a_failed_read() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Failed, false);
        store.take_read(LibraryRead::Failed, true);
        assert_eq!(store.show(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.hide(GameId::Wuwa), Edit::NotReady);
        assert_eq!(store.move_to(GameId::Wuwa, 1), Edit::NotReady);
        assert!(store.visible.is_empty() && !store.setup_complete && !store.hydrated);
    }

    #[test]
    fn uses_the_second_try_when_the_first_read_fails() {
        let mut store = LibraryStore::default();
        assert!(store.take_read(LibraryRead::Failed, false));
        assert!(!store.take_read(saved(&[GameId::Wuwa], true), true));
        assert_eq!((store.visible.as_slice(), store.setup_complete, store.hydrated), (&[GameId::Wuwa][..], true, true));
    }

    #[test]
    fn opens_setup_on_a_first_run_with_nothing_saved() {
        let mut store = LibraryStore::default();
        store.take_read(LibraryRead::Empty, false);
        assert!(setup_open(&store));
    }

    #[test]
    fn put_the_library_back_to_the_last_order_the_backend_took() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.show(GameId::Hsr);
        settle(&mut store, first, true);
        settle(&mut store, second, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn put_the_library_back() {
        let mut store = hydrated_wuwa();
        let edit = store.show(GameId::Zzz);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
        settle(&mut store, edit, false);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa][..], true));
    }

    #[test]
    fn leave_a_newer_library_alone() {
        let mut store = hydrated_wuwa();
        let first = store.show(GameId::Zzz);
        let second = store.hide(GameId::Zzz);
        let third = store.show(GameId::Zzz);
        settle(&mut store, third, true);
        settle(&mut store, second, false);
        settle(&mut store, first, false);
        assert_eq!(store.visible, [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn hiding_keeps_one_game_and_moves_are_clamped() {
        let mut store = hydrated_wuwa();
        assert_eq!(store.hide(GameId::Wuwa), Edit::Nothing);
        store.show(GameId::Zzz);
        store.show(GameId::Hsr);
        assert!(matches!(store.move_to(GameId::Wuwa, 9), Edit::Save(..)));
        assert_eq!(store.visible, [GameId::Zzz, GameId::Hsr, GameId::Wuwa]);
        assert_eq!(store.move_to(GameId::Wuwa, 2), Edit::Nothing);
        assert_eq!(store.move_to(GameId::Gf1, 0), Edit::Nothing);
    }

    #[test]
    fn finishing_setup_keeps_the_game_order_and_shows_every_game_when_none_were_picked() {
        let mut store = LibraryStore::default();
        store.finish_setup(&[GameId::Hsr, GameId::Wuwa]);
        assert_eq!((store.visible.as_slice(), store.setup_complete), (&[GameId::Wuwa, GameId::Hsr][..], true));
        store.finish_setup(&[]);
        assert_eq!(store.visible, GameId::ALL.to_vec());
    }

    #[test]
    fn a_preview_clears_only_for_its_own_source_and_a_save_drops_it() {
        let mut store = hydrated_wuwa();
        assert!(store.set_preview("rail", Some(vec![GameId::Wuwa])));
        assert!(!store.set_preview("settings", None));
        assert!(store.preview.is_some());
        store.show(GameId::Zzz);
        assert_eq!(store.preview, None);
    }
}
