// ------------ Capture Viewer ------------
// The full-size capture viewer, which the overlay's Captures tab opens too with its own error strip. Its Delete
// button that asks first is in media_viewer/buttons.rs, the row of nearby captures in media_viewer/filmstrip.rs.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use peebify_ui::event::{Access, Event, Hit, Input, Key, LayerId, Role, TrapId};
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::TextLook;
use peebify_ui::thread::Ui;
use peebify_ui::{focus, frame, window, Color};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_LEFT, VK_RIGHT};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::app::{Cx, Screens};
use crate::views::components::layout::window_controls;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{flow, label, plain_text, plant_icon, plate, Icon, Ink};
use crate::views::data::games::{game_meta, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::format::{fmt_bytes, fmt_date_time, fmt_duration};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ARROW_LEFT, CHEVRON_LEFT, CHEVRON_RIGHT, COPY, FOLDER_OPEN, IMAGE, TRASH_2};
use crate::views::lib::ipc_overlay::{reveal_capture, CaptureDone, MediaItem, MediaKind};
use crate::views::store::{media_store, Changed};
use crate::views::theme::{self, white, CLEAR, DANGER_SOFT, JOB_ICON, RADIUS_TILE, RADIUS_UI, Z_VIEWER};
use super::media::FavButton;
use super::media::{absolute, drop_node, group, one_line, put, tile_picture, AutoClear, ClipOut, ClipPlayer};

mod buttons;
mod filmstrip;
mod strip;

use buttons::delete_look;
pub(super) use buttons::DeleteButton;
use filmstrip::Filmstrip;
use strip::Strip;

const MEDIA_PAD: Edges<f32> = Edges { top: 4.0, right: 76.0, bottom: 8.0, left: 76.0 };
const FRAME_RADIUS: f32 = 10.0;
const NOTICE_FOR: Duration = Duration::from_secs(5);
const ARMED_FOR: Duration = Duration::from_secs(3);
const BACKGROUND: Color = Color { r: 7, g: 7, b: 11, a: 1.0 };
const ARROW_FILL: Color = Color { r: 18, g: 18, b: 22, a: 0.7 };
const WARM_AFTER: Duration = Duration::from_millis(250);
const WARMED: [(usize, bool); 3] = [(1, true), (1, false), (2, true)];
const F_KEY: u16 = 0x46;
const C_KEY: u16 = 0x43;

// Returns the store changes the viewer updates for.
pub fn reads() -> Changed {
    let shown = Changed::MEDIA | Changed::OVERLAY | Changed::UI | Changed::LANGUAGE;
    shown | Changed::SETTINGS | Changed::CUSTOMIZATION
}

// Returns a layout that fills its parent edge to edge.
fn filled() -> Style {
    absolute(Edges::all(Dim::Px(0.0)))
}

// ------------ Rules ------------
// Where the shown capture sits, which neighbours are decoded ahead, and the sizes its frame and picture take.
// Neighbours wrap around, and a picture is never drawn larger than its own size.

#[derive(Clone, Debug, PartialEq)]
struct Place {
    index: usize,
    total: usize,
    item: MediaItem,
    prev: String,
    next: String,
    after_delete: Option<String>,
}

// Finds where a capture sits in the list, with its wrapping neighbours and the one to show after a delete.
fn place_of(items: &[MediaItem], path: &str) -> Option<Place> {
    let index = items.iter().position(|item| item.path == path).unwrap_or(0);
    let item = items.get(index)?.clone();
    let total = items.len();
    let at = |at: usize| items.get(at % total).map_or_else(String::new, |item| item.path.clone());
    let after = items.get(index + 1).or_else(|| index.checked_sub(1).and_then(|before| items.get(before)));
    Some(Place {
        index,
        total,
        item,
        prev: at(index + total - 1),
        next: at(index + 1),
        after_delete: after.map(|item| item.path.clone()),
    })
}

// Fits a picture inside the room, never larger than its own size.
fn fit(natural: (u32, u32), room: (f32, f32)) -> (f32, f32) {
    let (w, h) = (natural.0.max(1) as f32, natural.1.max(1) as f32);
    let k = (room.0.max(0.0) / w).min(room.1.max(0.0) / h).min(1.0);
    (w * k, h * k)
}

// Lists the neighbours to decode ahead, the next two the way the viewer stepped, then the one behind.
fn warm_order(total: usize, index: usize, forward: bool) -> Vec<usize> {
    let mut order = Vec::new();
    if total < 2 {
        return order;
    }
    for (by, ahead) in WARMED {
        let at = if ahead == forward { (index + by) % total } else { (index + total - by % total) % total };
        if at != index && !order.contains(&at) {
            order.push(at);
        }
    }
    order
}

// Returns the frame's size from the picture, else the poster stretched to the room, else the room.
fn frame_size(natural: Option<(u32, u32)>, poster: Option<(u32, u32)>, room: (f32, f32)) -> (f32, f32) {
    match (natural, poster) {
        (Some(natural), _) => fit(natural, room),
        (None, Some((w, h))) => {
            let (w, h) = (w.max(1) as f32, h.max(1) as f32);
            let k = (room.0.max(0.0) / w).min(room.1.max(0.0) / h);
            (w * k, h * k)
        }
        (None, None) => room,
    }
}

// Returns the box a picture is decoded for, its own size when it fits and the room otherwise.
fn picture_box(natural: Option<(u32, u32)>, room: (f32, f32)) -> (f32, f32) {
    match natural {
        Some((w, h)) if w as f32 <= room.0 && h as f32 <= room.1 => (w as f32, h as f32),
        _ => room,
    }
}

// Returns the contain-fit look of the full-size picture.
fn picture_look(path: PathBuf) -> ImageLook {
    ImageLook { fit: Fit::Contain, ..ImageLook::of(Source::File(path)) }
}

// Returns a capture's tile picture as a poster, or nothing when that would be the full file itself.
fn poster_of(ui: &mut Ui, item: &MediaItem) -> Option<ImageLook> {
    let source = tile_picture(ui, item).filter(|source| *source != Source::File(PathBuf::from(&item.path)))?;
    Some(ImageLook { fit: Fit::Cover, ..ImageLook::of(source) })
}

// Builds the line under the game's name from the date, resolution, length and size, joined by dots.
fn details(taken: &str, natural: Option<(u32, u32)>, length: Option<f64>, size: f64) -> String {
    let resolution = natural.map_or_else(String::new, |(w, h)| format!("{w} × {h}"));
    let size = if size > 0.0 { fmt_bytes(size) } else { String::new() };
    let parts = [taken.to_string(), resolution, fmt_duration(length), size];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

// ------------ Answers ------------
// What a backend reply leaves for the viewer or a Delete button that asked, keyed by the asker's number: a delete
// that started, how many files one deleted, and the error a reveal gave. Each lands with the media bit.

#[derive(Default)]
struct Answers {
    last: u64,
    started: HashSet<u64>,
    deleted: HashMap<u64, usize>,
    failed: HashMap<u64, (String, String)>,
}

// Returns a fresh number that keys a viewer or Delete button's backend replies.
fn ask(cx: &mut Cx) -> u64 {
    let answers = cx.ui.slot::<Answers>();
    answers.last = answers.last.wrapping_add(1).max(1);
    answers.last
}

// Drops every reply kept for the given number.
fn forget(cx: &mut Cx, token: u64) {
    let answers = cx.ui.slot::<Answers>();
    answers.started.remove(&token);
    answers.deleted.remove(&token);
    answers.failed.remove(&token);
}

// Starts deleting the captures and records the start and how many were deleted under the given number.
fn start_delete(cx: &mut Cx, token: u64, paths: Vec<String>) {
    cx.ui.slot::<Answers>().started.insert(token);
    cx.stores.changed.insert(Changed::MEDIA);
    media_store::remove(cx, paths, move |cx, _, deleted| {
        cx.ui.slot::<Answers>().deleted.insert(token, deleted);
        cx.stores.changed.insert(Changed::MEDIA);
    });
}

// ------------ The Viewer ------------
// A near-black dialog over everything: header actions, the picture or clip, wrapping arrows and the filmstrip.
// The overlay's viewer shows errors in place, takes a Delete pressed twice, and closes along with the overlay.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerOut {
    Path(String),
    Close,
    Delete(String),
}

enum Remover {
    Confirm(DeleteButton),
    Twice(IconButton),
}

enum Media {
    Picture(NodeId),
    Broken(NodeId),
    Clip(ClipPlayer),
}

struct Head {
    back: IconButton,
    icon: Option<(NodeId, NodeId, GameId, Option<Source>)>,
    title: NodeId,
    line: NodeId,
    notice: Option<NodeId>,
    position: NodeId,
    favourite: FavButton,
    copy: IconButton,
    reveal: IconButton,
    remover: Remover,
}

struct Warming {
    items: Vec<MediaItem>,
    forward: bool,
    timer: Option<u32>,
}

pub struct MediaViewer {
    overlay: bool,
    layer: LayerId,
    trap: Option<TrapId>,
    root: NodeId,
    header: NodeId,
    head: Head,
    area: NodeId,
    frame: NodeId,
    arrows: Option<[(NodeId, IconButton); 2]>,
    film: Filmstrip,
    media: Option<Media>,
    place: Option<Place>,
    natural: Option<(u32, u32)>,
    duration: Option<u32>,
    room: (f32, f32),
    poster: Option<(NodeId, Option<(u32, u32)>)>,
    warming: Warming,
    notice: AutoClear<(String, String)>,
    failed: AutoClear<String>,
    strip: Option<Strip>,
    armed: AutoClear<String>,
    token: u64,
    shown: bool,
}

// Builds the props of an icon button with an empty tooltip.
fn quiet(label: String, shape: &'static [&'static str], size: f32, look: IconLook) -> IconButtonProps {
    let icon = Some(Icon { shape, size, spin: false });
    IconButtonProps { label, tip: Some(String::new()), icon, look, ..IconButtonProps::default() }
}

// Returns the look of the header's icon buttons.
fn header_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 34.0, radius: RADIUS_TILE, fill: CLEAR, hover_fill: white(0.1), ink, press_scale: None }
}

// Builds the props of a header button with a label and icon.
fn header_props(label: String, shape: &'static [&'static str]) -> IconButtonProps {
    let icon = Some(Icon { shape, size: 16.0, spin: false });
    IconButtonProps { label, icon, look: header_look(), ..IconButtonProps::default() }
}

// Builds the props of the overlay's Delete button, red and asking to confirm while armed.
fn twice_props(armed: bool) -> IconButtonProps {
    let label = if armed { t("overlay.viewer.deleteConfirm") } else { t("common.delete") };
    let look = if armed { IconLook { ink: Ink::fixed(DANGER_SOFT), ..delete_look() } } else { delete_look() };
    IconButtonProps { look, ..header_props(label, TRASH_2) }
}

// Builds the props of the previous or next arrow.
fn arrow_props(left: bool) -> IconButtonProps {
    let look = IconLook { side: 38.0, radius: 19.0, fill: CLEAR, hover_fill: white(0.1), ..header_look() };
    let look = IconLook { ink: Ink::fixed(white(1.0)), ..look };
    let (label, shape) =
        if left { (t("gallery.viewer.previous"), CHEVRON_LEFT) } else { (t("common.next"), CHEVRON_RIGHT) };
    quiet(label, shape, 18.0, look)
}

// Adds a text node that may shrink below its content.
fn text(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    put(scene, parent, plain_text(), Style { min: (Dim::Px(0.0), Dim::Auto), ..style })
}

// Returns a layout with a small gap above, for lines under the title.
fn below() -> Style {
    Style { margin: Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() }
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Makes a text with even-width digits.
fn tabular(text: &str, size: f32, weight: u16, color: Color) -> Content {
    Content::Text(TextLook { tabular: true, ..label(text, theme::sans(size, weight), color) })
}

impl MediaViewer {
    // Opens the viewer as a full-window dialog on the given capture and traps the focus in it.
    pub fn open(cx: &mut Cx, overlay: bool, items: &[MediaItem], path: &str) -> Option<MediaViewer> {
        let token = ask(cx);
        let shown = cx.stores.overlay.shown;
        let scene = cx.scene()?;
        let (layer, whole) = layer::open_layer(scene, Z_VIEWER, Dismiss { escape: true, ..Dismiss::default() });
        scene.set_style(whole, filled());
        let root = scene.add(whole, Content::Box(plate(BACKGROUND, None, 0.0)));
        scene.set_style(root, Style { direction: Direction::Column, ..filled() });
        scene.set_input(root, Input { hit: Hit::Box, ..Input::default() });
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 14.0 };
        let row = Style { direction: Direction::Row, align: Align::Center, shrink: 0.0, ..flow() };
        let header = group(scene, root, Style { gap: (12.0, 0.0), padding, ..row.clone() });
        scene.watch_size(header, !overlay);
        let back_at = group(scene, header, Style { shrink: 0.0, ..flow() });
        let column = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        let titles = group(scene, header, column);
        let (title, line) = (text(scene, titles, flow()), text(scene, titles, below()));
        let notice = overlay.then(|| text(scene, titles, below()));
        let margin = Edges { right: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        let position = text(scene, header, Style { margin, shrink: 0.0, ..flow() });
        let actions = group(scene, header, Style { gap: (2.0, 0.0), ..row.clone() });
        let (centre, least) = (Align::Center, (Dim::Px(0.0), Dim::Px(0.0)));
        let fill = Style { align: centre, justify: centre, padding: MEDIA_PAD, grow: 1.0, min: least, ..flow() };
        let area = group(scene, root, fill);
        scene.watch_size(area, true);
        let frame = scene.add(area, Content::Group);
        scene.set_clip(frame, Clip::Rounded(Corners::all(FRAME_RADIUS)));
        scene.set(frame, Property::Opacity, 0.0);
        let film = Filmstrip::plant(scene, root);
        let back = IconButton::plant(cx, back_at, header_props(t("common.back"), ARROW_LEFT));
        let favourite = FavButton::plant(cx, actions, header_look(), 16.0);
        let copy = IconButton::plant(cx, actions, header_props(t("gallery.copy"), COPY));
        let reveal = IconButton::plant(cx, actions, header_props(t("gallery.showInFolder"), FOLDER_OPEN));
        let remover = if overlay {
            Remover::Twice(IconButton::plant(cx, actions, twice_props(false)))
        } else {
            Remover::Confirm(DeleteButton::in_viewer(cx, actions))
        };
        let head = Head { back, icon: None, title, line, notice, position, favourite, copy, reveal, remover };
        let mut viewer = MediaViewer {
            overlay,
            layer,
            trap: None,
            root,
            header,
            head,
            area,
            frame,
            arrows: None,
            film,
            media: None,
            place: None,
            natural: None,
            duration: None,
            room: (0.0, 0.0),
            poster: None,
            warming: Warming { items: Vec::new(), forward: true, timer: None },
            notice: AutoClear::default(),
            failed: AutoClear::default(),
            strip: None,
            armed: AutoClear::default(),
            token,
            shown,
        };
        viewer.set(cx, items, path);
        if let Some(scene) = cx.scene() {
            viewer.trap = Some(focus::trap(scene, root));
        }
        Some(viewer)
    }

    // Shows the given capture or asks to close, moving on after a delete and resting a clip while hidden.
    pub fn set(&mut self, cx: &mut Cx, items: &[MediaItem], path: &str) -> Option<ViewerOut> {
        let shown = cx.stores.overlay.shown;
        let hidden = self.overlay && self.shown && !shown;
        self.shown = shown;
        if hidden {
            return Some(ViewerOut::Close);
        }
        if let Remover::Confirm(delete) = &mut self.head.remover {
            if delete.settled(cx).is_some_and(|deleted| deleted > 0) {
                let next = self.place.as_ref().and_then(|place| place.after_delete.clone());
                return Some(next.map_or(ViewerOut::Close, ViewerOut::Path));
            }
        }
        if let Some(failed) = cx.ui.slot::<Answers>().failed.remove(&self.token) {
            self.notice.set(cx, Some(failed), NOTICE_FOR);
        }
        let Some(place) = place_of(items, path) else {
            return Some(ViewerOut::Close);
        };
        let moved = self.place.as_ref().is_none_or(|kept| kept.item.path != place.item.path);
        if moved {
            let order = warm_order(place.total, place.index, self.warming.forward);
            self.warming.items = order.into_iter().filter_map(|at| items.get(at).cloned()).collect();
        }
        let index = place.index;
        self.place = Some(place);
        if moved {
            self.load(cx);
        }
        self.dress(cx);
        self.film.dress(cx, items, index);
        let resting = if self.overlay { !shown } else { cx.stores.ui.power_save || cx.stores.ui.covered };
        if let Some(Media::Clip(clip)) = self.media.as_mut() {
            clip.rest(cx, resting);
        }
        None
    }

    // Handles sizes, warming, pictures, keys, the clip, filmstrip and buttons, and says what to do next.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ViewerOut> {
        if self.failed.event(event) || self.strip.as_mut().is_some_and(|strip| strip.dismiss.event(cx, event).is_some())
        {
            self.tell(cx, None);
            return None;
        }
        if self.notice.event(event) || self.armed.event(event) {
            self.dress(cx);
            return None;
        }
        match event {
            Event::Dismiss(layer) if *layer == self.layer => return Some(ViewerOut::Close),
            Event::Sized { node, rect } if *node == self.area => {
                let first = self.room == (0.0, 0.0);
                let (wide, tall) = (MEDIA_PAD.left + MEDIA_PAD.right, MEDIA_PAD.top + MEDIA_PAD.bottom);
                self.room = ((rect.w - wide).max(0.0), (rect.h - tall).max(0.0));
                self.refit(cx);
                if first {
                    self.warm(cx);
                } else {
                    self.warming.timer = Some(cx.timer(WARM_AFTER));
                }
                return None;
            }
            Event::Timer(id) if self.warming.timer == Some(*id) => {
                self.warming.timer = None;
                self.warm(cx);
                return None;
            }
            Event::Sized { node, rect } if *node == self.header && !self.overlay => {
                let strip = cx.scene().and_then(|scene| scene.bounds(self.header)).unwrap_or(*rect);
                frame::set_caption(cx.ui, cx.window, &[strip]);
                return None;
            }
            Event::Image { node, ok } => {
                self.pictured(cx, *node, *ok);
            }
            Event::Key(key) if key.down && (key.vk == VK_LEFT || key.vk == VK_RIGHT) && self.keys_step(cx) => {
                return self.step(cx, key.vk == VK_RIGHT);
            }
            Event::Key(key) if key.down && cx.stores.modal.modal.is_none() => {
                if let Some(out) = self.keys(cx, key) {
                    return out;
                }
            }
            _ => {}
        }
        if let Some(path) = self.film.event(cx, event) {
            return self.jump(cx, path);
        }
        if let Some(Media::Clip(clip)) = self.media.as_mut() {
            match clip.event(cx, event) {
                Some(ClipOut::Shown { w, h }) => {
                    self.natural = Some((w, h));
                    self.refit(cx);
                    self.show(cx);
                    self.drop_poster(cx);
                    self.dress(cx);
                }
                Some(ClipOut::Timed(ms)) => {
                    self.duration = Some(ms);
                    self.dress(cx);
                }
                None => {}
            }
        }
        if self.head.back.event(cx, event).is_some() {
            return Some(ViewerOut::Close);
        }
        let mut stepped = None;
        for ((_, button), forward) in self.arrows.iter_mut().flatten().zip([false, true]) {
            if button.event(cx, event).is_some() {
                stepped = Some(forward);
            }
        }
        if let Some(forward) = stepped {
            return self.step(cx, forward);
        }
        if self.head.favourite.event(cx, event) {
            self.favour(cx);
            return None;
        }
        if self.head.copy.event(cx, event).is_some() {
            self.copy(cx);
            return None;
        }
        if self.head.reveal.event(cx, event).is_some() {
            self.reveal(cx);
            return None;
        }
        self.remover_event(cx, event)
    }

    // Closes the clip, frees the focus and caption, drops the replies and closes the viewer's layer.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(Media::Clip(clip)) = self.media.take() {
            clip.close(cx);
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
        }
        if !self.overlay {
            window_controls::set_caption(cx, false);
        }
        forget(cx, self.token);
        let head = self.head;
        match head.remover {
            Remover::Confirm(delete) => delete.remove(cx),
            Remover::Twice(button) => button.remove(cx),
        }
        for button in [head.back, head.copy, head.reveal] {
            button.remove(cx);
        }
        head.favourite.remove(cx);
        for (_, button) in self.arrows.take().into_iter().flatten() {
            button.remove(cx);
        }
        if let Some(strip) = self.strip.take() {
            strip.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }

    // Shows or clears the error strip for a failed delete.
    pub fn tell(&mut self, cx: &mut Cx, failed: Option<String>) {
        self.failed.set(cx, failed, NOTICE_FOR);
        match (self.failed.get().cloned(), self.strip.take()) {
            (Some(words), kept) => {
                self.strip = kept.or_else(|| Strip::plant(cx));
                if let Some(strip) = self.strip.as_mut() {
                    strip.dress(cx, &words);
                }
            }
            (None, Some(strip)) => strip.remove(cx),
            (None, None) => {}
        }
    }

    // ------------ Acting ------------
    // Stepping and jumping to another capture, the keys, and what the header's buttons do to the shown capture.

    // Tells whether arrow keys step, which is while no dialog is open and the clip's controls lack focus.
    fn keys_step(&self, cx: &mut Cx) -> bool {
        let clip = match &self.media {
            Some(Media::Clip(clip)) => Some(clip),
            _ => None,
        };
        let focused = cx.scene().and_then(|scene| focus::focused(scene));
        let on_bars = focused.is_some_and(|node| clip.is_some_and(|clip| clip.holds(node)));
        cx.stores.modal.modal.is_none() && !on_bars
    }

    // Handles Delete, F and Ctrl+C, returning nothing when the key is not one of them.
    fn keys(&mut self, cx: &mut Cx, key: &Key) -> Option<Option<ViewerOut>> {
        let (plain, ctrl) = (!key.mods.ctrl && !key.mods.alt && !key.mods.shift, key.mods.ctrl && !key.mods.alt);
        if key.vk == VK_DELETE && plain {
            return Some(match &mut self.head.remover {
                Remover::Confirm(delete) => {
                    delete.ask(cx);
                    None
                }
                Remover::Twice(_) => self.press_twice(cx),
            });
        }
        if key.vk == F_KEY && plain {
            self.favour(cx);
            return Some(None);
        }
        if key.vk == C_KEY && ctrl && !key.mods.shift {
            self.copy(cx);
            return Some(None);
        }
        None
    }

    // Steps to the previous or next capture and remembers the direction for warming.
    fn step(&mut self, cx: &mut Cx, forward: bool) -> Option<ViewerOut> {
        let place = self.place.as_ref()?;
        let to = if forward { place.next.clone() } else { place.prev.clone() };
        self.warming.forward = forward;
        self.jump(cx, to)
    }

    // Clears the notices and asks to show the given capture, unless the path is empty.
    fn jump(&mut self, cx: &mut Cx, to: String) -> Option<ViewerOut> {
        self.notice.set(cx, None, NOTICE_FOR);
        self.tell(cx, None);
        (!to.is_empty()).then_some(ViewerOut::Path(to))
    }

    // Returns the path of the shown capture, if any.
    fn shown_path(&self) -> Option<String> {
        self.place.as_ref().map(|place| place.item.path.clone())
    }

    // Marks the shown capture as a favourite or unmarks it.
    fn favour(&mut self, cx: &mut Cx) {
        let Some(place) = self.place.as_ref() else {
            return;
        };
        let (path, on) = (place.item.path.clone(), !place.item.favourite);
        media_store::favour(cx, vec![path], on);
    }

    // Copies the shown capture to the clipboard.
    fn copy(&mut self, cx: &mut Cx) {
        if let Some(path) = self.shown_path() {
            media_store::copy(cx, vec![path]);
        }
    }

    // Shows the shown capture in its folder and keeps the error when that fails.
    fn reveal(&mut self, cx: &mut Cx) {
        let Some(path) = self.shown_path() else {
            return;
        };
        self.notice.set(cx, None, NOTICE_FOR);
        self.dress(cx);
        let (token, quiet, at) = (self.token, self.overlay, path.clone());
        reveal_capture(cx, &path, quiet, move |cx: &mut Cx, _: &mut Screens, done: CaptureDone| {
            if !done.ok {
                let text = done.error.unwrap_or_else(|| t("overlay.viewer.revealFailed"));
                cx.ui.slot::<Answers>().failed.insert(token, (at, text));
                cx.stores.changed.insert(Changed::MEDIA);
            }
        });
    }

    // Arms Delete on the first press and asks to delete the capture on a second press while armed.
    fn press_twice(&mut self, cx: &mut Cx) -> Option<ViewerOut> {
        let path = self.shown_path()?;
        let confirmed = self.armed.get() == Some(&path);
        let armed = (!confirmed).then(|| path.clone());
        self.armed.set(cx, armed, ARMED_FOR);
        self.dress(cx);
        confirmed.then_some(ViewerOut::Delete(path))
    }

    // Passes the event to the Delete button, asking to delete when the overlay's one is pressed twice.
    fn remover_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ViewerOut> {
        let pressed = match &mut self.head.remover {
            Remover::Confirm(delete) => {
                delete.event(cx, event);
                return None;
            }
            Remover::Twice(button) => button.event(cx, event).is_some(),
        };
        if pressed {
            self.press_twice(cx)
        } else {
            None
        }
    }

    // ------------ The Shown Capture ------------
    // A new capture replaces the old one, showing at once when decoded, else over its tile picture as a poster.
    // A picture larger than the room keeps the room's box and is clipped, so it is decoded only once.

    // Lets go of the old capture and plants the new picture or clip, with a poster when it is not decoded yet.
    fn load(&mut self, cx: &mut Cx) {
        match self.media.take() {
            Some(Media::Clip(clip)) => clip.close(cx),
            Some(Media::Picture(node) | Media::Broken(node)) => drop_node(cx, node),
            None => {}
        }
        self.drop_poster(cx);
        (self.natural, self.duration) = (None, None);
        if let Some(scene) = cx.scene() {
            scene.set(self.frame, Property::Opacity, 0.0);
        }
        let Some(item) = self.place.as_ref().map(|place| place.item.clone()) else {
            return;
        };
        let path = PathBuf::from(&item.path);
        if !ui_may_open(&path) {
            return self.refit(cx);
        }
        let scale = window::scale(cx.ui, cx.window);
        let look = picture_look(path.clone());
        if item.kind == MediaKind::Screenshot {
            self.natural = image::natural(&look, scale);
        }
        if self.natural.is_none() {
            self.plant_poster(cx, &item, scale);
        }
        self.media = match item.kind {
            MediaKind::Clip => Some(Media::Clip(ClipPlayer::open(cx, self.frame, &path, &item.name))),
            MediaKind::Screenshot => cx.scene().map(|scene| {
                let node = scene.add(self.frame, Content::Image(look));
                scene.set_access(node, Access::new(Role::Image, &item.name));
                Media::Picture(node)
            }),
        };
        self.refit(cx);
        if self.natural.is_some() || self.poster.is_some() {
            self.show(cx);
        }
        self.warm(cx);
    }

    // Plants the tile picture as a poster under the capture, only when it is already decoded.
    fn plant_poster(&mut self, cx: &mut Cx, item: &MediaItem, scale: f32) {
        let Some(look) = poster_of(cx.ui, item).filter(|look| image::ready(look, scale)) else {
            return;
        };
        let size = image::natural(&look, scale);
        let Some(scene) = cx.scene() else {
            return;
        };
        let node = put(scene, self.frame, Content::Image(look), filled());
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        self.poster = Some((node, size));
    }

    // Removes the poster, if any.
    fn drop_poster(&mut self, cx: &mut Cx) {
        if let Some((node, _)) = self.poster.take() {
            drop_node(cx, node);
        }
    }

    // Decodes the neighbours' posters and pictures ahead for the box they will take.
    fn warm(&mut self, cx: &mut Cx) {
        let room = self.room;
        if room.0 < 1.0 || room.1 < 1.0 {
            return;
        }
        let scale = window::scale(cx.ui, cx.window);
        for item in &self.warming.items {
            let path = PathBuf::from(&item.path);
            if !ui_may_open(&path) {
                continue;
            }
            if let Some(poster) = poster_of(cx.ui, item).filter(|look| !image::ready(look, scale)) {
                image::warm(cx.ui, cx.window, &poster, room);
            }
            if item.kind == MediaKind::Screenshot {
                let look = picture_look(path);
                image::warm(cx.ui, cx.window, &look, picture_box(image::natural(&look, scale), room));
            }
        }
    }

    // Handles a loaded or failed header icon, poster or picture, showing the frame or the broken mark.
    fn pictured(&mut self, cx: &mut Cx, node: NodeId, ok: bool) {
        if let Some((_, icon, id, source)) = self.head.icon.as_mut() {
            if *icon == node && !ok && *source != icon_fallback(*id) {
                *source = icon_fallback(*id);
                let look = source.clone().map(icon_look);
                if let (Some(look), Some(scene)) = (look, cx.scene()) {
                    scene.set_content(node, Content::Image(look));
                }
                return;
            }
        }
        if self.poster.is_some_and(|(poster, _)| poster == node) {
            if !ok {
                self.drop_poster(cx);
            }
            return;
        }
        if !matches!(self.media, Some(Media::Picture(picture)) if picture == node) {
            return;
        }
        if !ok {
            self.drop_poster(cx);
            self.broken(cx, node);
            self.refit(cx);
            return self.show(cx);
        }
        if self.natural.is_none() {
            self.natural = cx.scene().and_then(|scene| image::natural_size(scene, node));
            self.refit(cx);
            self.dress(cx);
        }
        self.show(cx);
        self.drop_poster(cx);
    }

    // Replaces a picture that cannot be read with the broken picture mark and its name.
    fn broken(&mut self, cx: &mut Cx, picture: NodeId) {
        let Some(name) = self.place.as_ref().map(|place| place.item.name.clone()) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.remove(picture);
        let centred = Style { direction: Direction::Row, align: Align::Center, justify: Align::Center, ..filled() };
        let holder = group(scene, self.frame, Style { gap: (4.0, 0.0), padding: Edges::all(8.0), ..centred });
        scene.set_access(holder, Access::new(Role::Image, &name));
        plant_icon(scene, holder, Icon { shape: IMAGE, size: 16.0, spin: false }, white(0.45));
        let words = scene.add(holder, one_line(&name, theme::sans(12.5, 400), white(0.45)));
        scene.set_style(words, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        self.media = Some(Media::Broken(holder));
    }

    // Shows the frame.
    fn show(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.set(self.frame, Property::Opacity, 1.0);
        }
    }

    // Sizes the frame inside the room and places the picture in its decoded box, centred.
    fn refit(&mut self, cx: &mut Cx) {
        let room = self.room;
        let poster = self.poster.and_then(|(_, size)| size);
        let (w, h) = frame_size(self.natural, poster, room);
        let picture = match &self.media {
            Some(Media::Picture(node)) => Some(*node),
            _ => None,
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let size = (Dim::Px(w), Dim::Px(h));
        scene.set_style(self.frame, Style { size, shrink: 0.0, ..flow() });
        if let Some(node) = picture {
            let (bw, bh) = picture_box(self.natural, room);
            let inset = Edges { top: Dim::Px((h - bh) / 2.0), left: Dim::Px((w - bw) / 2.0), ..Edges::all(Dim::Auto) };
            let style = Style { size: (Dim::Px(bw), Dim::Px(bh)), ..absolute(inset) };
            scene.set_style(node, style);
        }
    }

    // ------------ Dressing ------------
    // The header's words, icon and buttons, and the arrows when there is more than one capture, each redrawn only
    // when it changed.

    // Writes the header's words, notice and buttons, and brings the icon and arrows up to date.
    fn dress(&mut self, cx: &mut Cx) {
        let Some(place) = self.place.clone() else {
            return;
        };
        let item = &place.item;
        let name = game_meta(item.game_id.as_deref()).name;
        let taken = fmt_date_time(item.taken_at, cx.stores.settings.time_format());
        let length =
            if item.kind == MediaKind::Clip { self.duration.map(f64::from).or(item.duration_ms) } else { None };
        let line = details(&taken, self.natural, length, item.size_bytes);
        let vars = [("index", Arg::Number((place.index + 1) as f64)), ("total", Arg::Number(place.total as f64))];
        let position = tv("gallery.viewer.position", &vars);
        let armed = self.armed.get() == Some(&item.path);
        let failed = self.notice.get().filter(|(at, _)| *at == item.path).map(|(_, text)| text.clone());
        let notice = failed.or_else(|| armed.then(|| t("overlay.viewer.deleteConfirm")));
        if let Some(scene) = cx.scene() {
            scene.set_access(self.root, Access { modal: true, ..Access::new(Role::Dialog, &item.name) });
            scene.set_content(self.head.title, one_line(&name, theme::sans(13.5, 600), white(1.0)));
            let look =
                TextLook { tabular: true, trim: Trim::Ellipsis, ..label(&line, theme::sans(11.5, 500), white(0.55)) };
            scene.set_content(self.head.line, Content::Text(look));
            scene.set_content(self.head.position, tabular(&position, 11.5, 500, white(0.55)));
            if let Some(node) = self.head.notice {
                let display = if notice.is_some() { Display::Flex } else { Display::None };
                let text = notice.unwrap_or_default();
                scene.set_content(node, one_line(&text, theme::sans(11.0, 400), DANGER_SOFT));
                scene.set_style(node, Style { display, min: (Dim::Px(0.0), Dim::Auto), ..below() });
                scene.set_access(node, Access::new(Role::Alert, &text));
            }
        }
        self.head.back.set(cx, header_props(t("common.back"), ARROW_LEFT));
        self.head.favourite.set(cx, item.favourite);
        self.head.copy.set(cx, header_props(t("gallery.copy"), COPY));
        self.head.reveal.set(cx, header_props(t("gallery.showInFolder"), FOLDER_OPEN));
        match &mut self.head.remover {
            Remover::Confirm(delete) => delete.set(cx, vec![item.path.clone()]),
            Remover::Twice(button) => button.set(cx, twice_props(armed)),
        }
        self.dress_icon(cx, item.game_id.as_deref().and_then(|id| id.parse::<GameId>().ok()));
        self.dress_arrows(cx, place.total > 1);
    }

    // Shows the game's icon in the header, planting it again only when the game or icon changed.
    fn dress_icon(&mut self, cx: &mut Cx, game: Option<GameId>) {
        let source = game.and_then(|id| icon_src_for(id, &cx.stores.customization.game_icons));
        let kept = self.head.icon.as_ref().map(|(_, _, id, _)| *id);
        if kept == game && self.head.icon.as_ref().is_some_and(|(_, _, _, shown)| *shown == source) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some((holder, ..)) = self.head.icon.take() {
            scene.remove(holder);
        }
        let (Some(id), Some(shown)) = (game, source) else {
            return;
        };
        let look = BoxLook { radius: Corners::all(RADIUS_UI), shadows: JOB_ICON.to_vec(), ..BoxLook::default() };
        let holder = scene.insert(self.header, 1, Content::Box(look));
        scene.set_style(holder, Style { size: (Dim::Px(32.0), Dim::Px(32.0)), shrink: 0.0, ..flow() });
        let icon = put(scene, holder, Content::Image(icon_look(shown.clone())), filled());
        self.head.icon = Some((holder, icon, id, Some(shown)));
    }

    // Adds the arrows when there is more than one capture and removes them otherwise.
    fn dress_arrows(&mut self, cx: &mut Cx, wanted: bool) {
        match (wanted, self.arrows.is_some()) {
            (true, false) => {
                let mut holders = [self.area, self.area];
                if let Some(scene) = cx.scene() {
                    for (at, left) in holders.iter_mut().zip([true, false]) {
                        *at = arrow_holder(scene, self.area, left);
                    }
                }
                let left = IconButton::plant(cx, holders[0], arrow_props(true));
                let right = IconButton::plant(cx, holders[1], arrow_props(false));
                self.arrows = Some([(holders[0], left), (holders[1], right)]);
            }
            (false, true) => {
                for (holder, button) in self.arrows.take().into_iter().flatten() {
                    button.remove(cx);
                    drop_node(cx, holder);
                }
            }
            (true, true) => {
                for ((_, button), left) in self.arrows.iter_mut().flatten().zip([true, false]) {
                    button.set(cx, arrow_props(left));
                }
            }
            (false, false) => {}
        }
    }
}

// Plants the round holder of an arrow, centred on the left or right edge.
fn arrow_holder(scene: &mut Scene, area: NodeId, left: bool) -> NodeId {
    let node = scene.add(area, Content::Box(plate(ARROW_FILL, Some((white(0.15), false)), 20.0)));
    let side = Dim::Px(18.0);
    let inset = Edges {
        top: Dim::Pct(50.0),
        left: if left { side } else { Dim::Auto },
        right: if left { Dim::Auto } else { side },
        bottom: Dim::Auto,
    };
    let margin = Edges { top: Dim::Px(-20.0), ..Edges::all(Dim::Px(0.0)) };
    let size = (Dim::Px(40.0), Dim::Px(40.0));
    scene.set_style(node, Style { size, margin, padding: Edges::all(1.0), ..absolute(inset) });
    node
}

// ------------ Tests ------------
// The neighbours and the capture shown after a delete, the ones warmed ahead, the picture's fitted size and box, the
// frame a poster gives it, the line under the game's name and the filmstrip's window.

#[cfg(test)]
mod tests;
