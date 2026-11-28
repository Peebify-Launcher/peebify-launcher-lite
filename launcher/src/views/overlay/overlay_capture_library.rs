// ------------ Overlay Capture Library ------------
// The right card of the overlay's Capture section: this session's captures of the game, or every capture.
// Newest first in the gallery's tiles, paged as the end nears; Delete asks by being pressed twice.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::Event;
use peebify_ui::look::{Columns, Content, Display, Style};
use peebify_ui::scene::NodeId;

use super::overlay_app::PanelProps;
use super::overlay_chrome::{heading, text, title, Card};
use crate::views::app::Cx;
use crate::views::components::gallery::media::{fallback, AutoClear, MediaTile, ScrollWatch, TileFacts, TileOut};
use crate::views::components::gallery::media_viewer::{self, MediaViewer, ViewerOut};
use crate::views::components::ui::controls::{SegmentProps, SegmentedControl};
use crate::views::components::ui::{flow, label};
use crate::views::data::games::GameId;
use crate::views::lib::i18n::t;
use crate::views::lib::ipc::MediaSlice;
use crate::views::lib::ipc_overlay::{delete_capture, MediaItem};
use crate::views::store::{media_store, Changed};
use crate::views::theme::{self, white};

pub const PAGE: usize = 60;
const NEAR_MORE: f32 = 500.0;
const ARMED_FOR: Duration = Duration::from_secs(3);
const TILE_LEAST: f32 = 180.0;
const TILE_GAP: f32 = 12.0;

// Returns the store changes the capture library redraws on.
pub fn reads() -> Changed {
    Changed::MEDIA | Changed::CUSTOMIZATION | Changed::LANGUAGE | media_viewer::reads()
}

// ------------ Rules ------------
// Which captures each switch position lets through (this game's since its session started, or all of them), the page
// that holds the viewed one, and the capture shown after the viewed one is deleted.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Session,
    All,
}

const SCOPES: [(Scope, &str, &str); 2] =
    [(Scope::Session, "session", "overlay.captures.session"), (Scope::All, "all", "overlay.captures.all")];

// Returns every capture, or only this game's taken since its session started.
pub fn in_scope(items: &[MediaItem], scope: Scope, game: GameId, started_ms: Option<f64>) -> Vec<MediaItem> {
    let ours = |item: &&MediaItem| {
        item.game_id.as_deref() == Some(game.as_str()) && started_ms.is_none_or(|started| item.taken_at >= started)
    };
    match scope {
        Scope::All => items.to_vec(),
        Scope::Session => items.iter().filter(ours).cloned().collect(),
    }
}

// Returns a page limit large enough to include the viewed capture.
pub fn limit_for(shown: &[MediaItem], viewing: &str, limit: usize) -> usize {
    match shown.iter().position(|item| item.path == viewing) {
        Some(at) if at >= limit => (at / PAGE + 1) * PAGE,
        _ => limit,
    }
}

// Returns the capture to show after one is deleted, its neighbour when there is one.
pub fn after_delete(order: &[MediaItem], path: &str) -> Option<String> {
    let at = order.iter().position(|item| item.path == path);
    let near = at.and_then(|at| order.get(at + 1).or_else(|| at.checked_sub(1).and_then(|before| order.get(before))));
    near.or_else(|| order.iter().find(|item| item.path != path)).map(|item| item.path.clone())
}

// Returns the tile grid's style, hidden when there is nothing to show.
fn grid_style(shown: bool) -> Style {
    let display = if shown { Display::Grid } else { Display::None };
    Style { display, columns: Columns::Fill { min: TILE_LEAST }, gap: (TILE_GAP, TILE_GAP), ..flow() }
}

// ------------ The Library ------------
// The captures store reloads on a new or deleted capture, and the viewer takes every event first.
// A failed delete goes to the section's notice, or into the viewer while it is open.

#[derive(Default)]
struct Answers {
    deleted: Vec<(String, Option<String>)>,
}

pub struct CaptureLibrary {
    title: NodeId,
    scopes: SegmentedControl,
    empty: NodeId,
    grid: NodeId,
    scroller: NodeId,
    tiles: Vec<MediaTile>,
    scope: Scope,
    game: GameId,
    started_ms: Option<f64>,
    limit: usize,
    shown: Vec<MediaItem>,
    viewer: Option<MediaViewer>,
    viewing: Option<String>,
    viewed: usize,
    armed: AutoClear<String>,
    watch: ScrollWatch,
    answers: Rc<RefCell<Answers>>,
}

impl CaptureLibrary {
    // Plants the card's title, scope switch, empty line and tile grid for the game's session.
    pub fn plant(cx: &mut Cx, card: Card, props: &PanelProps) -> Option<CaptureLibrary> {
        let scene = cx.scene()?;
        let title = heading(scene, card.head);
        let empty = text(scene, card.body, label("", theme::sans(13.0, 400), white(0.55)));
        let grid = scene.add(card.body, Content::Group);
        scene.set_style(grid, grid_style(false));
        scene.watch_size(grid, true);
        let scopes = SegmentedControl::plant(cx, card.head, SegmentProps::default());
        let mut library = CaptureLibrary {
            title,
            scopes,
            empty,
            grid,
            scroller: card.scroll,
            tiles: Vec::new(),
            scope: Scope::Session,
            game: props.game,
            started_ms: props.started_ms,
            limit: PAGE,
            shown: Vec::new(),
            viewer: None,
            viewing: None,
            viewed: 0,
            armed: AutoClear::default(),
            watch: ScrollWatch::default(),
            answers: Rc::default(),
        };
        library.dress(cx);
        Some(library)
    }

    // Starts again from the first page when the game or its session start changes.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        if (props.game, props.started_ms) == (self.game, self.started_ms) {
            return;
        }
        (self.game, self.started_ms, self.limit) = (props.game, props.started_ms, PAGE);
        self.dress(cx);
    }

    // Applies finished deletes and redraws on store changes, returning a delete error for the notice.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) -> Option<String> {
        let answers = self.answers.try_borrow_mut().map(|mut kept| std::mem::take(&mut *kept)).unwrap_or_default();
        let mut failed = None;
        for (path, error) in answers.deleted {
            failed = self.deleted_one(cx, path, error).or(failed);
        }
        if changed.meets(reads()) {
            self.dress(cx);
        }
        failed
    }

    // Stops the scroll watch and removes the viewer, the tiles and the scope switch.
    pub fn remove(mut self, cx: &mut Cx) {
        self.watch.stop(cx);
        self.close_viewer(cx);
        for tile in self.tiles.drain(..) {
            tile.remove(cx);
        }
        self.scopes.remove(cx);
    }

    // Handles a delete's answer, moving the viewer on or returning the error when no viewer can show it.
    fn deleted_one(&mut self, cx: &mut Cx, path: String, error: Option<String>) -> Option<String> {
        if let Some(error) = error {
            if self.viewing.is_none() {
                return Some(error);
            }
            if let Some(viewer) = self.viewer.as_mut() {
                viewer.tell(cx, Some(error));
            }
            return None;
        }
        if self.viewing.as_deref() == Some(path.as_str()) {
            self.viewing = after_delete(&self.shown, &path);
            if self.viewing.is_none() {
                self.close_viewer(cx);
            }
        }
        media_store::load(cx);
        None
    }

    // ------------ Drawing ------------

    // Redraws the switch, empty line and visible tiles from the captures in scope, then the viewer.
    fn dress(&mut self, cx: &mut Cx) {
        self.shown = in_scope(&cx.stores.media.items, self.scope, self.game, self.started_ms);
        if let Some(viewing) = self.viewing.as_deref() {
            self.limit = limit_for(&self.shown, viewing, self.limit);
        }
        let paged: Vec<MediaItem> = self.shown.iter().take(self.limit).cloned().collect();
        let icons = cx.stores.customization.game_icons.clone();
        let options = SCOPES.iter().map(|(_, value, key)| (value.to_string(), t(key))).collect();
        let value = SCOPES.iter().find(|(scope, ..)| *scope == self.scope).map_or("", |(_, value, _)| value);
        let aria = Some(t("overlay.captures.which"));
        self.scopes.set(cx, SegmentProps { options, value: value.to_string(), aria, ..SegmentProps::default() });
        let none = self.shown.is_empty();
        if let Some(scene) = cx.scene() {
            title(scene, self.title, &t("common.captures"));
            let empty = label(&t("overlay.captures.empty"), theme::sans(13.0, 400), white(0.55));
            scene.set_content(self.empty, Content::Text(empty));
            scene.set_style(self.empty, Style { display: if none { Display::Flex } else { Display::None }, ..flow() });
            scene.set_style(self.grid, grid_style(!none));
        }
        self.sync(cx, &paged, &icons);
        let armed = self.armed.get().cloned();
        for (tile, item) in self.tiles.iter_mut().zip(&paged) {
            let facts = TileFacts {
                selecting: false,
                selected: false,
                favourite: item.favourite,
                length: item.duration_ms,
                deleting: Some(armed.as_deref() == Some(item.path.as_str())),
            };
            tile.shade(cx, facts, &icons);
        }
        self.dress_viewer(cx);
        self.watch.wake(cx);
    }

    // Keeps the tiles in step with the shown captures, reusing existing ones and putting them in order.
    fn sync(&mut self, cx: &mut Cx, items: &[MediaItem], icons: &HashMap<GameId, MediaSlice>) {
        let mut kept = std::mem::take(&mut self.tiles);
        for item in items {
            let found = kept.iter().position(|tile| tile.path == item.path).map(|at| kept.swap_remove(at));
            if let Some(tile) = found.or_else(|| MediaTile::plant(cx, self.grid, item, icons, true)) {
                self.tiles.push(tile);
            }
        }
        for gone in kept {
            gone.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            for (at, tile) in self.tiles.iter().enumerate() {
                scene.reorder(tile.node(), at);
            }
        }
    }

    // Points the open viewer at the viewed capture or its fallback, closing it when none is left.
    fn dress_viewer(&mut self, cx: &mut Cx) {
        let Some(viewing) = self.viewing.clone() else {
            return;
        };
        let (path, viewed) = fallback(&self.shown, &viewing, self.viewed);
        self.viewed = viewed;
        match path {
            Some(path) => self.show(cx, path),
            None => self.close_viewer(cx),
        }
    }

    // ------------ The Viewer ------------

    // Shows a capture in the viewer, opening the viewer when it is not open yet.
    fn show(&mut self, cx: &mut Cx, path: String) {
        if let Some(at) = self.shown.iter().position(|item| item.path == path) {
            self.viewed = at;
        }
        let out = match self.viewer.as_mut() {
            Some(viewer) => viewer.set(cx, &self.shown, &path),
            None => {
                self.viewer = MediaViewer::open(cx, true, &self.shown, &path);
                None
            }
        };
        self.viewing = Some(path);
        if let Some(out) = out {
            self.viewer_out(cx, out);
        }
    }

    // Acts on what the viewer asked for: another capture, closing, or a delete.
    fn viewer_out(&mut self, cx: &mut Cx, out: ViewerOut) {
        match out {
            ViewerOut::Path(path) => self.open(cx, path),
            ViewerOut::Close => self.close_viewer(cx),
            ViewerOut::Delete(path) => self.delete(cx, path),
        }
    }

    // Makes a capture the viewed one and redraws so the viewer shows it.
    fn open(&mut self, cx: &mut Cx, path: String) {
        self.viewing = Some(path);
        self.dress(cx);
    }

    // Closes the viewer and forgets which capture was viewed.
    fn close_viewer(&mut self, cx: &mut Cx) {
        self.viewing = None;
        if let Some(viewer) = self.viewer.take() {
            viewer.remove(cx);
        }
    }

    // Asks the backend to delete a capture, keeping the answer for the next update.
    fn delete(&mut self, cx: &mut Cx, path: String) {
        let answers = self.answers.clone();
        delete_capture(cx, &path.clone(), move |cx, _, done| {
            let error = (!done.ok).then(|| done.error.unwrap_or_else(|| t("ipc.captures.deleteFailed")));
            if let Ok(mut kept) = answers.try_borrow_mut() {
                kept.deleted.push((path, error));
            }
            cx.stores.changed.insert(Changed::MEDIA);
        });
    }

    // Arms Delete on a tile for a few seconds, deleting the capture on a second press.
    fn ask_delete(&mut self, cx: &mut Cx, path: String) {
        if self.armed.get() == Some(&path) {
            self.armed.set(cx, None, ARMED_FOR);
            self.delete(cx, path);
        } else {
            self.armed.set(cx, Some(path), ARMED_FOR);
        }
        self.dress(cx);
    }

    // ------------ Input ------------
    // Tile pictures come as the card scrolls them near, and the next page once its end is near; the switch changes
    // which captures show and starts again from the first page.

    // Handles the viewer, tile presses, the scope switch and scrolling, telling whether the event was taken.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(out) = self.viewer.as_mut().and_then(|viewer| viewer.event(cx, event)) {
            self.viewer_out(cx, out);
            return true;
        }
        if self.armed.event(event) {
            self.dress(cx);
            return true;
        }
        match event {
            Event::Frame(_) => {
                if self.watch.frame(cx, self.scroller) {
                    self.scan(cx);
                }
                return false;
            }
            Event::Wheel { .. } | Event::Focus { keyboard: true, .. } => self.watch.wake(cx),
            Event::Sized { node, .. } if *node == self.grid => self.watch.wake(cx),
            _ => {}
        }
        if let Some(value) = self.scopes.event(cx, event) {
            let picked = SCOPES.iter().find(|(_, known, _)| *known == value).map(|(scope, ..)| *scope);
            if let Some(scope) = picked.filter(|scope| *scope != self.scope) {
                (self.scope, self.limit) = (scope, PAGE);
                self.dress(cx);
            }
            return true;
        }
        let pressed = self.tiles.iter_mut().find_map(|tile| tile.event(cx, event).map(|out| (tile.path.clone(), out)));
        match pressed {
            Some((path, TileOut::Open(_))) => self.open(cx, path),
            Some((path, TileOut::Copy)) => media_store::copy(cx, vec![path]),
            Some((path, TileOut::Favourite)) => {
                let on = !self.shown.iter().any(|item| item.path == path && item.favourite);
                media_store::favour(cx, vec![path], on);
            }
            Some((path, TileOut::Delete)) => self.ask_delete(cx, path),
            Some((_, TileOut::Tick(_))) | None => return false,
        }
        true
    }

    // Loads pictures of tiles scrolled near and adds the next page when the grid's end is close.
    fn scan(&mut self, cx: &mut Cx) {
        let Some(view) = cx.scene().and_then(|scene| scene.bounds(self.scroller)) else {
            return;
        };
        for tile in &mut self.tiles {
            tile.reveal(cx, view);
        }
        let end = cx.scene().and_then(|scene| scene.bounds(self.grid));
        let near_end = end.is_some_and(|at| at.y + at.h <= view.y + view.h + NEAR_MORE);
        if near_end && self.shown.len() > self.limit {
            self.limit += PAGE;
            self.dress(cx);
        }
    }
}

// ------------ Tests ------------
// Which captures each switch position shows, the page that holds the viewed capture and the capture shown after a
// delete.

#[cfg(test)]
mod tests;
