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

use crate::backend::system::host::App;
use crate::backend::{now_ms, system::native};
use crate::views::lib::i18n;
use super::hud_rules::{self as rules, Area, Rgba, Step, Tone, BADGE, TOAST};

const TITLE: &str = "Peebify Readout";
const EASE: Curve = curve(rules::EASE);
const EASE_IN_OUT: Curve = curve(rules::EASE_IN_OUT);
const FADE: Timed = Timed { curve: EASE, ms: rules::FADE_MS };

// ------------ Calls From Other Threads ------------
// The five calls the overlay makes, and the debug snapshot run's own opening. Each only posts to the UI thread and
// returns: none waits for it, and a post is dropped when that thread never started.

// Asks the UI thread to open the readout over the game at the given rectangle.
pub(in crate::backend) fn open(app: &App, rect: super::Rect) {
    let (host, rect) = (app.clone(), px(rect));
    native::post(move |ui| opened(ui, &host, rect));
}

// Opens the readout and shows it at once at the rectangle, for the debug snapshot run.
#[cfg(debug_assertions)]
pub(crate) fn open_at(app: &App, rect: Px) {
    let host = app.clone();
    native::post(move |ui| {
        opened(ui, &host, rect);
        placed(ui, Some(rect), Some(true), false);
    });
}

// Asks the UI thread to move, show, hide or raise the readout window.
pub(in crate::backend) fn place(rect: Option<super::Rect>, shown: Option<bool>, raise: bool) {
    let rect = rect.map(px);
    native::post(move |ui| placed(ui, rect, shown, raise));
}

// Asks the UI thread to get the readout's graphics devices ready.
pub(crate) fn prepare() {
    native::post(prepared);
}

// Asks the UI thread to close the readout window, if it is open.
pub(crate) fn close() {
    native::post(closed);
}

// Turns an overlay event into a toast or badge change and posts it to the UI thread.
pub(crate) fn feedback(app: &App, event: &str, payload: &Value) {
    let Some(feedback) = rules::decode(event, payload) else {
        return;
    };
    let setting = shot_toast(app);
    let step = rules::step(&feedback, rules::info_toasts_on(&setting));
    let (at, at_ms) = (peebify_ui::clock::now(), now_ms());
    native::post(move |ui| received(ui, step, at, at_ms));
}

// Reads the screenshot toast setting, or the debug snapshot's seeded value.
fn shot_toast(app: &App) -> Value {
    #[cfg(debug_assertions)]
    if let Some(seeded) = crate::views::lib::snapshot::hud_setting() {
        return seeded;
    }
    app.try_backend().map_or(Value::Null, |state| state.config.get("behavior.overlayShotToast"))
}

// Tells whether a recording runs and since when, or nothing before the backend is up.
fn recording(host: &App) -> Option<(bool, u64)> {
    #[cfg(debug_assertions)]
    if let Some(seeded) = crate::views::lib::snapshot::hud_recording() {
        return Some(seeded);
    }
    host.try_backend().map(|state| (state.overlay.is_recording(), state.overlay.recording_since_ms()))
}

// Converts an overlay rectangle into the UI kit's pixel rectangle.
fn px(rect: super::Rect) -> Px {
    Px { x: rect.x, y: rect.y, w: rect.width, h: rect.height }
}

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
        if rules::replayed(now.saturating_duration_since(toast.at)) {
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
        let stay = rules::time_on_screen(toast.tone, now.saturating_duration_since(toast.at));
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
    let (dx, dy, blur, spread, shade) = rules::TOAST_SHADOW;
    let shadows = vec![Shadow { dx, dy, blur, spread, color: color(shade), inset: false }];
    BoxLook { shadows, ..plate(TOAST.fill, Some((TOAST.border, rules::toast_colors(tone).0)), TOAST.radius) }
}

// Builds the toast's centred text look in the tone's colour, wrapped at the given width.
fn toast_words(text: &str, tone: Tone, wrap: Option<f32>) -> TextLook {
    TextLook {
        text: text.to_string(),
        font: Font { stack: TOAST.fonts, size: TOAST.size, weight: rules::TEXT_WEIGHT },
        color: color(rules::toast_colors(tone).1),
        wrap,
        centered: true,
        line_height: LineHeight::Times(rules::TOAST_LINE_HEIGHT),
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Owned(i18n::text_language()),
        break_anywhere: false,
    }
}

// Builds the recording badge's plate.
fn badge_plate() -> BoxLook {
    plate(BADGE.fill, Some((BADGE.border, BADGE.border_color)), BADGE.radius)
}

// Builds the round red dot of the recording badge.
fn dot_plate() -> BoxLook {
    plate(rules::DOT_COLOR, None, rules::DOT_SIZE / 2.0)
}

// Builds the badge's tabular text look, one line with no wrap.
fn badge_words(text: &str) -> TextLook {
    TextLook {
        font: Font { stack: BADGE.fonts, size: BADGE.size, weight: rules::TEXT_WEIGHT },
        color: color(BADGE.text),
        wrap: None,
        centered: false,
        line_height: LineHeight::Normal,
        tracking_em: rules::BADGE_TRACKING_EM,
        tabular: true,
        ..toast_words(text, Tone::Info, None)
    }
}

// Measures the toast text at the window's scale and returns its frame, text area and look.
fn toast_box(stage: &mut Stage, text: &str, tone: Tone, client: Rect, scale: f32) -> (Area, Area, TextLook) {
    let open = stage.measure(&toast_words(text, tone, None), scale);
    let wrap = rules::toast_wrap(open.width, open.min_width, client.w);
    let look = toast_words(text, tone, Some(wrap));
    let lines = if text.is_empty() { 0 } else { stage.measure(&look, scale).lines };
    let (frame, words) = rules::toast_layout(wrap, lines, client.w, client.h);
    (frame, words, look)
}

// Measures the badge's recording time and returns its frame, dot, text area and look.
fn badge_box(stage: &mut Stage, since_start_ms: i64, client: Rect, scale: f32) -> (Area, Area, Area, TextLook) {
    let look = badge_words(&rules::badge_text(since_start_ms as f64));
    let measured = stage.measure(&look, scale);
    let (frame, dot, words) = rules::badge_layout(measured.width, measured.height, client.w, client.h);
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
        super::hud_failed();
        return;
    };
    if let Some((recording, since_ms)) = recording(host) {
        ui.slot::<Readout>().slate.opened(recording, since_ms, now_ms());
    }
    renew(ui);
    super::hud_ready(hwnd);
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
    let (anchor, shift) = rules::toast_anchor(frame);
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
    let rise = rules::toast_rise(motion::reduced());
    let Some(scene) = ui.slot::<Stage>().scene(window) else {
        return;
    };
    match stay {
        Some(_) => {
            let from = scene.value(toast, Property::Opacity, now);
            if from <= 0.0 {
                scene.set(toast, Property::OffsetY, rise);
            }
            let timed = Timed { curve: EASE, ms: motion::shortened(rules::FADE_MS, 0.0, 1.0, from) };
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
    let to = [(Property::Opacity, 0.0), (Property::OffsetY, rules::toast_rise(motion::reduced()))];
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
    let fades = if on { rules::badge_fades_in(view.badge_seen) } else { shown };
    view.badge_seen |= on;
    let to = if on { 1.0 } else { 0.0 };
    if let Some(scene) = Stage::of(ui).scene(window) {
        if fades {
            let from = scene.value(badge, Property::Opacity, now);
            let timed = Timed { curve: EASE, ms: motion::shortened(rules::FADE_MS, 1.0 - to, to, from) };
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
    let runs = on && view.standing.shown && rules::pulses(motion::reduced());
    let leg = rules::pulse_leg(now.saturating_duration_since(view.pulse_from));
    let Some(scene) = Stage::of(ui).scene(window) else {
        return;
    };
    if !runs {
        scene.set(dot, Property::Opacity, 1.0);
        return;
    }
    let (whole, into) = (rules::PULSE_LEG_MS as f32, leg.into.as_secs_f32() * 1_000.0);
    scene.set(dot, Property::Opacity, leg.from + (leg.to - leg.from) * EASE_IN_OUT.y(into / whole));
    let timed = Timed { curve: EASE_IN_OUT, ms: (whole - into).round() as u32 };
    scene.animate(dot, &[(Property::Opacity, leg.to)], timed);
    let delay = ui.after(leg.next, pulse);
    if let Some(view) = ui.slot::<Readout>().view.as_mut() {
        view.pulse = Some(delay);
    }
}

// ------------ Tests ------------
// The toast and badge state, the placement and the counters as plain values, the two boxes measured with real text
// and no window, and a whole session on a real UI thread behind a window that is never shown.

#[cfg(test)]
mod tests;
