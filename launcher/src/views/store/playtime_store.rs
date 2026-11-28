// ------------ Playtime Store ------------
// Playtime totals and sessions from the backend. Refreshes about once a minute while a game runs and a screen that
// shows it is up.

use std::time::Duration;

use super::Changed;
use crate::views::app::Cx;
use crate::views::lib::ipc::{get_playtime, PlaytimeData};

const LIVE_REFRESH: Duration = Duration::from_secs(60);

// ------------ The Store ------------
// `epoch` counts full refreshes so charts can replay their entrance; the first read runs once however many ask.

#[derive(Default)]
pub struct PlaytimeStore {
    pub data: PlaytimeData,
    pub hydrated: bool,
    pub epoch: u32,
    inflight: bool,
    watchers: u32,
    live: Option<u64>,
    lives: u64,
}

impl PlaytimeStore {
    // Stores fresh playtime data and bumps the epoch when charts should replay their entrance.
    pub fn apply(&mut self, data: PlaytimeData, reset: bool) {
        self.data = data;
        self.hydrated = true;
        if reset {
            self.epoch += 1;
        }
    }

    // Tells whether the live refresh should run: a screen watches, a game runs and power is full.
    fn live_wanted(&self, running: bool, suspended: bool) -> bool {
        self.watchers > 0 && running && !suspended
    }
}

// Reads playtime from the backend, bumping the epoch when it is a full refresh.
fn read(cx: &mut Cx<'_>, reset: bool) {
    get_playtime(cx, move |cx, _, data| {
        cx.stores.playtime.apply(data, reset);
        cx.stores.changed.insert(Changed::PLAYTIME);
    });
}

// Reads playtime for the first time, once however many screens ask at once.
pub fn hydrate(cx: &mut Cx<'_>) {
    if std::mem::replace(&mut cx.stores.playtime.inflight, true) {
        return;
    }
    get_playtime(cx, |cx, _, data| {
        cx.stores.playtime.inflight = false;
        cx.stores.playtime.apply(data, false);
        cx.stores.changed.insert(Changed::PLAYTIME);
    });
}

// Reads playtime again and lets charts replay their entrance.
pub fn refresh(cx: &mut Cx<'_>) {
    read(cx, true);
}

// Reads playtime again quietly, without replaying chart entrances.
pub fn update(cx: &mut Cx<'_>) {
    read(cx, false);
}

// ------------ Live Refresh ------------
// While a screen watches, a game runs and power is full, playtime refreshes at once, for each screen that joins, and
// every minute. Whoever sees the games or power state change calls `sync_live`.

// Adds or removes a watching screen, reading at once when one joins a running live refresh.
pub fn watch_live(cx: &mut Cx<'_>, on: bool) {
    let playtime = &mut cx.stores.playtime;
    let already_live = playtime.live.is_some();
    playtime.watchers = if on { playtime.watchers + 1 } else { playtime.watchers.saturating_sub(1) };
    sync_live(cx);
    if on && already_live && cx.stores.playtime.live.is_some() {
        update(cx);
    }
}

// Starts or stops the minute by minute refresh to match the watchers, running games and power state.
pub fn sync_live(cx: &mut Cx<'_>) {
    let (running, suspended) = (!cx.stores.games.running.is_empty(), cx.stores.ui.power_save);
    let playtime = &mut cx.stores.playtime;
    let wanted = playtime.live_wanted(running, suspended);
    if wanted == playtime.live.is_some() {
        return;
    }
    if !wanted {
        playtime.live = None;
        return;
    }
    playtime.lives += 1;
    let run = playtime.lives;
    playtime.live = Some(run);
    live_tick(cx, run);
}

// Reads playtime and schedules the next tick, stopping once a newer live run took over.
fn live_tick(cx: &mut Cx<'_>, run: u64) {
    if cx.stores.playtime.live != Some(run) {
        return;
    }
    update(cx);
    cx.after(LIVE_REFRESH, move |cx, _| live_tick(cx, run));
}

// ------------ Tests ------------
// A refresh bumps the epoch and an update does not, and the live refresh needs a watcher, a running game and a
// window that is not saving power.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refresh_bumps_the_epoch_and_an_update_does_not() {
        let mut store = PlaytimeStore::default();
        store.apply(PlaytimeData::default(), false);
        assert!(store.hydrated && store.epoch == 0);
        store.apply(PlaytimeData::default(), true);
        assert_eq!(store.epoch, 1);
    }

    #[test]
    fn the_live_refresh_needs_a_watcher_a_running_game_and_full_power() {
        let mut store = PlaytimeStore::default();
        assert!(!store.live_wanted(true, false));
        store.watchers = 1;
        assert!(store.live_wanted(true, false));
        assert!(!store.live_wanted(false, false));
        assert!(!store.live_wanted(true, true));
    }
}
