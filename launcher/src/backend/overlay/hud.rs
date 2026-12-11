// ------------ Readout ------------
// The game readout on the native UI thread: its window, nodes, toast and badge state, timers and counters.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use peebify_ui::look::{Border, BoxLook, Content, Corners, Fill, Shadow, Sides};
use peebify_ui::motion::{self, Timed};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::surface::{self, WindowEvent};
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::thread::{Delay, Ui};
use peebify_ui::window::{self, Activations, WindowId};
use peebify_ui::{Color, Curve, Px, Rect};
use serde_json::Value;
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::backend::now_ms;
use crate::backend::system::host;
use crate::backend::system::host::App;
use crate::views::text;
use crate::views::text::{t, tv, Arg};

const TITLE: &str = "Peebify Readout";
const EASE: Curve = curve(EASE_POINTS);
const EASE_IN_OUT: Curve = curve(EASE_IN_OUT_POINTS);
const FADE: Timed = Timed { curve: EASE, ms: FADE_MS };

// ------------ Calls From Other Threads ------------
// The five calls the overlay makes, and the debug snapshot run's own opening. Each only posts to the UI thread and
// returns: none waits for it, and a post is dropped when that thread never started.

// Asks the UI thread to open the readout over the game at the given rectangle.
pub(in crate::backend) fn open(app: &App, rect: super::windows::Rect) {
    let (host, rect) = (app.clone(), strip(rect));
    host::post(move |ui| opened(ui, &host, rect));
}

// Opens the readout and shows it at once at the rectangle, for the debug snapshot run.
#[cfg(debug_assertions)]
pub(crate) fn open_at(app: &App, rect: Px) {
    let host = app.clone();
    host::post(move |ui| {
        opened(ui, &host, rect);
        placed(ui, Some(rect), Some(true), false);
    });
}

// Asks the UI thread to move, show, hide or raise the readout window.
pub(in crate::backend) fn place(rect: Option<super::windows::Rect>, shown: Option<bool>, raise: bool) {
    let rect = rect.map(strip);
    host::post(move |ui| placed(ui, rect, shown, raise));
}

// Asks the UI thread to get the readout's graphics devices ready.
pub(crate) fn prepare() {
    host::post(prepared);
}

// Asks the UI thread to close the readout window, if it is open.
pub(crate) fn close() {
    host::post(closed);
}

// Turns an overlay event into a toast or badge change and posts it to the UI thread.
pub(crate) fn feedback(app: &App, event: &str, payload: &Value) {
    let Some(feedback) = decode(event, payload) else {
        return;
    };
    let setting = shot_toast(app);
    let step = step(&feedback, info_toasts_on(&setting));
    let (at, at_ms) = (peebify_ui::clock::now(), now_ms());
    host::post(move |ui| received(ui, step, at, at_ms));
}

// Reads the screenshot toast setting, or the debug snapshot's seeded value.
fn shot_toast(app: &App) -> Value {
    #[cfg(debug_assertions)]
    if let Some(seeded) = crate::views::snapshot::hud_setting() {
        return seeded;
    }
    app.try_backend().map_or(Value::Null, |state| state.config.get("behavior.overlayShotToast"))
}

// Tells whether a recording runs and since when, or nothing before the backend is up.
fn recording(host: &App) -> Option<(bool, u64)> {
    #[cfg(debug_assertions)]
    if let Some(seeded) = crate::views::snapshot::hud_recording() {
        return Some(seeded);
    }
    host.try_backend().map(|state| (state.overlay.is_recording(), state.overlay.recording_since_ms()))
}

// Returns the bottom strip of the game's client area the toast and badge sit in, so the rest of the game stays clear.
fn strip(rect: super::windows::Rect) -> Px {
    let h = rect.height.min((rect.height * STRIP_PERCENT / 100).max(STRIP_MIN));
    Px { x: rect.x, y: rect.y + rect.height - h, w: rect.width, h }
}

const STRIP_PERCENT: i32 = 35;
const STRIP_MIN: i32 = 320;

// ------------ What Is Shown ------------
// The toast in its one slot and the recording badge's start, kept apart from any window: an event changes them
// whether or not a window exists, and a window made later is drawn from them.

struct Toast {
    text: String,
    tone: Tone,
    at: Instant,
    until: Option<Instant>,
}

#[derive(Default)]
struct Slate {
    toast: Option<Toast>,
    badge: Option<i64>,
}

impl Slate {
    // Applies an event to the toast slot and badge, telling whether the toast was replaced.
    fn take(&mut self, step: Step, at: Instant, at_ms: i64) -> (bool, Option<bool>) {
        let replaced = step.toast.is_some();
        if let Some((text, tone)) = step.toast {
            self.toast = Some(Toast { text, tone, at, until: None });
        }
        match step.badge {
            Some(true) => self.badge = Some(at_ms),
            Some(false) => self.badge = None,
            None => {}
        }
        (replaced, step.badge)
    }

    // Sets the badge for a window just opened from the recording's real start, or clears it.
    fn opened(&mut self, recording: bool, since_ms: u64, now_ms: i64) {
        self.badge = recording.then(|| if since_ms > 0 { since_ms as i64 } else { now_ms });
    }

    // Keeps a toast from before the window if it is recent enough to replay, else drops it.
    fn built(&mut self, now: Instant) {
        let Some(toast) = self.toast.as_mut().filter(|toast| toast.until.is_none()) else {
            return;
        };
        if replayed(now.saturating_duration_since(toast.at)) {
            toast.at = now;
        } else {
            self.toast = None;
        }
    }

    // Tells whether a toast is waiting to appear.
    fn waiting(&self) -> bool {
        self.toast.as_ref().is_some_and(|toast| toast.until.is_none())
    }

    // Starts the waiting toast's time on screen, dropping it when it arrived too late.
    fn appear(&mut self, now: Instant) -> Option<Duration> {
        let toast = self.toast.as_mut().filter(|toast| toast.until.is_none())?;
        let stay = time_on_screen(toast.tone, now.saturating_duration_since(toast.at));
        match stay {
            Some(stay) => toast.until = Some(now + stay),
            None => self.toast = None,
        }
        stay
    }

    // Clears the toast once it is up and tells whether one was there.
    fn leave(&mut self) -> bool {
        let up = self.toast.as_ref().is_some_and(|toast| toast.until.is_some());
        if up {
            self.toast = None;
        }
        up
    }
}

// Returns how long until the recording time reaches its next whole second.
fn until_next_second(since_start_ms: i64) -> Duration {
    Duration::from_millis((1_000 - since_start_ms.rem_euclid(1_000)) as u64)
}

// ------------ Placement And Counters ------------
// The newest rectangle and visibility the tracker asked for, made as one move at the end of a turn, and what a
// session counts for its one log line.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    Place(Px, bool),
    Raise,
}

#[derive(Default)]
struct Standing {
    rect: Px,
    shown: bool,
    place: bool,
    raise: bool,
}

impl Standing {
    // Notes the wanted rectangle, visibility and raise, and tells whether visibility changed.
    fn ask(&mut self, rect: Option<Px>, shown: Option<bool>, raise: bool) -> Option<bool> {
        if let Some(rect) = rect.filter(|rect| *rect != self.rect) {
            self.rect = rect;
            self.place = true;
        }
        let turned = shown.filter(|shown| *shown != self.shown);
        if let Some(shown) = turned {
            self.shown = shown;
            self.place = true;
        }
        self.raise |= raise;
        turned
    }

    // Returns the one move to make at the end of the turn, or nothing when none is due.
    fn due(&mut self) -> Option<Move> {
        let (place, raise) = (std::mem::take(&mut self.place), std::mem::take(&mut self.raise));
        if place {
            Some(Move::Place(self.rect, self.shown))
        } else if raise && self.shown {
            Some(Move::Raise)
        } else {
            None
        }
    }
}

#[derive(Default)]
struct Tally {
    shown: u32,
    held_foreground: bool,
    hidden_turns: u64,
    hidden_from: Option<u64>,
}

impl Tally {
    // Counts a show and ends the current hidden stretch.
    fn showed(&mut self, turns: u64) {
        self.shown += 1;
        self.ended(turns);
    }

    // Adds the UI thread turns spent hidden since the window was last hidden.
    fn ended(&mut self, turns: u64) {
        if let Some(from) = self.hidden_from.take() {
            self.hidden_turns += turns.saturating_sub(from).saturating_sub(1);
        }
    }

    // Builds the session's one log line about shows, activations and hidden turns.
    fn line(&self, counted: Activations) -> String {
        format!(
            "overlay: the native readout was shown {} times this session (activations {}, focus {}, frame activations {}, held the foreground: {}, UI thread turns while hidden {})",
            self.shown,
            counted.activate,
            counted.focus,
            counted.nc_activate,
            if self.held_foreground { "yes" } else { "no" },
            self.hidden_turns
        )
    }
}

// ------------ Look ------------
// The rules' values as the kit's types, and where the two boxes sit for a text measured at the window's scale.

// Turns the rules' four curve points into the UI kit's easing curve.
const fn curve(points: [f32; 4]) -> Curve {
    Curve { x1: points[0], y1: points[1], x2: points[2], y2: points[3] }
}

// Turns a rules colour into the UI kit's colour.
fn color((r, g, b, a): Rgba) -> Color {
    Color { r, g, b, a }
}

// Turns a rules area into the UI kit's rectangle.
fn rect(area: Area) -> Rect {
    Rect { x: area.x, y: area.y, w: area.w, h: area.h }
}

// Returns a rectangle of the area's size placed at the origin.
fn whole(area: Area) -> Rect {
    Rect { x: 0.0, y: 0.0, w: area.w, h: area.h }
}

// Builds a solid rounded box look with an optional border.
fn plate(fill: Rgba, border: Option<(f32, Rgba)>, radius: f32) -> BoxLook {
    let border = border.map(|(width, shade)| Border { width, color: color(shade), sides: Sides::all(), dashed: false });
    BoxLook { fill: Fill::Solid(color(fill)), border, radius: Corners::all(radius), shadows: Vec::new() }
}

// Builds the toast's plate with the tone's border colour and its drop shadow.
fn toast_plate(tone: Tone) -> BoxLook {
    let (dx, dy, blur, spread, shade) = TOAST_SHADOW;
    let shadows = vec![Shadow { dx, dy, blur, spread, color: color(shade), inset: false }];
    BoxLook { shadows, ..plate(TOAST.fill, Some((TOAST.border, toast_colors(tone).0)), TOAST.radius) }
}

// Builds the toast's centred text look in the tone's colour, wrapped at the given width.
fn toast_words(text: &str, tone: Tone, wrap: Option<f32>) -> TextLook {
    TextLook {
        text: text.to_string(),
        font: Font { stack: TOAST.fonts, size: TOAST.size, weight: TEXT_WEIGHT },
        color: color(toast_colors(tone).1),
        wrap,
        centered: true,
        line_height: LineHeight::Times(TOAST_LINE_HEIGHT),
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Owned(text::text_language()),
        break_anywhere: false,
    }
}

// Builds the recording badge's plate.
fn badge_plate() -> BoxLook {
    plate(BADGE.fill, Some((BADGE.border, BADGE.border_color)), BADGE.radius)
}

// Builds the round red dot of the recording badge.
fn dot_plate() -> BoxLook {
    plate(DOT_COLOR, None, DOT_SIZE / 2.0)
}

// Builds the badge's tabular text look, one line with no wrap.
fn badge_words(text: &str) -> TextLook {
    TextLook {
        font: Font { stack: BADGE.fonts, size: BADGE.size, weight: TEXT_WEIGHT },
        color: color(BADGE.text),
        wrap: None,
        centered: false,
        line_height: LineHeight::Normal,
        tracking_em: BADGE_TRACKING_EM,
        tabular: true,
        ..toast_words(text, Tone::Info, None)
    }
}

// Measures the toast text at the window's scale and returns its frame, text area and look.
fn toast_box(stage: &mut Stage, text: &str, tone: Tone, client: Rect, scale: f32) -> (Area, Area, TextLook) {
    let open = stage.measure(&toast_words(text, tone, None), scale);
    let wrap = toast_wrap(open.width, open.min_width, client.w);
    let look = toast_words(text, tone, Some(wrap));
    let lines = if text.is_empty() { 0 } else { stage.measure(&look, scale).lines };
    let (frame, words) = toast_layout(wrap, lines, client.w, client.h);
    (frame, words, look)
}

// Measures the badge's recording time and returns its frame, dot, text area and look.
fn badge_box(stage: &mut Stage, since_start_ms: i64, client: Rect, scale: f32) -> (Area, Area, Area, TextLook) {
    let look = badge_words(&badge_text(since_start_ms as f64));
    let measured = stage.measure(&look, scale);
    let (frame, dot, words) = badge_layout(measured.width, measured.height, client.w, client.h);
    (frame, dot, words, look)
}

// ------------ The Window ------------
// One click-through window per game session with its seven nodes: the toast and the badge as two groups that stay
// hidden until their text is drawn. Opening and closing can be repeated.

#[derive(Clone, Copy)]
struct Nodes {
    toast: NodeId,
    toast_plate: NodeId,
    toast_words: NodeId,
    badge: NodeId,
    badge_plate: NodeId,
    dot: NodeId,
    badge_words: NodeId,
}

struct View {
    window: WindowId,
    hwnd: isize,
    nodes: Nodes,
    standing: Standing,
    leave: Option<Delay>,
    tick: Option<Delay>,
    pulse: Option<Delay>,
    pulse_from: Instant,
    badge_seen: bool,
    tally: Tally,
}

#[derive(Default)]
struct Readout {
    slate: Slate,
    view: Option<View>,
}

// Adds the toast and badge nodes to the scene, both hidden until their text is drawn.
fn plant(scene: &mut Scene) -> Nodes {
    let root = scene.root();
    let (toast, badge) = (scene.add(root, Content::Group), scene.add(root, Content::Group));
    for group in [toast, badge] {
        scene.hide_until_drawn(group, true);
        scene.set(group, Property::Opacity, 0.0);
    }
    Nodes {
        toast,
        toast_plate: scene.add(toast, Content::Box(toast_plate(Tone::Info))),
        toast_words: scene.add(toast, Content::Text(toast_words("", Tone::Info, None))),
        badge,
        badge_plate: scene.add(badge, Content::Box(badge_plate())),
        dot: scene.add(badge, Content::Box(dot_plate())),
        badge_words: scene.add(badge, Content::Text(badge_words(""))),
    }
}

// Creates the click-through readout window with its nodes and returns its handle.
fn build(ui: &mut Ui, title: &str, rect: Px) -> Option<isize> {
    let window = surface::open_overlay(ui, title, rect, resized)?;
    let hwnd = window::hwnd(ui, window);
    let nodes = Stage::of(ui).scene(window).map(plant);
    let (Some(hwnd), Some(nodes)) = (hwnd, nodes) else {
        surface::close(ui, window);
        return None;
    };
    ui.at_turn_end(settle);
    let tally = Tally { hidden_from: Some(ui.counters().turns), ..Tally::default() };
    let readout = ui.slot::<Readout>();
    readout.slate.built(peebify_ui::clock::now());
    readout.view = Some(View {
        window,
        hwnd,
        nodes,
        standing: Standing { rect, ..Standing::default() },
        leave: None,
        tick: None,
        pulse: None,
        pulse_from: peebify_ui::clock::now(),
        badge_seen: false,
        tally,
    });
    Some(hwnd)
}

// Opens the readout or reuses the open one, syncs the recording badge and reports it ready.
fn opened(ui: &mut Ui, host: &App, rect: Px) {
    let kept = ui.slot::<Readout>().view.as_ref().map(|view| view.hwnd);
    let Some(hwnd) = kept.or_else(|| build(ui, TITLE, rect)) else {
        super::windows::hud_failed();
        return;
    };
    if let Some((recording, since_ms)) = recording(host) {
        ui.slot::<Readout>().slate.opened(recording, since_ms, now_ms());
    }
    renew(ui);
    super::windows::hud_ready(hwnd);
}

// Lays out the toast and turns the badge on or off to match the current state.
fn renew(ui: &mut Ui) {
    lay_toast(ui);
    let on = ui.slot::<Readout>().slate.badge.is_some();
    badge_turned(ui, on);
}

// Gets the graphics devices ready when the readout window exists.
fn prepared(ui: &mut Ui) {
    if ui.slot::<Readout>().view.is_some() {
        Stage::of(ui).prepare_devices();
    }
}

// Closes the readout window, cancels its timers and logs the session line, safe to call twice.
fn closed(ui: &mut Ui) {
    let turns = ui.counters().turns;
    let readout = ui.slot::<Readout>();
    readout.slate.leave();
    let Some(mut view) = readout.view.take() else {
        return;
    };
    for delay in [view.leave, view.tick, view.pulse].into_iter().flatten() {
        ui.cancel(delay);
    }
    view.tally.ended(turns);
    view.tally.held_foreground |= unsafe { GetForegroundWindow() as isize == view.hwnd };
    let counted = window::activations(ui, view.window);
    log::info!("{}", view.tally.line(counted));
    surface::close(ui, view.window);
}

// Lays the toast and badge out again when the window is resized or rescaled.
fn resized(ui: &mut Ui, _window: WindowId, event: WindowEvent) {
    if matches!(event, WindowEvent::Resized | WindowEvent::Rescaled) {
        lay_toast(ui);
        lay_badge(ui);
    }
}

// ------------ Placement On The UI Thread ------------
// A placement only writes down what is wanted. The hook that ends the turn makes the one move, after the flush, and
// is also where a waiting toast learns that its text is drawn on a shown window.

// Writes down the wanted placement and reacts when the window is shown or hidden.
fn placed(ui: &mut Ui, rect: Option<Px>, shown: Option<bool>, raise: bool) {
    let Some(view) = ui.slot::<Readout>().view.as_mut() else {
        return;
    };
    let turned = view.standing.ask(rect, shown, raise);
    ui.mark();
    match turned {
        Some(true) => came_into_view(ui),
        Some(false) => went_out_of_view(ui),
        None => {}
    }
}

// Rearms the toast's leaving and the badge's timers when the window comes into view.
fn came_into_view(ui: &mut Ui) {
    let (now, turns) = (peebify_ui::clock::now(), ui.counters().turns);
    let readout = ui.slot::<Readout>();
    let Some(view) = readout.view.as_mut() else {
        return;
    };
    view.tally.showed(turns);
    let (window, toast) = (view.window, view.nodes.toast);
    let until = readout.slate.toast.as_ref().and_then(|toast| toast.until);
    let on = readout.slate.badge.is_some();
    match until {
        Some(until) if until > now => {
            let delay = ui.after(until - now, leave);
            if let Some(view) = ui.slot::<Readout>().view.as_mut() {
                view.leave = Some(delay);
            }
        }
        Some(_) => {
            ui.slot::<Readout>().slate.leave();
            if let Some(scene) = Stage::of(ui).scene(window) {
                scene.set(toast, Property::Opacity, 0.0);
            }
        }
        None => {}
    }
    if on {
        beat(ui);
    }
}

// Stops the toast's leaving and the badge's timers when the window is hidden.
fn went_out_of_view(ui: &mut Ui) {
    let turns = ui.counters().turns;
    let Some(view) = ui.slot::<Readout>().view.as_mut() else {
        return;
    };
    view.tally.hidden_from = Some(turns);
    if let Some(delay) = view.leave.take() {
        ui.cancel(delay);
    }
    still(ui);
}

// Makes the turn's one move at its end and lets a waiting toast appear once its text is drawn.
fn settle(ui: &mut Ui) {
    let now = peebify_ui::clock::now();
    let readout = ui.slot::<Readout>();
    let waiting = readout.slate.waiting();
    let Some(view) = readout.view.as_mut() else {
        return;
    };
    view.tally.held_foreground |= unsafe { GetForegroundWindow() as isize == view.hwnd };
    let (window, toast, shown) = (view.window, view.nodes.toast, view.standing.shown);
    match view.standing.due() {
        Some(Move::Place(rect, shown)) => surface::place(ui, window, rect, shown, shown),
        Some(Move::Raise) => surface::raise(ui, window),
        None => {}
    }
    if waiting && shown && ui.slot::<Stage>().scene(window).is_some_and(|scene| scene.drawn(toast)) {
        appear(ui, now);
    }
}

// ------------ The Toast ------------
// A new toast replaces the slot in place and appears only once its text is drawn on a shown window.
// Its time on screen counts from the event, or from the window's build for a toast that came before the window.

// Applies an event to the readout, laying out a replaced toast and turning the badge.
fn received(ui: &mut Ui, step: Step, at: Instant, at_ms: i64) {
    let readout = ui.slot::<Readout>();
    let (replaced, badge) = readout.slate.take(step, at, at_ms);
    let Some(view) = readout.view.as_mut() else {
        return;
    };
    let stale = if replaced { view.leave.take() } else { None };
    if let Some(delay) = stale {
        ui.cancel(delay);
    }
    if replaced {
        lay_toast(ui);
    }
    if let Some(on) = badge {
        badge_turned(ui, on);
    }
}

// Places the toast's boxes and text for the current toast in the window.
fn lay_toast(ui: &mut Ui) {
    let readout = ui.slot::<Readout>();
    let (Some(view), Some(toast)) = (readout.view.as_ref(), readout.slate.toast.as_ref()) else {
        return;
    };
    let (window, nodes, text, tone) = (view.window, view.nodes, toast.text.clone(), toast.tone);
    let (client, scale) = (window::client(ui, window), window::scale(ui, window));
    let stage = Stage::of(ui);
    let (frame, words, look) = toast_box(stage, &text, tone, client, scale);
    let Some(scene) = stage.scene(window) else {
        return;
    };
    let (anchor, shift) = toast_anchor(frame);
    scene.set_rect(nodes.toast, rect(anchor));
    scene.set(nodes.toast, Property::OffsetX, shift);
    scene.set_rect(nodes.toast_plate, whole(frame));
    scene.set_rect(nodes.toast_words, rect(words));
    scene.set_content(nodes.toast_plate, Content::Box(toast_plate(tone)));
    scene.set_content(nodes.toast_words, Content::Text(look));
}

// Fades the toast in from its current opacity and arms its leaving.
fn appear(ui: &mut Ui, now: Instant) {
    let readout = ui.slot::<Readout>();
    let stay = readout.slate.appear(now);
    let Some(view) = readout.view.as_ref() else {
        return;
    };
    let (window, toast) = (view.window, view.nodes.toast);
    let rise = toast_rise(motion::reduced());
    let Some(scene) = ui.slot::<Stage>().scene(window) else {
        return;
    };
    match stay {
        Some(_) => {
            let from = scene.value(toast, Property::Opacity, now);
            if from <= 0.0 {
                scene.set(toast, Property::OffsetY, rise);
            }
            let timed = Timed { curve: EASE, ms: motion::shortened(FADE_MS, 0.0, 1.0, from) };
            scene.animate(toast, &[(Property::Opacity, 1.0), (Property::OffsetY, 0.0)], timed);
        }
        None => scene.set(toast, Property::Opacity, 0.0),
    }
    ui.mark();
    if let Some(stay) = stay {
        let delay = ui.after(stay, leave);
        if let Some(view) = ui.slot::<Readout>().view.as_mut() {
            view.leave = Some(delay);
        }
    }
}

// Fades the toast out when its time on screen is over.
fn leave(ui: &mut Ui) {
    let readout = ui.slot::<Readout>();
    let left = readout.slate.leave();
    let Some(view) = readout.view.as_mut() else {
        return;
    };
    view.leave = None;
    let (window, toast) = (view.window, view.nodes.toast);
    if !left {
        return;
    }
    let to = [(Property::Opacity, 0.0), (Property::OffsetY, toast_rise(motion::reduced()))];
    if let Some(scene) = Stage::of(ui).scene(window) {
        scene.animate(toast, &to, FADE);
    }
}

// ------------ The Badge ------------
// The recording badge: its first show of a session is at once and later ones fade, its text is painted again at
// each whole second since the start, and its dot pulses in legs. Nothing here is armed while the window is hidden.

// Fades or sets the badge on or off, fading in only after its first show of a session.
fn badge_turned(ui: &mut Ui, on: bool) {
    let now = peebify_ui::clock::now();
    let Some(view) = ui.slot::<Readout>().view.as_mut() else {
        return;
    };
    let (window, badge, shown) = (view.window, view.nodes.badge, view.standing.shown);
    let fades = if on { badge_fades_in(view.badge_seen) } else { shown };
    view.badge_seen |= on;
    let to = if on { 1.0 } else { 0.0 };
    if let Some(scene) = Stage::of(ui).scene(window) {
        if fades {
            let from = scene.value(badge, Property::Opacity, now);
            let timed = Timed { curve: EASE, ms: motion::shortened(FADE_MS, 1.0 - to, to, from) };
            scene.animate(badge, &[(Property::Opacity, to)], timed);
        } else {
            scene.set(badge, Property::Opacity, to);
        }
    }
    if on {
        lay_badge(ui);
    }
    if on && shown {
        beat(ui);
    } else {
        still(ui);
    }
}

// Places the badge's boxes and paints its recording time again.
fn lay_badge(ui: &mut Ui) {
    let readout = ui.slot::<Readout>();
    let (Some(view), Some(since_ms)) = (readout.view.as_ref(), readout.slate.badge) else {
        return;
    };
    let (window, nodes) = (view.window, view.nodes);
    let (client, scale) = (window::client(ui, window), window::scale(ui, window));
    let stage = Stage::of(ui);
    let (frame, dot, words, look) = badge_box(stage, now_ms() - since_ms, client, scale);
    let Some(scene) = stage.scene(window) else {
        return;
    };
    scene.set_rect(nodes.badge, rect(frame));
    scene.set_rect(nodes.badge_plate, whole(frame));
    scene.set_rect(nodes.dot, rect(dot));
    scene.set_rect(nodes.badge_words, rect(words));
    scene.set_content(nodes.badge_words, Content::Text(look));
}

// Restarts the badge's per-second repaint and the dot's pulse.
fn beat(ui: &mut Ui) {
    still(ui);
    if let Some(view) = ui.slot::<Readout>().view.as_mut() {
        view.pulse_from = peebify_ui::clock::now();
    }
    tick(ui);
    pulse(ui);
}

// Cancels the badge's repaint and pulse timers.
fn still(ui: &mut Ui) {
    let Some(view) = ui.slot::<Readout>().view.as_mut() else {
        return;
    };
    for delay in [view.tick.take(), view.pulse.take()].into_iter().flatten() {
        ui.cancel(delay);
    }
}

// Repaints the badge and arms the next repaint at the next whole second, only while shown.
fn tick(ui: &mut Ui) {
    let readout = ui.slot::<Readout>();
    let (Some(view), Some(since_ms)) = (readout.view.as_mut(), readout.slate.badge) else {
        return;
    };
    view.tick = None;
    if !view.standing.shown {
        return;
    }
    lay_badge(ui);
    let delay = ui.after(until_next_second(now_ms() - since_ms), tick);
    if let Some(view) = ui.slot::<Readout>().view.as_mut() {
        view.tick = Some(delay);
    }
}

// Animates the dot through its current pulse leg and arms the next one, or holds it lit.
fn pulse(ui: &mut Ui) {
    let now = peebify_ui::clock::now();
    let readout = ui.slot::<Readout>();
    let on = readout.slate.badge.is_some();
    let Some(view) = readout.view.as_mut() else {
        return;
    };
    view.pulse = None;
    let (window, dot) = (view.window, view.nodes.dot);
    let runs = on && view.standing.shown && pulses(motion::reduced());
    let leg = pulse_leg(now.saturating_duration_since(view.pulse_from));
    let Some(scene) = Stage::of(ui).scene(window) else {
        return;
    };
    if !runs {
        scene.set(dot, Property::Opacity, 1.0);
        return;
    }
    let (whole, into) = (PULSE_LEG_MS as f32, leg.into.as_secs_f32() * 1_000.0);
    scene.set(dot, Property::Opacity, leg.from + (leg.to - leg.from) * EASE_IN_OUT.y(into / whole));
    let timed = Timed { curve: EASE_IN_OUT, ms: (whole - into).round() as u32 };
    scene.animate(dot, &[(Property::Opacity, leg.to)], timed);
    let delay = ui.after(leg.next, pulse);
    if let Some(view) = ui.slot::<Readout>().view.as_mut() {
        view.pulse = Some(delay);
    }
}

// ------------ Readout Rules ------------
// The game readout's pure half: event decoding, every toast rule, the clock text, the settings rule, the look
// constants, the box arithmetic and its strings.

// ------------ Events ------------
// The capture feedback events as the web readout reads them, the mod loader's and FPS unlocker's failures, and what
// each one does to the toast and the badge.

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Feedback {
    Captured { file: Option<String> },
    CaptureFailed { error: Option<String> },
    RecordStarted { warnings: Vec<String> },
    RecordStopped { file: Option<String>, duration_ms: f64, reason: Option<String> },
    RecordFailed { error: Option<String> },
    ModsFailed,
    FpsFailed,
    Starting,
    ShotBusy,
    ReplaySaved { file: Option<String>, duration_ms: f64 },
    ReplayFailed { error: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Info,
    Warning,
    Error,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Step {
    pub toast: Option<(String, Tone)>,
    pub badge: Option<bool>,
}

// Reads an overlay event into readout feedback, or nothing for events the readout ignores.
pub(crate) fn decode(event: &str, payload: &Value) -> Option<Feedback> {
    let field = |name: &str| payload.get(name).filter(|value| !value.is_null());
    Some(match event {
        "overlay-capture" => Feedback::Captured { file: file_name(field("path")) },
        "overlay-capture-failed" => Feedback::CaptureFailed { error: field("error").map(text_of) },
        "overlay-record-started" => Feedback::RecordStarted {
            warnings: match payload.get("audioWarnings") {
                Some(Value::Array(items)) => items.iter().map(text_of).collect(),
                _ => Vec::new(),
            },
        },
        "overlay-record-stopped" => Feedback::RecordStopped {
            file: file_name(field("path")),
            duration_ms: field("durationMs").map_or(0.0, number_of),
            reason: field("reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.is_empty())
                .map(str::to_string),
        },
        "overlay-record-failed" => Feedback::RecordFailed { error: field("error").map(text_of) },
        "overlay-replay-saved" => Feedback::ReplaySaved {
            file: file_name(field("path")),
            duration_ms: field("durationMs").map_or(0.0, number_of),
        },
        "overlay-replay-failed" => Feedback::ReplayFailed { error: field("error").map(text_of) },
        "overlay-starting" => Feedback::Starting,
        "overlay-shot-busy" => Feedback::ShotBusy,
        "mods-load-failed" => Feedback::ModsFailed,
        "fps-unlock-status" if field("state").and_then(Value::as_str) == Some("failed") => Feedback::FpsFailed,
        _ => return None,
    })
}

// Decides the toast and badge change for feedback, leaving out info toasts when they are off.
pub(crate) fn step(feedback: &Feedback, info_toasts: bool) -> Step {
    let (toast, badge) = match feedback {
        Feedback::Captured { file } => {
            let text = match file {
                Some(name) => tv("hud.savedFile", &[("name", arg(name))]),
                None => t("hud.screenshotSaved"),
            };
            ((text, Tone::Info), None)
        }
        Feedback::CaptureFailed { error } => {
            let text = error.clone().unwrap_or_else(|| t("hud.screenshotFailed"));
            ((text, Tone::Error), None)
        }
        Feedback::RecordStarted { warnings } if !warnings.is_empty() => {
            let text = tv("hud.recordingStartedWarnings", &[("warnings", arg(&warnings.join(" ")))]);
            ((text, Tone::Warning), Some(true))
        }
        Feedback::RecordStarted { .. } => ((t("hud.recordingStarted"), Tone::Info), Some(true)),
        Feedback::RecordStopped { file, duration_ms, reason } => {
            let length = arg(&clock(*duration_ms));
            let saved = match file {
                Some(name) => tv("hud.clipSaved", &[("name", arg(name)), ("length", length)]),
                None => tv("hud.recordingSaved", &[("length", length)]),
            };
            let text = match reason {
                Some(reason) => tv("hud.withReason", &[("reason", arg(reason)), ("saved", Arg::Text(saved))]),
                None => saved,
            };
            ((text, Tone::Info), Some(false))
        }
        Feedback::RecordFailed { error } => {
            let text = error.clone().unwrap_or_else(|| t("hud.recordingFailed"));
            ((text, Tone::Error), Some(false))
        }
        Feedback::ModsFailed => ((t("hud.modsFailed"), Tone::Warning), None),
        Feedback::FpsFailed => ((t("hud.fpsFailed"), Tone::Warning), None),
        Feedback::Starting => ((t("hud.overlayStarting"), Tone::Warning), None),
        Feedback::ShotBusy => ((t("hud.screenshotBusy"), Tone::Warning), None),
        Feedback::ReplaySaved { file, duration_ms } => {
            let length = arg(&clock(*duration_ms));
            let text = match file {
                Some(name) => tv("hud.clipSaved", &[("name", arg(name)), ("length", length)]),
                None => tv("hud.recordingSaved", &[("length", length)]),
            };
            ((text, Tone::Info), None)
        }
        Feedback::ReplayFailed { error } => {
            ((error.clone().unwrap_or_else(|| t("hud.replayFailed")), Tone::Error), None)
        }
    };
    Step {
        toast: Some(toast).filter(|(_, tone)| info_toasts || *tone != Tone::Info),
        badge,
    }
}

// Tells whether info toasts are on, treating a missing or empty setting as on.
pub(crate) fn info_toasts_on(setting: &Value) -> bool {
    match setting {
        Value::Null => true,
        Value::Bool(on) => *on,
        Value::String(text) => text.is_empty() || text == "true",
        _ => false,
    }
}

// Returns the last part of a path value as a file name, or nothing when it is empty.
fn file_name(path: Option<&Value>) -> Option<String> {
    let path = path.map(text_of).unwrap_or_default();
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    (!name.is_empty()).then(|| name.to_string())
}

// Turns a JSON value into text the way a script would, so payloads read the same.
fn text_of(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(on) => on.to_string(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), |n| n.to_string()),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { text_of(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

// Turns a JSON value into a number the way a script would, giving NaN for what is not one.
fn number_of(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(on) => f64::from(u8::from(*on)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) if text.trim().is_empty() => 0.0,
        Value::String(text) => text.trim().parse().unwrap_or(f64::NAN),
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

// ------------ Times ------------
// How long a toast stays, what is left of one seen late, how long one from before the window is replayed.
// Reduced motion drops the toast's rise and the dot's pulse, never the fades.

const TRACKER_HOLD_MS: u64 = 5_000;

pub(crate) const FADE_MS: u32 = 160;
pub(crate) const PULSE_LEG_MS: u32 = 800;
pub(crate) const PULSE_LOW: f32 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Leg {
    pub from: f32,
    pub to: f32,
    pub into: Duration,
    pub next: Duration,
}

// Formats milliseconds as minutes and seconds, rounding to the nearest second.
pub(crate) fn clock(ms: f64) -> String {
    let rounded = (ms / 1000.0 + 0.5).floor();
    let seconds = if rounded.is_finite() && rounded > 0.0 { rounded as u64 } else { 0 };
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

// Builds the badge's recording text from the time since the start.
pub(crate) fn badge_text(since_start_ms: f64) -> String {
    tv("hud.rec", &[("time", arg(&clock(since_start_ms)))])
}

// Returns how long a toast of the tone stays, longer for warnings and errors.
pub(crate) fn dwell(tone: Tone) -> Duration {
    Duration::from_millis(match tone {
        Tone::Info => 2_200,
        Tone::Warning | Tone::Error => 4_500,
    })
}

// Returns how long a toast seen late still stays, or nothing when its time is already over.
pub(crate) fn time_on_screen(tone: Tone, late: Duration) -> Option<Duration> {
    dwell(tone).checked_sub(late).filter(|left| !left.is_zero())
}

// Tells whether a toast from before the window is recent enough to replay.
pub(crate) fn replayed(late: Duration) -> bool {
    late <= Duration::from_millis(TRACKER_HOLD_MS)
}

// Tells whether the badge fades in, which it does only after its first show of a session.
pub(crate) fn badge_fades_in(shown_before: bool) -> bool {
    shown_before
}

// Returns how far the toast rises as it fades, none under reduced motion.
pub(crate) fn toast_rise(reduced: bool) -> f32 {
    if reduced { 0.0 } else { TOAST_RISE }
}

// Tells whether the badge's dot pulses, which it never does under reduced motion.
pub(crate) fn pulses(reduced: bool) -> bool {
    !reduced
}

// Returns the dot's current pulse leg, how far into it and how long until the next.
pub(crate) fn pulse_leg(since_start: Duration) -> Leg {
    let leg = Duration::from_millis(u64::from(PULSE_LEG_MS));
    let count = since_start.as_nanos() / leg.as_nanos();
    let into = Duration::from_nanos((since_start.as_nanos() % leg.as_nanos()) as u64);
    let (from, to) = if count % 2 == 0 { (1.0, PULSE_LOW) } else { (PULSE_LOW, 1.0) };
    Leg { from, to, into, next: leg - into }
}

// ------------ Look ------------
// Every value of hud.css, in CSS px: the two boxes, the tones, the dot, the font stacks and the curves.

pub(crate) type Rgba = (u8, u8, u8, f32);

pub(crate) struct Look {
    pub inset: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub radius: f32,
    pub border: f32,
    pub border_color: Rgba,
    pub fill: Rgba,
    pub text: Rgba,
    pub fonts: &'static [&'static str],
    pub size: f32,
}

pub(crate) const TEXT_FONTS: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];
pub(crate) const MONO_FONTS: &[&str] = &["Cascadia Mono", "Consolas"];
pub(crate) const TEXT_WEIGHT: u16 = 400;

pub(crate) const EASE_POINTS: [f32; 4] = [0.25, 0.1, 0.25, 1.0];
pub(crate) const EASE_IN_OUT_POINTS: [f32; 4] = [0.42, 0.0, 0.58, 1.0];

pub(crate) const TOAST: Look = Look {
    inset: 42.0,
    pad_x: 16.0,
    pad_y: 9.0,
    radius: 10.0,
    border: 1.0,
    border_color: (255, 255, 255, 0.1),
    fill: (10, 10, 14, 0.92),
    text: (255, 255, 255, 0.9),
    fonts: TEXT_FONTS,
    size: 13.0,
};
pub(crate) const TOAST_SHADOW: (f32, f32, f32, f32, Rgba) = (0.0, 10.0, 30.0, -10.0, (0, 0, 0, 0.8));
pub(crate) const TOAST_LINE_HEIGHT: f32 = 1.35;
const TOAST_RISE: f32 = 6.0;
const TOAST_FIT_SHARE: f32 = 0.5;
const TOAST_MAX_SHARE: f32 = 0.6;

pub(crate) const BADGE: Look = Look {
    inset: 18.0,
    pad_x: 11.0,
    pad_y: 5.0,
    radius: 8.0,
    border: 1.0,
    border_color: (239, 68, 68, 0.4),
    fill: (10, 10, 14, 0.85),
    text: (252, 165, 165, 1.0),
    fonts: MONO_FONTS,
    size: 12.0,
};
pub(crate) const BADGE_TRACKING_EM: f32 = 0.02;
pub(crate) const DOT_SIZE: f32 = 7.0;
pub(crate) const DOT_GAP: f32 = 7.0;
pub(crate) const DOT_COLOR: Rgba = (239, 68, 68, 1.0);

// Returns the border and text colours of a toast for its tone.
pub(crate) fn toast_colors(tone: Tone) -> (Rgba, Rgba) {
    match tone {
        Tone::Info => (TOAST.border_color, TOAST.text),
        Tone::Warning => ((245, 158, 11, 0.45), (252, 211, 77, 1.0)),
        Tone::Error => ((239, 68, 68, 0.45), (252, 165, 165, 1.0)),
    }
}

// ------------ Boxes ------------
// Where the toast and the badge sit in a client area of CSS px. A box comes back in client coordinates, and what
// is inside it relative to the box.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

// Returns the width a toast's text wraps at, fitting half the client and never past most of it.
pub(crate) fn toast_wrap(one_line: f32, min_width: f32, client_w: f32) -> f32 {
    let frame = 2.0 * (TOAST.border + TOAST.pad_x);
    let fit = min_width.max(one_line.min(TOAST_FIT_SHARE * client_w - frame));
    fit.min(TOAST_MAX_SHARE * client_w - frame).max(0.0)
}

// Places the toast centred near the bottom of the client and its text inside it.
pub(crate) fn toast_layout(wrap: f32, lines: u32, client_w: f32, client_h: f32) -> (Area, Area) {
    let left = TOAST.border + TOAST.pad_x;
    let top = TOAST.border + TOAST.pad_y;
    let text_h = lines as f32 * TOAST.size * TOAST_LINE_HEIGHT;
    let w = wrap + 2.0 * left;
    let h = text_h + 2.0 * top;
    let frame = Area { x: client_w / 2.0 - w / 2.0, y: client_h - TOAST.inset - h, w, h };
    (frame, Area { x: left, y: top, w: wrap, h: text_h })
}

// Moves the toast's box to its centre and returns the shift that puts it back, for the fade's anchor.
pub(crate) fn toast_anchor(frame: Area) -> (Area, f32) {
    (Area { x: frame.x + frame.w / 2.0, ..frame }, -frame.w / 2.0)
}

// Places the badge in the bottom right corner with its dot and text inside it.
pub(crate) fn badge_layout(text_w: f32, text_h: f32, client_w: f32, client_h: f32) -> (Area, Area, Area) {
    let left = BADGE.border + BADGE.pad_x;
    let top = BADGE.border + BADGE.pad_y;
    let inner = text_h.max(DOT_SIZE);
    let w = text_w + DOT_SIZE + DOT_GAP + 2.0 * left;
    let h = inner + 2.0 * top;
    let frame = Area { x: client_w - BADGE.inset - w, y: client_h - BADGE.inset - h, w, h };
    let dot = Area { x: left, y: top + (inner - DOT_SIZE) / 2.0, w: DOT_SIZE, h: DOT_SIZE };
    let text = Area { x: left + DOT_SIZE + DOT_GAP, y: top + (inner - text_h) / 2.0, w: text_w, h: text_h };
    (frame, dot, text)
}

// ------------ Strings ------------
// The ten hud.* strings come from the launcher's one string table in the active language, each time one is shown.
// A value goes in as written and is never filled again.

// Wraps a value as plain text for a string, so it is never filled in again.
fn arg(value: &str) -> Arg {
    Arg::Text(value.to_string())
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use peebify_ui::thread::Running;
    use serde_json::json;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow, IsWindowVisible};

    use super::*;

    // ------------ Readout Tests ------------
    // The toast and badge state, the placement and the counters as plain values, the two boxes measured with real text
    // and no window, and a whole session on a real UI thread behind a window that is never shown.

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    fn step_of(event: &str, payload: Value) -> Step {
        super::step(&super::decode(event, &payload).unwrap(), true)
    }

    fn ask<R: Send + 'static>(running: &Running, job: impl FnOnce(&mut Ui) -> R + Send + 'static) -> R {
        let (answer, answered) = mpsc::channel();
        running.poster().post(move |ui| {
            let _ = answer.send(job(ui));
        });
        answered.recv_timeout(LONG_WAIT).unwrap()
    }

    fn soon(holds: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + LONG_WAIT;
        while !holds() && Instant::now() < deadline {
            std::thread::sleep(ms(5));
        }
        holds()
    }

    fn size_of(hwnd: isize) -> (i32, i32) {
        let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetClientRect(hwnd as HWND, &mut area) };
        (area.right - area.left, area.bottom - area.top)
    }

    #[test]
    fn a_window_opened_during_a_recording_shows_the_badge_from_its_real_start() {
        let mut slate = Slate::default();
        slate.opened(true, 1_700_000_000_000, 1_700_000_065_000);
        assert_eq!(slate.badge, Some(1_700_000_000_000));
        slate.take(step_of("overlay-record-started", json!({})), Instant::now(), 1_700_000_064_000);
        assert_eq!(slate.badge, Some(1_700_000_064_000));
        slate.opened(true, 1_700_000_000_000, 1_700_000_065_000);
        assert_eq!(slate.badge, Some(1_700_000_000_000));
        slate.opened(true, 0, 1_700_000_065_000);
        assert_eq!(slate.badge, Some(1_700_000_065_000));
    }

    #[test]
    fn a_badge_left_on_by_a_missed_stop_is_cleared_when_a_window_opens() {
        let mut slate = Slate::default();
        let turned = slate.take(step_of("overlay-record-started", json!({})), Instant::now(), 5_000);
        assert_eq!((turned, slate.badge), ((true, Some(true)), Some(5_000)));
        slate.opened(false, 0, 9_000);
        assert_eq!(slate.badge, None);
        assert!(slate.waiting());

        let stopped = step_of("overlay-record-stopped", json!({ "durationMs": 1 }));
        assert_eq!(slate.take(stopped, Instant::now(), 9_500), (true, Some(false)));
        assert_eq!(slate.badge, None);
    }

    #[test]
    fn a_toast_past_its_dwell_is_dropped_not_shown_late() {
        let at = Instant::now();
        let mut slate = Slate::default();
        slate.take(step_of("overlay-capture", json!({})), at, 0);
        assert_eq!(slate.appear(at + ms(2_201)), None);
        assert!(slate.toast.is_none() && !slate.waiting());

        slate.take(step_of("overlay-capture-failed", json!({ "error": "no window" })), at, 0);
        assert_eq!(slate.appear(at + ms(750)), Some(ms(3_750)));
        assert_eq!(slate.toast.as_ref().unwrap().until, Some(at + ms(4_500)));
        assert_eq!(slate.appear(at + ms(900)), None);
        assert!(slate.toast.is_some());

        slate.take(step_of("overlay-capture", json!({})), at, 0);
        assert_eq!(slate.appear(at + ms(1_000)), Some(ms(1_200)));

        slate.take(step_of("overlay-capture-failed", json!({})), at, 0);
        assert_eq!(slate.appear(at + ms(4_500)), None);
        assert!(slate.toast.is_none());
    }

    #[test]
    fn the_first_feedback_of_a_session_is_shown_although_no_window_existed() {
        let at = Instant::now();
        let mut slate = Slate::default();
        let saved = step_of("overlay-capture", json!({ "path": "C:\\shots\\a.png" }));
        assert_eq!(slate.take(saved, at, 0), (true, None));
        assert!(slate.waiting());
        slate.built(at + ms(300));
        slate.opened(false, 0, 300);
        assert!(slate.waiting());
        assert_eq!(slate.appear(at + ms(500)), Some(ms(2_000)));
        let toast = slate.toast.as_ref().unwrap();
        assert_eq!((toast.text.as_str(), toast.tone, toast.until), ("Saved a.png", Tone::Info, Some(at + ms(2_500))));
        assert!(!slate.waiting());
        slate.built(at + ms(600));
        assert_eq!(slate.toast.as_ref().unwrap().until, Some(at + ms(2_500)));
        assert!(slate.leave());
        assert!(slate.toast.is_none() && !slate.leave());

        slate.take(step_of("overlay-capture-failed", json!({})), at, 0);
        slate.built(at + ms(5_000));
        assert_eq!(slate.appear(at + ms(5_000)), Some(ms(4_500)));
        slate.take(step_of("overlay-capture-failed", json!({})), at, 0);
        slate.built(at + ms(5_001));
        assert!(slate.toast.is_none());
    }

    #[test]
    fn a_new_toast_takes_the_slot_and_an_info_toast_that_is_off_leaves_it_alone() {
        let at = Instant::now();
        let mut slate = Slate::default();
        slate.take(step_of("overlay-capture-failed", json!({ "error": "first" })), at, 0);
        assert_eq!(slate.appear(at), Some(ms(4_500)));
        let off = super::step(&super::decode("overlay-record-started", &json!({})).unwrap(), false);
        assert_eq!(slate.take(off, at + ms(100), 100), (false, Some(true)));
        let kept = slate.toast.as_ref().unwrap();
        assert_eq!((kept.text.as_str(), kept.until, slate.badge), ("first", Some(at + ms(4_500)), Some(100)));

        slate.take(step_of("overlay-capture", json!({})), at + ms(200), 200);
        let newer = slate.toast.as_ref().unwrap();
        assert_eq!((newer.text.as_str(), newer.tone, newer.until), ("Screenshot saved", Tone::Info, None));
        assert!(!slate.leave());
        assert!(slate.waiting());
    }

    #[test]
    fn the_newest_placement_of_a_turn_is_the_one_made() {
        let first = Px { x: 0, y: 0, w: 1920, h: 1080 };
        let second = Px { x: 10, y: 20, w: 1280, h: 720 };
        let mut standing = Standing { rect: first, ..Standing::default() };
        assert_eq!(standing.ask(Some(first), Some(false), false), None);
        assert_eq!(standing.due(), None);

        assert_eq!(standing.ask(Some(second), None, false), None);
        assert_eq!(standing.ask(Some(first), Some(true), false), Some(true));
        assert_eq!(standing.ask(Some(second), Some(true), true), None);
        assert_eq!(standing.due(), Some(Move::Place(second, true)));
        assert_eq!(standing.due(), None);

        assert_eq!(standing.ask(None, None, true), None);
        assert_eq!(standing.due(), Some(Move::Raise));
        assert_eq!(standing.ask(None, Some(false), true), Some(false));
        assert_eq!(standing.due(), Some(Move::Place(second, false)));
        assert_eq!(standing.ask(None, None, true), None);
        assert_eq!(standing.due(), None);
    }

    #[test]
    fn the_badge_is_painted_again_at_each_whole_second_since_its_start() {
        assert_eq!(until_next_second(0), ms(1_000));
        assert_eq!(until_next_second(1), ms(999));
        assert_eq!(until_next_second(999), ms(1));
        assert_eq!(until_next_second(65_250), ms(750));
        assert_eq!(until_next_second(-250), ms(250));
        assert_eq!(super::badge_text(64_995.0), super::badge_text(65_020.0));
    }

    #[test]
    fn the_session_line_counts_shows_and_the_turns_run_while_hidden() {
        let mut tally = Tally { hidden_from: Some(10), ..Tally::default() };
        tally.showed(11);
        assert_eq!((tally.shown, tally.hidden_turns), (1, 0));
        tally.hidden_from = Some(40);
        tally.showed(44);
        assert_eq!((tally.shown, tally.hidden_turns), (2, 3));
        tally.ended(90);
        assert_eq!(tally.hidden_turns, 3);
        tally.hidden_from = Some(90);
        tally.ended(92);
        assert_eq!(tally.hidden_turns, 4);
        let line = tally.line(Activations::default());
        assert!(line.contains("shown 2 times"), "{line}");
        assert!(line.contains("activations 0, focus 0, frame activations 0, held the foreground: no"), "{line}");
        assert!(line.ends_with("turns while hidden 4)"), "{line}");
        tally.held_foreground = true;
        let counted = Activations { activate: 1, focus: 2, nc_activate: 3 };
        assert!(tally.line(counted).contains("activations 1, focus 2, frame activations 3, held the foreground: yes"));
    }

    #[test]
    fn the_boxes_are_measured_with_real_text_and_a_long_toast_wraps_at_half_the_client_width() {
        let mut stage = Stage::default();
        let client = Rect { x: 0.0, y: 0.0, w: 800.0, h: 450.0 };
        let line = TOAST.size * super::TOAST_LINE_HEIGHT;
        let warning = "Recording started. No game audio in this clip: the game process was not found. \
                       No Discord audio in this clip: Discord is not running.";
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let (frame, words, look) = toast_box(&mut stage, "Screenshot saved", Tone::Info, client, scale);
            assert!(frame.w > 100.0 && frame.w < 180.0, "at {scale}: {frame:?}");
            assert!((frame.h - (line + 20.0)).abs() < 0.01, "at {scale}: {frame:?}");
            assert!((frame.x + frame.w / 2.0 - 400.0).abs() < 0.01 && (frame.y + frame.h - 408.0).abs() < 0.01);
            assert_eq!((words.x, words.y, Some(words.w), look.centered), (17.0, 10.0, look.wrap, true));

            let (frame, words, look) = toast_box(&mut stage, warning, Tone::Warning, client, scale);
            assert!((frame.w - 400.0).abs() < 0.01, "at {scale}: {frame:?}");
            let lines = stage.measure(&look, scale).lines;
            assert!(lines >= 2, "at {scale}: {lines} lines");
            assert!((words.h - lines as f32 * line).abs() < 0.01, "at {scale}: {words:?}");
            assert_eq!(look.color, Color { r: 252, g: 211, b: 77, a: 1.0 });

            let (frame, _, _) = toast_box(&mut stage, "", Tone::Error, client, scale);
            assert_eq!((frame.w, frame.h), (34.0, 20.0), "at {scale}");

            let (frame, dot, words, look) = badge_box(&mut stage, 65_000, client, scale);
            assert_eq!(
                (look.text.as_str(), look.line_height, look.tracking_em),
                ("REC 1:05", LineHeight::Normal, 0.02)
            );
            assert!((frame.x + frame.w - 782.0).abs() < 0.01 && (frame.y + frame.h - 432.0).abs() < 0.01);
            assert!(words.w > 40.0 && words.w < 80.0 && words.h >= 12.0, "at {scale}: {words:?}");
            assert_eq!((dot.x, dot.w, words.x), (12.0, 7.0, 26.0));
            assert!((dot.y + dot.h / 2.0 - frame.h / 2.0).abs() < 0.01, "at {scale}: {dot:?} in {frame:?}");
        }
        let black = Color { r: 0, g: 0, b: 0, a: 0.8 };
        let plate = toast_plate(Tone::Error);
        let red = Color { r: 239, g: 68, b: 68, a: 0.45 };
        assert_eq!(plate.border, Some(Border { width: 1.0, color: red, sides: Sides::all(), dashed: false }));
        let shadow = Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: black, inset: false };
        assert_eq!((plate.shadows, plate.radius), (vec![shadow], Corners::all(10.0)));
        assert_eq!((badge_plate().shadows, dot_plate().radius), (Vec::new(), Corners::all(3.5)));
        assert_eq!(dot_plate().border, None);
        let badge = badge_words("REC");
        assert_eq!((badge.text.as_str(), badge.wrap, badge.tabular), ("REC", None, true));
        assert_eq!(badge.language, Cow::<str>::Owned(text::text_language()));
        assert_eq!((EASE, FADE.ms), (Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, 160));
        assert_eq!(EASE_IN_OUT, Curve { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 });
    }

    #[test]
    fn a_session_runs_behind_a_window_that_is_never_shown() {
        let running = peebify_ui::thread::start(|_| {}).unwrap();
        assert!(running.wait_ready(LONG_WAIT));
        let title = format!("peebify-readout-test-{}", std::process::id());
        let first = Px { x: 0, y: 0, w: 800, h: 450 };

        let hwnd = ask(&running, move |ui| {
            let saved = step_of("overlay-capture", json!({ "path": "D:/Captures/first.png" }));
            received(ui, saved, Instant::now(), now_ms());
            placed(ui, Some(first), Some(true), true);
            prepared(ui);
            closed(ui);
            assert!(ui.slot::<Readout>().view.is_none());
            assert!(ui.slot::<Readout>().slate.waiting());
            let hwnd = build(ui, &title, first).unwrap();
            renew(ui);
            prepared(ui);
            hwnd
        });
        assert!(unsafe { IsWindow(hwnd as HWND) } != 0);

        ask(&running, |ui| {
            received(ui, step_of("overlay-record-started", json!({})), Instant::now(), now_ms() - 65_000);
            placed(ui, Some(Px { x: 10, y: 20, w: 1280, h: 720 }), Some(false), true);
            placed(ui, None, None, true);
        });
        assert!(soon(|| size_of(hwnd) == (1280, 720)));
        let (waiting, badge, armed, shown, counted) = ask(&running, |ui| {
            let readout = ui.slot::<Readout>();
            let view = readout.view.as_ref().unwrap();
            let armed = view.leave.is_some() || view.tick.is_some() || view.pulse.is_some();
            let (waiting, badge, shown, window) =
                (readout.slate.waiting(), readout.slate.badge, view.standing.shown, view.window);
            let (client, scale) = (window::client(ui, window), window::scale(ui, window));
            assert_eq!(client, Rect { x: 0.0, y: 0.0, w: 1280.0 / scale, h: 720.0 / scale });
            (waiting, badge.is_some(), armed, shown, window::activations(ui, window))
        });
        assert!(waiting && badge && !armed && !shown);
        assert_eq!(counted, Activations::default());

        let (in_view, out_of_view) = ask(&running, |ui| {
            let armed = |ui: &mut Ui| {
                let view = ui.slot::<Readout>().view.as_ref().unwrap();
                (view.leave.is_some(), view.tick.is_some(), view.pulse.is_some())
            };
            ui.slot::<Readout>().view.as_mut().unwrap().standing.shown = true;
            came_into_view(ui);
            appear(ui, Instant::now());
            assert!(!ui.slot::<Readout>().slate.waiting());
            let in_view = armed(ui);
            went_out_of_view(ui);
            ui.slot::<Readout>().view.as_mut().unwrap().standing.shown = false;
            (in_view, armed(ui))
        });
        assert_eq!(in_view, (true, true, !motion::reduced()));
        assert_eq!(out_of_view, (false, false, false));
        assert!(unsafe { IsWindowVisible(hwnd as HWND) } == 0);

        ask(&running, |ui| {
            let stopped = step_of("overlay-record-stopped", json!({ "durationMs": 65_000 }));
            received(ui, stopped, Instant::now(), now_ms());
            let readout = ui.slot::<Readout>();
            assert!(readout.slate.badge.is_none() && readout.slate.waiting());
            closed(ui);
            closed(ui);
            assert!(ui.slot::<Readout>().view.is_none());
        });
        assert!(soon(|| unsafe { IsWindow(hwnd as HWND) } == 0));
        assert!(running.stop(LONG_WAIT));
    }
}

#[cfg(test)]
mod hud_rules_tests {
    use serde_json::json;

    use crate::views::text::{has, interpolate};

    use super::*;

    // ------------ Readout Rules Tests ------------
    // Every rule against the payload shapes and the web readout's values (hud.css, main.ts and the hud strings), pinned
    // here as numbers, plus the backend lines the readout depends on.

    const OVERLAY: &str = include_str!("mod.rs");

    const WEB_STRINGS: [(&str, &str, &[&str]); 10] = [
        ("hud.savedFile", "Saved {name}", &["name"]),
        ("hud.screenshotSaved", "Screenshot saved", &[]),
        ("hud.screenshotFailed", "The screenshot failed.", &[]),
        ("hud.recordingStarted", "Recording started", &[]),
        ("hud.recordingStartedWarnings", "Recording started. {warnings}", &["warnings"]),
        ("hud.clipSaved", "Saved {name} · {length}", &["name", "length"]),
        ("hud.recordingSaved", "Recording saved · {length}", &["length"]),
        ("hud.withReason", "{reason} {saved}", &["reason", "saved"]),
        ("hud.recordingFailed", "Recording failed.", &[]),
        ("hud.rec", "REC {time}", &["time"]),
    ];

    fn toast_of(event: &str, payload: Value) -> Option<(String, Tone)> {
        step(&decode(event, &payload).unwrap(), true).toast
    }

    fn text_of_toast(event: &str, payload: Value) -> String {
        toast_of(event, payload).unwrap().0
    }

    fn texts(values: &[(&'static str, &str)]) -> Vec<(&'static str, Arg)> {
        values.iter().map(|(name, value)| (*name, arg(value))).collect()
    }

    fn placeholders(text: &str) -> Vec<&str> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let close = rest[open..].find('}').unwrap() + open;
            found.push(&rest[open + 1..close]);
            rest = &rest[close + 1..];
        }
        found
    }

    fn physical(area: Area, scale: f32) -> (i32, i32, i32, i32) {
        let left = (area.x * scale).round() as i32;
        let top = (area.y * scale).round() as i32;
        let right = ((area.x + area.w) * scale).round() as i32;
        let bottom = ((area.y + area.h) * scale).round() as i32;
        (left, top, right - left, bottom - top)
    }

    #[test]
    fn each_feedback_event_decodes_from_the_payload_the_backend_sends() {
        let cases = [
            (
                "overlay-capture",
                json!({ "path": "C:\\Captures\\genshin\\Genshin 2026-11-12.png", "gameId": "genshin" }),
                Some(Feedback::Captured { file: Some("Genshin 2026-11-12.png".to_string()) }),
            ),
            (
                "overlay-capture-failed",
                json!({ "error": "No game is running." }),
                Some(Feedback::CaptureFailed { error: Some("No game is running.".to_string()) }),
            ),
            (
                "overlay-record-started",
                json!({ "path": "C:\\Clips\\a.mp4", "audioWarnings": ["No microphone."] }),
                Some(Feedback::RecordStarted { warnings: vec!["No microphone.".to_string()] }),
            ),
            (
                "overlay-record-stopped",
                json!({ "path": "C:\\Clips\\a.mp4", "durationMs": 61_500, "reason": null }),
                Some(Feedback::RecordStopped { file: Some("a.mp4".to_string()), duration_ms: 61_500.0, reason: None }),
            ),
            (
                "overlay-record-failed",
                json!({ "gameId": "genshin", "error": "Recording failed (disk full). Nothing was saved." }),
                Some(Feedback::RecordFailed {
                    error: Some("Recording failed (disk full). Nothing was saved.".to_string()),
                }),
            ),
            ("overlay-record-starting", json!({ "gameId": "genshin" }), None),
            ("overlay-record-cancelled", json!({ "gameId": "genshin" }), None),
            ("overlay-capture-deleted", json!({ "path": "C:\\a.png" }), None),
            ("mods-load-failed", json!({ "gameId": "zzz", "error": "e", "message": "m" }), Some(Feedback::ModsFailed)),
            (
                "fps-unlock-status",
                json!({ "gameId": "genshin", "state": "failed", "error": "e" }),
                Some(Feedback::FpsFailed),
            ),
            ("fps-unlock-status", json!({ "gameId": "genshin", "state": "ready", "error": null }), None),
            ("fps-unlock-status", json!({ "gameId": "genshin", "state": "idle" }), None),
        ];
        for (event, payload, wanted) in cases {
            assert_eq!(decode(event, &payload), wanted, "{event}");
        }
        assert_eq!(decode("overlay-capture", &Value::Null), Some(Feedback::Captured { file: None }));
        assert_eq!(
            decode("overlay-record-started", &json!("text")),
            Some(Feedback::RecordStarted { warnings: vec![] })
        );
        assert_eq!(
            decode("overlay-record-started", &json!({ "audioWarnings": [1, null, true] })),
            Some(Feedback::RecordStarted { warnings: vec!["1".into(), "null".into(), "true".into()] })
        );
        assert_eq!(
            decode("overlay-record-stopped", &json!({ "durationMs": " 61500 " })),
            Some(Feedback::RecordStopped { file: None, duration_ms: 61_500.0, reason: None })
        );
        assert_eq!(
            decode("overlay-capture-failed", &json!({ "error": 404 })),
            Some(Feedback::CaptureFailed { error: Some("404".into()) })
        );
    }

    #[test]
    fn a_saved_screenshot_shows_its_file_name_without_the_folder() {
        let shot = |path: &str| text_of_toast("overlay-capture", json!({ "path": path }));
        assert_eq!(shot("C:\\Users\\a\\Pictures\\Peebify\\genshin\\shot 1.png"), "Saved shot 1.png");
        assert_eq!(shot("D:/captures/genshin/shot.jpg"), "Saved shot.jpg");
        assert_eq!(shot("C:\\mixed/folders\\shot.png"), "Saved shot.png");
        assert_eq!(shot("shot.png"), "Saved shot.png");
        assert_eq!(toast_of("overlay-capture", json!({ "path": "a.png" })).unwrap().1, Tone::Info);
    }

    #[test]
    fn a_screenshot_path_with_no_file_name_says_screenshot_saved() {
        for payload in [json!({}), json!({ "path": null }), json!({ "path": "" }), json!({ "path": "C:\\captures\\" })]
        {
            assert_eq!(text_of_toast("overlay-capture", payload), "Screenshot saved");
        }
    }

    #[test]
    fn a_failed_capture_shows_the_backend_error_as_written() {
        let toast = toast_of("overlay-capture-failed", json!({ "error": "Could not create the captures folder" }));
        assert_eq!(toast, Some(("Could not create the captures folder".to_string(), Tone::Error)));
        assert_eq!(text_of_toast("overlay-capture-failed", json!({ "error": "" })), "");
    }

    #[test]
    fn a_failed_capture_with_no_error_uses_the_translated_text() {
        for payload in [json!({}), json!({ "error": null }), Value::Null] {
            assert_eq!(text_of_toast("overlay-capture-failed", payload.clone()), "The screenshot failed.");
            assert_eq!(text_of_toast("overlay-record-failed", payload), "Recording failed.");
        }
    }

    #[test]
    fn newlines_and_runs_of_spaces_in_a_message_are_kept() {
        let error = "First line.\n  Second   line. ";
        assert_eq!(text_of_toast("overlay-record-failed", json!({ "error": error })), error);
    }

    #[test]
    fn recording_started_with_audio_warnings_is_a_warning_joined_by_spaces() {
        let payload = json!({ "path": "a.mp4", "audioWarnings": ["No microphone.", "Game audio is muted."] });
        let shown = step(&decode("overlay-record-started", &payload).unwrap(), true);
        assert_eq!(
            shown,
            Step {
                toast: Some(("Recording started. No microphone. Game audio is muted.".to_string(), Tone::Warning)),
                badge: Some(true),
            }
        );
        for payload in [json!({ "audioWarnings": [] }), json!({ "audioWarnings": "No microphone." }), json!({})] {
            let shown = step(&decode("overlay-record-started", &payload).unwrap(), true);
            assert_eq!(shown, Step { toast: Some(("Recording started".to_string(), Tone::Info)), badge: Some(true) });
        }
    }

    #[test]
    fn a_stopped_recording_with_a_reason_puts_the_reason_first() {
        let payload = json!({
            "path": "C:\\Clips\\genshin\\clip.mp4",
            "durationMs": 61_500,
            "reason": "Recording stopped early (the game closed). The clip was saved up to that point.",
        });
        let shown = step(&decode("overlay-record-stopped", &payload).unwrap(), true);
        assert_eq!(
            shown,
            Step {
                toast: Some((
                    "Recording stopped early (the game closed). The clip was saved up to that point. Saved clip.mp4 · 1:02"
                        .to_string(),
                    Tone::Info,
                )),
                badge: Some(false),
            }
        );
        assert_eq!(
            text_of_toast("overlay-record-stopped", json!({ "durationMs": 7_000, "reason": "Stopped." })),
            "Stopped. Recording saved · 0:07"
        );
    }

    #[test]
    fn an_empty_or_non_text_reason_is_ignored() {
        for reason in [json!(""), json!(null), json!(5), json!(true), json!(["a"])] {
            let payload = json!({ "path": "clip.mp4", "durationMs": 3_000, "reason": reason });
            assert_eq!(text_of_toast("overlay-record-stopped", payload), "Saved clip.mp4 · 0:03");
        }
    }

    #[test]
    fn a_missing_duration_reads_zero() {
        for payload in
            [json!({}), json!({ "durationMs": null }), json!({ "durationMs": "soon" }), json!({ "durationMs": {} })]
        {
            assert_eq!(text_of_toast("overlay-record-stopped", payload), "Recording saved · 0:00");
        }
    }

    #[test]
    fn the_clip_length_rounds_to_the_nearest_second_and_minutes_are_not_capped() {
        assert_eq!(clock(1_499.0), "0:01");
        assert_eq!(clock(1_500.0), "0:02");
        assert_eq!(clock(499.0), "0:00");
        assert_eq!(clock(59_499.0), "0:59");
        assert_eq!(clock(59_500.0), "1:00");
        assert_eq!(clock(4_503_000.0), "75:03");
        assert_eq!(clock(36_000_000.0), "600:00");
        assert_eq!(clock(-2_000.0), "0:00");
        assert_eq!(clock(-500.0), "0:00");
        assert_eq!(clock(f64::NAN), "0:00");
        assert_eq!(clock(f64::INFINITY), "0:00");
    }

    #[test]
    fn the_rec_timer_counts_from_the_recording_start() {
        assert_eq!(badge_text(0.0), "REC 0:00");
        assert_eq!(badge_text(7_000.0), "REC 0:07");
        assert_eq!(badge_text(725_000.0), "REC 12:05");
        assert_eq!(badge_text(4_503_000.0), "REC 75:03");
    }

    #[test]
    fn the_shot_toast_setting_reads_the_way_get_settings_presents_it() {
        let on = [Value::Null, json!(true), json!(""), json!("true")];
        let off =
            [json!(false), json!("false"), json!("yes"), json!("True"), json!(1), json!(0), json!({}), json!([true])];
        for setting in on {
            assert!(info_toasts_on(&setting), "{setting} should be on");
        }
        for setting in off {
            assert!(!info_toasts_on(&setting), "{setting} should be off");
        }
    }

    #[test]
    fn the_shot_toast_setting_drops_info_toasts_only() {
        let cases = [
            ("overlay-capture", json!({ "path": "a.png" }), false, None),
            ("overlay-capture-failed", json!({ "error": "x" }), true, None),
            ("overlay-record-started", json!({ "audioWarnings": [] }), false, Some(true)),
            ("overlay-record-started", json!({ "audioWarnings": ["w"] }), true, Some(true)),
            ("overlay-record-stopped", json!({ "durationMs": 1_000 }), false, Some(false)),
            ("overlay-record-failed", json!({ "error": "x" }), true, Some(false)),
        ];
        for (event, payload, kept, badge) in cases {
            let feedback = decode(event, &payload).unwrap();
            let quiet = step(&feedback, false);
            let loud = step(&feedback, true);
            assert_eq!(quiet.toast.is_some(), kept, "{event}");
            assert!(loud.toast.is_some(), "{event}");
            assert_eq!(quiet.badge, badge, "{event}");
            assert_eq!(loud.badge, badge, "{event}");
            if kept {
                assert_eq!(quiet.toast, loud.toast, "{event}");
            }
        }
    }

    #[test]
    fn info_toasts_stay_2200_ms_and_warnings_and_errors_4500_ms() {
        assert_eq!(dwell(Tone::Info), Duration::from_millis(2_200));
        assert_eq!(dwell(Tone::Warning), Duration::from_millis(4_500));
        assert_eq!(dwell(Tone::Error), Duration::from_millis(4_500));
    }

    #[test]
    fn the_tracker_holds_the_window_as_long_as_the_overlay_says() {
        let hold = OVERLAY
            .lines()
            .find_map(|line| line.trim().strip_prefix("const FEEDBACK_HOLD_MS: i64 = "))
            .unwrap();
        assert_eq!(hold.trim_end_matches(';').replace('_', "").parse::<u64>().unwrap(), TRACKER_HOLD_MS);
    }

    #[test]
    fn a_late_toast_has_only_what_is_left_of_its_time_counted_from_the_event() {
        let ms = Duration::from_millis;
        assert_eq!(time_on_screen(Tone::Error, ms(0)), Some(ms(4_500)));
        assert_eq!(time_on_screen(Tone::Error, ms(340)), Some(ms(4_160)));
        assert_eq!(time_on_screen(Tone::Warning, ms(750)), Some(ms(3_750)));
        assert_eq!(time_on_screen(Tone::Error, ms(4_499)), Some(ms(1)));
        assert_eq!(time_on_screen(Tone::Error, ms(4_500)), None);
        assert_eq!(time_on_screen(Tone::Error, ms(4_600)), None);
        assert_eq!(time_on_screen(Tone::Info, ms(0)), Some(ms(2_200)));
        assert_eq!(time_on_screen(Tone::Info, ms(1_000)), Some(ms(1_200)));
        assert_eq!(time_on_screen(Tone::Info, ms(2_200)), None);
        assert_eq!(time_on_screen(Tone::Info, ms(2_201)), None);
        for tone in [Tone::Info, Tone::Warning, Tone::Error] {
            for late in (0..dwell(tone).as_millis() as u64).step_by(50) {
                assert_eq!(time_on_screen(tone, ms(late)).map(|left| left + ms(late)), Some(dwell(tone)));
            }
        }
    }

    #[test]
    fn a_toast_from_before_the_window_is_replayed_within_the_tracker_hold() {
        let ms = Duration::from_millis;
        assert!(replayed(ms(0)));
        assert!(replayed(ms(TRACKER_HOLD_MS)));
        assert!(!replayed(ms(TRACKER_HOLD_MS + 1)));
    }

    #[test]
    fn the_first_badge_of_a_session_appears_at_once_and_later_ones_fade() {
        assert!(!badge_fades_in(false));
        assert!(badge_fades_in(true));
    }

    #[test]
    fn pulse_legs_do_not_drift_over_a_thousand_late_timers() {
        let leg = Duration::from_millis(u64::from(PULSE_LEG_MS));
        let mut now = Duration::ZERO;
        let mut late = Duration::ZERO;
        for index in 0..1_000u32 {
            let shown = pulse_leg(now);
            let (from, to) = if index % 2 == 0 { (1.0, PULSE_LOW) } else { (PULSE_LOW, 1.0) };
            assert_eq!((shown.from, shown.to), (from, to), "leg {index}");
            assert_eq!(shown.into, late, "leg {index}");
            assert_eq!(now + shown.next, leg * (index + 1), "leg {index}");
            late = Duration::from_micros(u64::from(index * 7_919 % 120_001));
            now += shown.next + late;
        }
        assert_eq!(now - late, leg * 1_000);
    }

    #[test]
    fn the_toast_look_matches_the_web_hud() {
        assert_eq!((TOAST.inset, TOAST_FIT_SHARE, TOAST_MAX_SHARE, TOAST_RISE), (42.0, 0.5, 0.6, 6.0));
        assert_eq!((TOAST.pad_y, TOAST.pad_x, TOAST.radius, TOAST.border), (9.0, 16.0, 10.0, 1.0));
        assert_eq!((TOAST.border_color, TOAST.fill), ((255, 255, 255, 0.1), (10, 10, 14, 0.92)));
        assert_eq!(TOAST_SHADOW, (0.0, 10.0, 30.0, -10.0, (0, 0, 0, 0.8)));
        assert_eq!((TOAST.text, TOAST.size, TOAST_LINE_HEIGHT), ((255, 255, 255, 0.9), 13.0, 1.35));
        assert_eq!((TOAST.fonts, TEXT_WEIGHT), (TEXT_FONTS, 400));
    }

    #[test]
    fn the_toast_tones_match_the_web_hud() {
        assert_eq!(toast_colors(Tone::Info), ((255, 255, 255, 0.1), (255, 255, 255, 0.9)));
        assert_eq!(toast_colors(Tone::Info), (TOAST.border_color, TOAST.text));
        assert_eq!(toast_colors(Tone::Warning), ((245, 158, 11, 0.45), (252, 211, 77, 1.0)));
        assert_eq!(toast_colors(Tone::Error), ((239, 68, 68, 0.45), (252, 165, 165, 1.0)));
    }

    #[test]
    fn the_rec_badge_look_matches_the_web_hud() {
        assert_eq!((BADGE.inset, DOT_GAP, BADGE.pad_y, BADGE.pad_x), (18.0, 7.0, 5.0, 11.0));
        assert_eq!((BADGE.radius, BADGE.border, BADGE.border_color), (8.0, 1.0, (239, 68, 68, 0.4)));
        assert_eq!((BADGE.fill, BADGE.text), ((10, 10, 14, 0.85), (252, 165, 165, 1.0)));
        assert_eq!((BADGE.size, BADGE_TRACKING_EM, BADGE.fonts), (12.0, 0.02, MONO_FONTS));
        assert_eq!((DOT_SIZE, DOT_COLOR), (7.0, (239, 68, 68, 1.0)));
    }

    #[test]
    fn the_hud_fonts_and_curves_match_the_web_hud() {
        assert_eq!(TEXT_FONTS, ["Segoe UI Variable Text", "Segoe UI"]);
        assert_eq!(MONO_FONTS, ["Cascadia Mono", "Consolas"]);
        assert_eq!(EASE_POINTS, [0.25, 0.1, 0.25, 1.0]);
        assert_eq!(EASE_IN_OUT_POINTS, [0.42, 0.0, 0.58, 1.0]);
        assert_eq!((FADE_MS, 2 * PULSE_LEG_MS, PULSE_LOW), (160, 1_600, 0.3));
    }

    #[test]
    fn reduced_motion_drops_the_rise_and_the_pulse_and_keeps_the_fades() {
        assert_eq!((toast_rise(false), toast_rise(true)), (6.0, 0.0));
        assert_eq!((pulses(false), pulses(true)), (true, false));
        assert_eq!(FADE_MS, 160);
    }

    #[test]
    fn the_ten_hud_strings_match_the_web_hud_in_english() {
        for (key, text, _) in WEB_STRINGS {
            assert!(has(key), "{key}");
            assert_eq!(t(key), text, "{key}");
        }
        assert!(!has("hud.nothing"));
    }

    #[test]
    fn the_placeholders_the_hud_fills_are_the_ones_each_string_names() {
        for (key, _, names) in WEB_STRINGS {
            assert_eq!(placeholders(&t(key)), names, "{key}");
        }
        let shown = [
            text_of_toast("overlay-capture", json!({ "path": "a.png" })),
            text_of_toast("overlay-capture", json!({})),
            text_of_toast("overlay-capture-failed", json!({})),
            text_of_toast("overlay-record-started", json!({})),
            text_of_toast("overlay-record-started", json!({ "audioWarnings": ["w"] })),
            text_of_toast("overlay-record-stopped", json!({ "path": "a.mp4", "durationMs": 1 })),
            text_of_toast("overlay-record-stopped", json!({ "durationMs": 1, "reason": "r" })),
            text_of_toast("overlay-record-failed", json!({})),
            badge_text(1.0),
        ];
        for text in shown {
            assert!(!text.contains('{') && !text.contains('}'), "{text} was not filled");
        }
    }

    #[test]
    fn a_placeholder_with_no_value_is_left_as_written() {
        assert_eq!(tv("hud.clipSaved", &texts(&[("name", "a.mp4")])), "Saved a.mp4 · {length}");
        assert_eq!(tv("hud.withReason", &[]), "{reason} {saved}");
        assert_eq!(interpolate("{a b} {} {{x}} {y", &texts(&[("x", "1"), ("y", "2")])), "{a b} {} {1} {y");
        assert_eq!(interpolate("}{x}{", &texts(&[("x", "1")])), "}1{");
    }

    #[test]
    fn a_value_that_contains_braces_is_inserted_as_written() {
        let text = tv("hud.withReason", &texts(&[("reason", "{saved}"), ("saved", "{reason}")]));
        assert_eq!(text, "{saved} {reason}");
        assert_eq!(tv("hud.savedFile", &texts(&[("name", "{name}.png")])), "Saved {name}.png");
        let reason = text_of_toast("overlay-record-stopped", json!({ "durationMs": 1_000, "reason": "{saved}" }));
        assert_eq!(reason, "{saved} Recording saved · 0:01");
    }

    #[test]
    fn a_missing_key_returns_the_key_itself() {
        assert_eq!(tv("hud.nothing", &texts(&[("name", "a")])), "hud.nothing");
        assert_eq!(t("hud.nothing"), "hud.nothing");
    }

    #[test]
    fn a_recording_refusal_reaches_the_hud_as_an_error_toast() {
        let refusal = "No game is running.";
        assert!(OVERLAY.contains(&format!("self.refuse_recording(\"{refusal}\")")));
        assert!(OVERLAY.contains("self.app.emit(\"overlay-record-failed\", json!({ \"error\": error }))"));
        let shown = step(&decode("overlay-record-failed", &json!({ "error": refusal })).unwrap(), false);
        assert_eq!(shown, Step { toast: Some((refusal.to_string(), Tone::Error)), badge: Some(false) });
    }

    #[test]
    fn toast_boxes_match_the_web_hud_within_one_pixel() {
        let fixtures = [
            ((1_920.0, 1_080.0), (112.4, 58.1, 1), Area { x: 886.8, y: 1_000.45, w: 146.4, h: 37.55 }),
            ((1_280.0, 720.0), (900.0, 80.0, 2), Area { x: 320.0, y: 622.9, w: 640.0, h: 55.1 }),
            ((800.0, 600.0), (1_000.0, 1_000.0, 1), Area { x: 160.0, y: 520.45, w: 480.0, h: 37.55 }),
            ((1_920.0, 1_080.0), (2_400.0, 120.0, 3), Area { x: 480.0, y: 965.35, w: 960.0, h: 72.65 }),
            ((1_920.0, 1_080.0), (0.0, 0.0, 0), Area { x: 943.0, y: 1_018.0, w: 34.0, h: 20.0 }),
        ];
        for ((w, h), (one_line, min_width, lines), wanted) in fixtures {
            let wrap = toast_wrap(one_line, min_width, w);
            let (frame, text) = toast_layout(wrap, lines, w, h);
            assert_eq!((text.x, text.y, text.w), (17.0, 10.0, wrap));
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let (got, want) = (physical(frame, scale), physical(wanted, scale));
                for (a, b) in [(got.0, want.0), (got.1, want.1), (got.2, want.2), (got.3, want.3)] {
                    assert!((a - b).abs() <= 1, "{w}x{h} at {scale}: {got:?} against {want:?}");
                }
            }
        }
    }

    #[test]
    fn the_toast_sits_42_px_above_the_bottom_and_centered() {
        let (frame, _) = toast_layout(toast_wrap(200.0, 40.0, 1_000.0), 1, 1_000.0, 700.0);
        assert!((frame.y + frame.h - (700.0 - 42.0)).abs() < 0.001);
        assert!((frame.x + frame.w / 2.0 - 500.0).abs() < 0.001);
        assert!((frame.w - 234.0).abs() < 0.001);
        let frame = Area { x: 643.7, y: 820.0, w: 312.6, h: 37.55 };
        let (anchor, shift) = toast_anchor(frame);
        assert!((anchor.x - 800.0).abs() < 0.001);
        assert_eq!((anchor.y, anchor.w, anchor.h), (820.0, 312.6, 37.55));
        assert!((shift + 156.3).abs() < 0.001);
    }

    #[test]
    fn the_rec_badge_sits_18_px_from_the_bottom_right_corner() {
        let (frame, dot, text) = badge_layout(64.0, 16.0, 1_920.0, 1_080.0);
        assert_eq!(frame, Area { x: 1_920.0 - 18.0 - 102.0, y: 1_080.0 - 18.0 - 28.0, w: 102.0, h: 28.0 });
        assert_eq!(dot, Area { x: 12.0, y: 10.5, w: 7.0, h: 7.0 });
        assert_eq!(text, Area { x: 26.0, y: 6.0, w: 64.0, h: 16.0 });
        let (frame, dot, text) = badge_layout(10.0, 4.0, 800.0, 600.0);
        assert_eq!((frame.w, frame.h), (48.0, 19.0));
        assert_eq!(dot.y, 6.0);
        assert_eq!(text.y, 7.5);
    }

    #[test]
    fn the_readout_window_covers_only_the_bottom_strip_of_the_game() {
        use crate::backend::overlay::windows::Rect;
        let game = Rect { x: 100, y: 50, width: 1_920, height: 1_080 };
        assert_eq!(strip(game), Px { x: 100, y: 50 + 1_080 - 378, w: 1_920, h: 378 });
        let small = Rect { x: 0, y: 0, width: 640, height: 360 };
        assert_eq!(strip(small), Px { x: 0, y: 40, w: 640, h: 320 });
        let tiny = Rect { x: 0, y: 0, width: 300, height: 200 };
        assert_eq!(strip(tiny), Px { x: 0, y: 0, w: 300, h: 200 });
    }
}
