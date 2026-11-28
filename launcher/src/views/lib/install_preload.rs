// ------------ Install Preload ------------
// Loads and keeps everything the install dialog shows, and decodes its pictures at the size it paints them,
// so the dialog opens at once, whole and at its final size instead of filling in and resizing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::image;
use peebify_ui::thread::Ui;
use peebify_ui::window;

use super::hooks::now_ms;
use super::ipc::{get_resource_quality, ResourceQualityInfo};
use super::ipc_games::{
    get_content_packs, get_default_install_path, get_disk_space, get_install_preview, ContentPack, DefaultInstallPath,
    DiskSpace, InstallPreview,
};
use crate::views::app::{Cx, Screens};
use crate::views::components::dialogs::install_modal_side::pictures;
use crate::views::data::games::{game, is_managed, GameId};
use crate::views::store::customization_store;

const FRESH_MS: f64 = 60_000.0;
const USABLE_MS: f64 = 10.0 * 60_000.0;
const FAILED_MS: f64 = 5_000.0;
const OPEN_WAIT: Duration = Duration::from_millis(1000);
const POLL: Duration = Duration::from_millis(16);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallSnapshot {
    pub path: String,
    pub max_root_length: f64,
    pub folder_name: String,
    pub free: f64,
    pub total: f64,
    pub preview: Option<InstallPreview>,
    pub preview_failed: bool,
    pub preview_error: Option<String>,
    pub packs: Option<Vec<ContentPack>>,
    pub packs_failed: bool,
    pub quality: Option<ResourceQualityInfo>,
}

impl InstallSnapshot {
    // Tells whether the size preview or the content packs failed to load.
    fn failed(&self) -> bool {
        self.preview_failed || self.packs_failed
    }
}

// ------------ The Cache ------------
// One entry per game: when its build began and how long that build stays fresh, the last snapshot and when it came
// in, and who waits while a build runs. A failed snapshot is kept only a few seconds.

type Waiter = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, InstallSnapshot)>;

struct Entry {
    at: f64,
    ttl: f64,
    value: Option<InstallSnapshot>,
    value_at: f64,
    waiting: Option<Vec<Waiter>>,
}

#[derive(Default)]
struct Preloads {
    entries: HashMap<GameId, Entry>,
}

impl Preloads {
    // Tells whether the game's last build began recently enough to share instead of starting another.
    fn reusable(&self, id: GameId, now: f64) -> bool {
        self.entries.get(&id).is_some_and(|entry| now - entry.at < entry.ttl)
    }

    // Returns the game's last snapshot while it is still usable, only a few seconds for a failed one.
    fn peek(&self, id: GameId, now: f64) -> Option<&InstallSnapshot> {
        let entry = self.entries.get(&id)?;
        let value = entry.value.as_ref()?;
        let keep = if value.failed() { FAILED_MS } else { USABLE_MS };
        (now - entry.value_at < keep).then_some(value)
    }

    // Starts a new build entry for the game, carrying over its last snapshot and anyone waiting.
    fn begin(&mut self, id: GameId, now: f64) {
        let old = self.entries.remove(&id);
        let (value, value_at, waiting) = match old {
            Some(old) => (old.value, old.value_at, old.waiting.unwrap_or_default()),
            None => (None, 0.0, Vec::new()),
        };
        self.entries.insert(id, Entry { at: now, ttl: FRESH_MS, value, value_at, waiting: Some(waiting) });
    }

    // Queues a caller for the running build, or hands the caller back when no build is running.
    fn wait(&mut self, id: GameId, waiter: Waiter) -> Option<Waiter> {
        match self.entries.get_mut(&id).and_then(|entry| entry.waiting.as_mut()) {
            Some(waiting) => {
                waiting.push(waiter);
                None
            }
            None => Some(waiter),
        }
    }

    // Stores the finished snapshot, shortens a failed one's life, and returns the waiting callers.
    fn finish(&mut self, id: GameId, snapshot: &InstallSnapshot, now: f64) -> Vec<Waiter> {
        let Some(entry) = self.entries.get_mut(&id) else {
            return Vec::new();
        };
        entry.value = Some(snapshot.clone());
        entry.value_at = now;
        if snapshot.failed() {
            entry.ttl = FAILED_MS;
        }
        entry.waiting.take().unwrap_or_default()
    }
}

// ------------ Building ------------
// The four parts load side by side: the default folder then its disk, the quality sizes, the size preview then its
// content packs, and the customization the dialog reads. The snapshot is made once all four are in.

#[derive(Default)]
struct Gather {
    left: u8,
    def: Option<DefaultInstallPath>,
    disk: Option<DiskSpace>,
    quality: Option<ResourceQualityInfo>,
    preview: Option<InstallPreview>,
    preview_error: Option<String>,
    packs: Option<Vec<ContentPack>>,
    packs_failed: bool,
}

impl Gather {
    // Makes the dialog's snapshot from the gathered parts, with empty defaults for missing ones.
    fn snapshot(self) -> InstallSnapshot {
        let def =
            self.def.unwrap_or(DefaultInstallPath { path: String::new(), max_root_length: 0.0, folder_name: None });
        let disk = self.disk.unwrap_or_default();
        InstallSnapshot {
            path: def.path,
            max_root_length: def.max_root_length,
            folder_name: def.folder_name.unwrap_or_default(),
            free: disk.free,
            total: disk.total,
            preview_failed: self.preview.is_none(),
            preview_error: if self.preview.is_some() { None } else { self.preview_error },
            preview: self.preview,
            packs: self.packs,
            packs_failed: self.packs_failed,
            quality: self.quality,
        }
    }
}

type Shared = Rc<RefCell<Gather>>;

// Counts one part as loaded and, after the last one, stores the snapshot and answers every waiter.
fn part_done(cx: &mut Cx<'_>, id: GameId, gather: &Shared) {
    let finished = {
        let mut parts = gather.borrow_mut();
        parts.left = parts.left.saturating_sub(1);
        parts.left == 0
    };
    if !finished {
        return;
    }
    let snapshot = std::mem::take(&mut *gather.borrow_mut()).snapshot();
    let waiters = cx.ui.slot::<Preloads>().finish(id, &snapshot, now_ms());
    for waiter in waiters {
        let snapshot = snapshot.clone();
        cx.after(Duration::ZERO, move |cx, screens| waiter(cx, screens, snapshot));
    }
}

// Starts loading the four parts of the game's install snapshot side by side.
fn build(cx: &mut Cx<'_>, id: GameId) {
    let gather: Shared = Rc::new(RefCell::new(Gather { left: 4, ..Gather::default() }));
    let local = gather.clone();
    get_default_install_path(cx, id, move |cx, _, def| {
        let path = def.as_ref().map(|def| def.path.clone());
        local.borrow_mut().def = def;
        get_disk_space(cx, path.as_deref(), move |cx, _, disk| {
            local.borrow_mut().disk = disk;
            part_done(cx, id, &local);
        });
    });
    let sizes = gather.clone();
    if game(id).resource_quality_choice {
        get_resource_quality(cx, id, true, move |cx, _, info| {
            sizes.borrow_mut().quality = Some(info);
            part_done(cx, id, &sizes);
        });
    } else {
        part_done(cx, id, &sizes);
    }
    let remote = gather.clone();
    get_install_preview(cx, id, move |cx, _, result| {
        let usable = result.preview.filter(|preview| !preview.not_supported);
        {
            let mut parts = remote.borrow_mut();
            parts.preview = usable;
            parts.preview_error = result.error;
        }
        if !game(id).content_pack_choice {
            part_done(cx, id, &remote);
            return;
        }
        get_content_packs(cx, id, move |cx, _, list| {
            if list.supported {
                let mut parts = remote.borrow_mut();
                if list.error {
                    parts.packs_failed = true;
                } else {
                    parts.packs = Some(list.packs);
                }
            }
            part_done(cx, id, &remote);
        });
    });
    if cx.stores.customization.hydrated {
        part_done(cx, id, &gather);
    } else {
        customization_store::hydrate(cx, move |cx, _| part_done(cx, id, &gather));
    }
}

// ------------ Asking ------------
// A fresh build is shared, while a forced or stale one starts again and keeps the last snapshot until it lands.
// A game installed through Steam has no snapshot, so its dialog is ready once its pictures are decoded.

// Hands the game's install snapshot to the caller, sharing a fresh build and skipping unmanaged games.
pub fn preload_install(
    cx: &mut Cx<'_>,
    id: GameId,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallSnapshot) + 'static,
) {
    if !is_managed(id) {
        return;
    }
    let now = now_ms();
    let preloads = cx.ui.slot::<Preloads>();
    if !force && preloads.reusable(id, now) {
        if let Some(then) = preloads.wait(id, Box::new(then)) {
            let ready = preloads.entries.get(&id).and_then(|entry| entry.value.clone()).unwrap_or_default();
            cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, ready));
        }
        return;
    }
    preloads.begin(id, now);
    let _ = preloads.wait(id, Box::new(then));
    build(cx, id);
}

// Decodes the dialog's pictures and starts loading its snapshot, without waiting for either.
pub fn warm_install(cx: &mut Cx<'_>, id: GameId) {
    for (look, area) in pictures(id) {
        image::warm(cx.ui, cx.window, &look, area);
    }
    preload_install(cx, id, false, |_, _, _| {});
}

// Tells whether the install dialog can open whole, with its snapshot in and its pictures decoded.
pub fn install_ready(cx: &mut Cx<'_>, id: GameId) -> bool {
    let scale = window::scale(cx.ui, cx.window);
    let read = !is_managed(id) || peek_install(cx.ui, id).is_some();
    read && pictures(id).iter().all(|(look, _)| image::ready(look, scale))
}

// Returns the game's kept install snapshot while it is still usable, without loading anything.
pub fn peek_install(ui: &mut Ui, id: GameId) -> Option<InstallSnapshot> {
    ui.slot::<Preloads>().peek(id, now_ms()).cloned()
}

// Drops the game's kept snapshot and loads it again along with the dialog's pictures.
pub fn refresh_install(cx: &mut Cx<'_>, id: GameId) {
    cx.ui.slot::<Preloads>().entries.remove(&id);
    warm_install(cx, id);
}

type Opener = Rc<Cell<Option<Box<dyn FnOnce(&mut Cx<'_>, &mut Screens)>>>>;

// Runs the caller once the install dialog is ready to open, or after a second at most.
pub fn when_install_ready(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    warm_install(cx, id);
    if install_ready(cx, id) {
        cx.after(Duration::ZERO, then);
        return;
    }
    let once: Opener = Rc::new(Cell::new(Some(Box::new(then))));
    poll_ready(cx, id, once.clone());
    cx.after(OPEN_WAIT, move |cx, screens| {
        if let Some(then) = once.take() {
            then(cx, screens);
        }
    });
}

// Checks every frame whether the install dialog is ready and runs the caller once it is.
fn poll_ready(cx: &mut Cx<'_>, id: GameId, once: Opener) {
    cx.after(POLL, move |cx, screens| {
        let Some(then) = once.take() else {
            return;
        };
        if install_ready(cx, id) {
            then(cx, screens);
        } else {
            once.set(Some(then));
            poll_ready(cx, id, once);
        }
    });
}

// ------------ Tests ------------
// How long a build stays fresh, how long its snapshot stays usable, and how much shorter a failed one lasts.

#[cfg(test)]
mod tests {
    use super::*;

    const START: f64 = 1_773_565_200_000.0;

    fn good() -> InstallSnapshot {
        InstallSnapshot {
            path: "D:/Games".to_string(),
            preview: Some(InstallPreview::default()),
            ..InstallSnapshot::default()
        }
    }

    fn built(snapshot: &InstallSnapshot) -> Preloads {
        let mut preloads = Preloads::default();
        preloads.begin(GameId::Wuwa, START);
        assert!(preloads.finish(GameId::Wuwa, snapshot, START).is_empty());
        preloads
    }

    #[test]
    fn a_build_is_shared_for_a_minute_and_its_snapshot_used_for_ten() {
        let preloads = built(&good());
        assert!(preloads.reusable(GameId::Wuwa, START + 59_999.0));
        assert!(!preloads.reusable(GameId::Wuwa, START + 60_000.0));
        assert_eq!(preloads.peek(GameId::Wuwa, START + 599_999.0), Some(&good()));
        assert_eq!(preloads.peek(GameId::Wuwa, START + 600_000.0), None);
        assert!(!preloads.reusable(GameId::Zzz, START));
    }

    #[test]
    fn a_failed_snapshot_lasts_five_seconds() {
        let failed = InstallSnapshot { preview_failed: true, ..good() };
        let preloads = built(&failed);
        assert!(preloads.reusable(GameId::Wuwa, START + 4_999.0));
        assert!(!preloads.reusable(GameId::Wuwa, START + 5_000.0));
        assert!(preloads.peek(GameId::Wuwa, START + 4_999.0).is_some());
        assert_eq!(preloads.peek(GameId::Wuwa, START + 5_000.0), None);
    }

    #[test]
    fn a_new_build_keeps_the_last_snapshot_and_its_waiters_until_it_lands() {
        let mut preloads = built(&good());
        preloads.begin(GameId::Wuwa, START + 70_000.0);
        assert!(preloads.wait(GameId::Wuwa, Box::new(|_, _, _| {})).is_none());
        assert_eq!(preloads.peek(GameId::Wuwa, START + 70_000.0), Some(&good()));
        preloads.begin(GameId::Wuwa, START + 71_000.0);
        let newer = InstallSnapshot { free: 5.0, ..good() };
        assert_eq!(preloads.finish(GameId::Wuwa, &newer, START + 72_000.0).len(), 1);
        assert_eq!(preloads.peek(GameId::Wuwa, START + 72_000.0), Some(&newer));
        assert!(preloads.wait(GameId::Wuwa, Box::new(|_, _, _| {})).is_some());
    }

    #[test]
    fn a_snapshot_is_made_from_its_parts() {
        let gather = Gather {
            def: Some(DefaultInstallPath { path: "D:/Games".to_string(), max_root_length: 80.0, folder_name: None }),
            disk: Some(DiskSpace { free: 10.0, total: 20.0, path: None }),
            preview_error: Some("Offline.".to_string()),
            ..Gather::default()
        };
        let snapshot = gather.snapshot();
        assert_eq!((snapshot.path.as_str(), snapshot.max_root_length, snapshot.free), ("D:/Games", 80.0, 10.0));
        assert!(snapshot.preview_failed && snapshot.failed());
        assert_eq!(snapshot.preview_error.as_deref(), Some("Offline."));
        let usable = Gather {
            preview: Some(InstallPreview::default()),
            preview_error: Some("x".to_string()),
            ..Gather::default()
        };
        assert_eq!(usable.snapshot().preview_error, None);
    }
}
