// ------------ Captures Store ------------
// The list of screenshots and clips for the gallery, with its filters, selection, favourites, copying and deleting.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use super::Changed;
use crate::views::app::{Cx, Screens};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc_overlay::{
    copy_captures, delete_capture, list_captures, set_favourite, CaptureList, MediaItem,
};
use crate::views::store::notifications_store::{Notice, NotifType};

const REFRESH_DELAY: Duration = Duration::from_millis(150);
const DELETE_CONCURRENCY: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    All,
    Screenshot,
    Clip,
}

// ------------ The Store ------------
// Only the newest list read lands, keeping just the selections that still exist; a failed read shows its error
// instead of loading forever. Selecting lasts while anything is selected, and a filter change clears the selection.

#[derive(Default)]
pub struct MediaStore {
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub hydrated: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub kind: KindFilter,
    pub game: Option<String>,
    pub favourites: bool,
    pub selected: HashSet<String>,
    pub missed: bool,
    list_token: u64,
    refresh_token: u64,
}

impl MediaStore {
    // Starts a list read, clearing any error, and returns its number so only the newest one lands.
    pub fn begin_load(&mut self) -> u64 {
        self.list_token += 1;
        self.loading = true;
        self.error = None;
        self.list_token
    }

    // Takes the newest list read, or its error, keeping only selections that still exist.
    pub fn loaded(&mut self, token: u64, list: CaptureList) -> bool {
        if token != self.list_token {
            return false;
        }
        self.loading = false;
        self.hydrated = true;
        if !list.ok {
            self.error = Some(list.error.unwrap_or_else(|| t("ipc.captures.readFailed")));
            return true;
        }
        let known: HashSet<&str> = list.items.iter().map(|item| item.path.as_str()).collect();
        self.selected.retain(|path| known.contains(path.as_str()));
        self.items = list.items;
        self.folder = list.folder;
        true
    }

    // Sets the screenshot or clip filter and clears the selection.
    pub fn set_kind(&mut self, kind: KindFilter) {
        self.kind = kind;
        self.selected.clear();
    }

    // Sets the game filter and clears the selection.
    pub fn set_game(&mut self, game: Option<String>) {
        self.game = game;
        self.selected.clear();
    }

    // Turns the favourites filter on or off and clears the selection.
    pub fn set_favourites(&mut self, on: bool) {
        self.favourites = on;
        self.selected.clear();
    }

    // Selects a capture, or unselects it when it was already selected.
    pub fn toggle_selected(&mut self, path: &str) {
        if !self.selected.remove(path) {
            self.selected.insert(path.to_string());
        }
    }

    // Adds several captures to the selection.
    pub fn select_many(&mut self, paths: &[String]) {
        self.selected.extend(paths.iter().cloned());
    }

    // Marks the listed captures as favourites or not in the list.
    pub fn mark(&mut self, paths: &[String], on: bool) {
        for item in self.items.iter_mut().filter(|item| paths.contains(&item.path)) {
            item.favourite = on;
        }
    }
}

// ------------ Favourites And Copying ------------
// A favourite shows at once and the backend keeps it; if it could not, the list is read again. A copy tells how many
// went to the clipboard; a failure tells itself through the action's notice.

// Shows a favourite change at once and saves it, reading the list again if the save failed.
pub fn favour(cx: &mut Cx<'_>, paths: Vec<String>, on: bool) {
    if paths.is_empty() {
        return;
    }
    edit(cx, |media| media.mark(&paths, on));
    set_favourite(cx, &paths, on, |cx, _, saved| {
        if !saved {
            load(cx);
        }
    });
}

// Copies captures to the clipboard and toasts how many went.
pub fn copy(cx: &mut Cx<'_>, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let count = Arg::Number(paths.len() as f64);
    copy_captures(cx, &paths, move |cx, _, copied| {
        if copied {
            let text = tv("gallery.copied.text", &[("count", count)]);
            cx.stores.notifications.toast(Notice::new(NotifType::Success, t("gallery.copied.title"), text), now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// ------------ Deleting ------------
// A few at a time, counting every result; one notification tells what failed, then the list reloads.

pub struct Removal {
    paths: Vec<String>,
    next: usize,
    running: usize,
    deleted: usize,
    error: Option<String>,
}

impl Removal {
    // Starts a removal of the given captures with nothing deleted yet.
    pub fn new(paths: Vec<String>) -> Removal {
        Removal { paths, next: 0, running: 0, deleted: 0, error: None }
    }

    // Hands out the next capture to delete, or none when every one was handed out.
    pub fn take(&mut self) -> Option<String> {
        let path = self.paths.get(self.next)?.clone();
        self.next += 1;
        self.running += 1;
        Some(path)
    }

    // Counts one delete's result, keeping the first error, and tells whether the removal is done.
    pub fn done(&mut self, ok: bool, error: Option<String>) -> bool {
        self.running = self.running.saturating_sub(1);
        if ok {
            self.deleted += 1;
        } else if self.error.is_none() {
            self.error = error;
        }
        self.running == 0 && self.next >= self.paths.len()
    }

    // Returns the notice telling what failed to delete, or none when all were deleted.
    pub fn notice(&self) -> Option<Notice> {
        let failed = self.paths.len() - self.deleted;
        if failed == 0 {
            return None;
        }
        if self.deleted == 0 {
            let text = self.error.clone().unwrap_or_else(|| t("stores.media.noneDeleted"));
            return Some(Notice::new(NotifType::Error, t("stores.media.failedTitle"), text));
        }
        let error = self.error.clone().unwrap_or_else(|| t("stores.media.checkLogs"));
        let vars = [
            ("deleted", Arg::Number(self.deleted as f64)),
            ("failed", Arg::Number(failed as f64)),
            ("error", Arg::Text(error)),
        ];
        Some(Notice::new(NotifType::Warning, t("stores.media.partialTitle"), tv("stores.media.partialText", &vars)))
    }
}

type Removing = Rc<RefCell<(Removal, Option<Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, usize)>>)>>;

// Deletes the next capture, and after the last one posts the notice and reloads the list.
fn delete_next(cx: &mut Cx<'_>, removing: Removing) {
    let Some(path) = removing.borrow_mut().0.take() else {
        return;
    };
    delete_capture(cx, &path, move |cx, _screens, done| {
        let finished = removing.borrow_mut().0.done(done.ok, done.error);
        if !finished {
            return delete_next(cx, removing);
        }
        let (removal, then) = {
            let mut shared = removing.borrow_mut();
            (std::mem::replace(&mut shared.0, Removal::new(Vec::new())), shared.1.take())
        };
        if let Some(notice) = removal.notice() {
            cx.stores.notifications.push(notice, now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        for path in &removal.paths {
            cx.stores.media.selected.remove(path);
        }
        cx.stores.changed.insert(Changed::MEDIA);
        let deleted = removal.deleted;
        load_then(cx, move |cx, screens| {
            if let Some(then) = then {
                then(cx, screens, deleted);
            }
        });
    });
}

// Deletes captures a few at a time, then reloads the list and tells how many were deleted.
pub fn remove(cx: &mut Cx<'_>, paths: Vec<String>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, usize) + 'static) {
    if paths.is_empty() {
        load_then(cx, move |cx, screens| then(cx, screens, 0));
        return;
    }
    let workers = paths.len().min(DELETE_CONCURRENCY);
    let removing: Removing = Rc::new(RefCell::new((Removal::new(paths), Some(Box::new(then)))));
    for _ in 0..workers {
        delete_next(cx, removing.clone());
    }
}

// ------------ Loading ------------
// A delete waits for its reload's answer before it reports back.

// Reads the capture list from the backend.
pub fn load(cx: &mut Cx<'_>) {
    load_then(cx, |_, _| {});
}

// Reads the capture list, then runs the follow-up once the answer is in.
fn load_then(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    let token = cx.stores.media.begin_load();
    cx.stores.changed.insert(Changed::MEDIA);
    list_captures(cx, move |cx, screens, list| {
        if cx.stores.media.loaded(token, list) {
            cx.stores.changed.insert(Changed::MEDIA);
        }
        then(cx, screens);
    });
}

// Reads the capture list again after a short pause, folding quick repeat calls into one.
pub fn refresh(cx: &mut Cx<'_>) {
    cx.stores.media.refresh_token += 1;
    let token = cx.stores.media.refresh_token;
    cx.after(REFRESH_DELAY, move |cx, _| {
        if cx.stores.media.refresh_token == token {
            load(cx);
        }
    });
}

// Changes the captures store and marks the gallery as changed.
pub fn edit(cx: &mut Cx<'_>, change: impl FnOnce(&mut MediaStore)) {
    change(&mut cx.stores.media);
    cx.stores.changed.insert(Changed::MEDIA);
}

// ------------ Tests ------------
// Removing captures a few at a time, a failed load showing its error instead of loading forever, and the selection.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_a_few_at_a_time_and_counts_every_result() {
        let paths: Vec<String> =
            (0..23).map(|i| if i == 5 { "locked.png".to_string() } else { format!("{i}.png") }).collect();
        let mut removal = Removal::new(paths.clone());
        let mut flying: Vec<String> = (0..DELETE_CONCURRENCY).filter_map(|_| removal.take()).collect();
        let mut peak = flying.len();
        let mut finished = false;
        while let Some(path) = flying.pop() {
            let locked = path.contains("locked");
            finished = removal.done(!locked, locked.then(|| "locked".to_string()));
            flying.extend(removal.take());
            peak = peak.max(flying.len());
        }
        assert!(finished);
        assert_eq!(removal.deleted, 22);
        assert!(peak > 1 && peak <= DELETE_CONCURRENCY);
        let notice = removal.notice().unwrap();
        assert_eq!(notice.kind, NotifType::Warning);
        assert_eq!(notice.title, t("stores.media.partialTitle"));
    }

    #[test]
    fn tells_the_first_error_when_nothing_was_deleted_and_nothing_when_all_were() {
        let mut removal = Removal::new(vec!["a.png".to_string()]);
        removal.take();
        removal.done(false, Some("In use.".to_string()));
        let notice = removal.notice().unwrap();
        assert_eq!((notice.kind, notice.text.as_str()), (NotifType::Error, "In use."));
        let mut clean = Removal::new(vec!["b.png".to_string()]);
        clean.take();
        assert!(clean.done(true, None));
        assert!(clean.notice().is_none());
    }

    #[test]
    fn shows_the_error_instead_of_loading_forever_when_the_backend_call_fails() {
        let mut store = MediaStore::default();
        let token = store.begin_load();
        let failed = CaptureList { ok: false, error: Some("Backend gone.".to_string()), ..CaptureList::default() };
        assert!(store.loaded(token, failed));
        assert!(store.hydrated && !store.loading);
        assert_eq!(store.error.as_deref(), Some("Backend gone."));
    }

    #[test]
    fn only_the_newest_load_lands_and_keeps_the_selections_that_still_exist() {
        let mut store = MediaStore::default();
        store.select_many(&["a.png".to_string(), "gone.png".to_string()]);
        let old = store.begin_load();
        let new = store.begin_load();
        let item = |path: &str| MediaItem {
            path: path.to_string(),
            kind: Default::default(),
            game_id: None,
            name: String::new(),
            size_bytes: 0.0,
            taken_at: 0.0,
            thumb_path: None,
            favourite: false,
            duration_ms: None,
        };
        let list = CaptureList { ok: true, items: vec![item("a.png")], folder: "C:/Shots".to_string(), error: None };
        assert!(!store.loaded(old, list.clone()));
        assert!(store.loaded(new, list));
        assert_eq!(store.selected.iter().collect::<Vec<_>>(), ["a.png"]);
        store.set_kind(KindFilter::Clip);
        assert!(store.selected.is_empty());
        store.toggle_selected("a.png");
        store.toggle_selected("a.png");
        assert!(store.selected.is_empty());
        store.select_many(&["a.png".to_string()]);
        store.set_favourites(true);
        assert!(store.selected.is_empty() && store.favourites);
        store.select_many(&["a.png".to_string()]);
        store.set_game(Some("wuwa".to_string()));
        assert!(store.selected.is_empty());
        store.mark(&["a.png".to_string(), "gone.png".to_string()], true);
        assert!(store.items[0].favourite);
    }
}
