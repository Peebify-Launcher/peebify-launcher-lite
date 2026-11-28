// ------------ Snapshot Driver ------------
// One scene in one process: the bare UI thread, the window opened off screen at scale 1 (its zoom undoes the display's
// scale) and never activated, the held clock moved step by step, every step run inside the app, and the capture.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use peebify_ui::event::Role;
use peebify_ui::probe::{self, Found};
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{clock, frame, pacer, Px, Rect};
use serde_json::{json, Value};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WM_CHAR, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};

use crate::backend::system::host::App;
use crate::views::app::{self, Windows};
use crate::views::lib::i18n::{self, Arg};
use super::capture::{self, Log};
use super::fixture::{op, Contract};

const FRAME: Duration = Duration::from_millis(16);
const SETTLE: Duration = Duration::from_millis(1200);
const ASK_WAIT: Duration = Duration::from_secs(20);
const IMAGE_WAIT: Duration = Duration::from_secs(8);
const SHOW_WAIT: Duration = Duration::from_millis(250);
const WILD: char = '\u{1}';
const MK_LBUTTON: usize = 1;
const WHEEL: &str = "PEEBIFY_SNAPSHOT_WHEEL";
const WHEEL_MOST: f32 = 27000.0;
const SCALE: &str = "PEEBIFY_SNAPSHOT_SCALE";
const REAL_TIME: &str = "PEEBIFY_SNAPSHOT_REAL_TIME";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Main,
    Drawer,
    Hud,
}

pub struct Scene {
    pub id: String,
    pub kind: Kind,
    pub size: (i32, i32),
    pub steps: Vec<Value>,
    pub trigger: Option<usize>,
    pub focused: bool,
}

pub struct Driver<'a> {
    contract: &'a Contract,
    scene: Scene,
    app: App,
    out: PathBuf,
}

// ------------ Asking The UI Thread ------------
// Every job runs on the UI thread and its answer comes back here; a thread that stopped answering ends the scene.

// Runs a job on the UI thread and returns its answer, or an error when the thread stops answering.
fn ask<R: Send + 'static>(job: impl FnOnce(&mut Ui) -> R + Send + 'static) -> Result<R, String> {
    let (tell, told) = mpsc::channel();
    crate::backend::system::native::post(move |ui| {
        let _ = tell.send(job(ui));
    });
    told.recv_timeout(ASK_WAIT).map_err(|_| "the UI thread stopped answering".to_string())
}

// Returns the window the scene drives, taking the HUD as any window that is not main or drawer.
fn window_of(ui: &mut Ui, kind: Kind) -> Option<WindowId> {
    let windows = ui.slot::<Windows>();
    let (main, drawer) = (windows.main, windows.drawer);
    match kind {
        Kind::Main => main,
        Kind::Drawer => drawer,
        Kind::Hud => probe::windows(ui).into_iter().find(|window| Some(*window) != main && Some(*window) != drawer),
    }
}

// Sends a pointer message to the middle of a rect, converted to the window's device pixels.
fn pointed(ui: &mut Ui, window: WindowId, message: u32, wparam: usize, rect: Rect) {
    let scale = peebify_ui::window::scale(ui, window);
    let at = |middle: f32| (middle * scale).round() as i32;
    let (x, y) = (at(rect.x + rect.w / 2.0), at(rect.y + rect.h / 2.0));
    let lparam = ((y as u16 as isize) << 16) | (x as u16 as isize);
    probe::send(ui, window, message, wparam, lparam)
}

// Returns a rect of the given size placed just right of the whole virtual screen.
fn offscreen(size: (i32, i32)) -> Px {
    let (left, top, wide) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN))
    };
    Px { x: left + wide + 64, y: top, w: size.0, h: size.1 }
}

// Sets the window's zoom so it draws at scale 1, or at the scale the environment asks for.
fn one_to_one(ui: &mut Ui, window: WindowId) {
    let wanted = std::env::var(SCALE).ok().and_then(|scale| scale.parse::<f32>().ok()).filter(|scale| *scale > 0.0);
    let scale = peebify_ui::window::scale(ui, window);
    if scale.is_finite() && scale > 0.0 {
        peebify_ui::window::set_zoom(ui, window, wanted.unwrap_or(1.0) / scale);
    }
}

// Takes the window off the taskbar and stops it from ever being activated.
fn quiet(ui: &mut Ui, window: WindowId) {
    let Some(hwnd) = peebify_ui::window::hwnd(ui, window) else {
        return;
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE) as u32;
        let quiet = (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, quiet as isize);
    }
}

impl<'a> Driver<'a> {
    // Creates a driver for one scene with a fresh backend host and the capture folder.
    pub fn new(contract: &'a Contract, scene: Scene, out: PathBuf) -> Driver<'a> {
        Driver { contract, scene, app: App::new(), out }
    }

    // ------------ The Run ------------
    // Boot, the steps, then one capture, or for a strip the steps up to the trigger and the frame's time.
    // Every moving value is posed at the held clock first, so the compositor's own time never shows.

    // Boots the scene, runs its steps and captures it, returning a log with the outcome and timings.
    pub fn run(&mut self, frame: Option<u64>) -> Log {
        let started = Instant::now();
        let mut log = Log::new(&self.scene.id);
        let outcome = self.boot().and_then(|()| self.steps(frame));
        let name = capture::file_name(&self.scene.id, frame, outcome.is_err());
        let shot = self.capture(&name);
        log.virtual_ms = clock::elapsed().as_millis() as u64;
        log.real_ms = started.elapsed().as_millis() as u64;
        match (outcome, shot) {
            (Ok(()), Ok(())) => log.ok = true,
            (Err(failure), _) | (Ok(()), Err(failure)) => log.failure = Some(failure),
        }
        log
    }

    // Runs the scene's steps, or for a strip frame the steps up to the trigger and then the frame's time.
    fn steps(&mut self, frame: Option<u64>) -> Result<(), String> {
        let steps = self.scene.steps.clone();
        let last = match (frame, self.scene.trigger) {
            (Some(_), Some(trigger)) => trigger.min(steps.len().saturating_sub(1)),
            _ => steps.len(),
        };
        for (index, step) in steps.iter().enumerate().take(last) {
            self.step(index, step)?;
        }
        if let (Some(ms), Some(trigger)) = (frame, steps.get(last).filter(|_| self.scene.trigger.is_some())) {
            let held = clock::elapsed();
            self.step(last, trigger)?;
            let gone = clock::elapsed().saturating_sub(held);
            let paced = std::env::var_os(REAL_TIME).is_some();
            self.advance(Duration::from_millis(ms).saturating_sub(gone), !paced, paced)?;
            if paced {
                ask(|_| peebify_ui::image::hold_arrivals(true))?;
            }
        }
        Ok(())
    }

    // ------------ Boot ------------
    // The window opens off screen at the scene's size, never activated, with no taskbar button.
    // It is drawn at scale 1, or at PEEBIFY_SNAPSHOT_SCALE when that is set.

    // Opens the scene's window off screen at scale 1, schedules the fixture events and lets it settle.
    fn boot(&mut self) -> Result<(), String> {
        let (kind, size, focused) = (self.scene.kind, self.scene.size, self.scene.focused);
        let rect = offscreen(size);
        match kind {
            Kind::Main => ask(move |ui| {
                crate::views::open_main(ui, rect, 1.0);
                let window = window_of(ui, Kind::Main)?;
                one_to_one(ui, window);
                quiet(ui, window);
                frame::show(ui, window, false);
                app::with(ui, window, |cx, screens| screens.activated(cx, focused));
                Some(())
            })?
            .ok_or("the main window did not open")?,
            Kind::Drawer => ask(move |ui| {
                crate::views::overlay::open(ui, rect);
                let window = window_of(ui, Kind::Drawer)?;
                one_to_one(ui, window);
                quiet(ui, window);
                crate::views::overlay::place(ui, None, Some(true), None);
                app::with(ui, window, |cx, screens| screens.activated(cx, focused));
                Some(())
            })?
            .ok_or("the drawer did not open")?,
            Kind::Hud => crate::backend::overlay::hud::open_at(&self.app, rect),
        }
        self.drain(false)?;
        if kind == Kind::Hud {
            ask(|ui| {
                if let Some(window) = window_of(ui, Kind::Hud) {
                    one_to_one(ui, window);
                }
            })?;
        }
        self.schedule_events()?;
        self.advance(SETTLE, true, false)
    }

    // Puts every fixture event on the held clock at its time, sent where the backend would send it.
    fn schedule_events(&self) -> Result<(), String> {
        let events = super::fixture_events();
        let (kind, app) = (self.scene.kind, self.app.clone());
        ask(move |ui| {
            for (at, name, payload) in events {
                let app = app.clone();
                ui.after(Duration::from_millis(at), move |ui| emit(ui, kind, &app, &name, payload));
            }
        })
    }

    // ------------ The Held Clock ------------
    // The clock moves a frame at a time and never past the next delay, so a step's work paints before its picture.
    // With PEEBIFY_SNAPSHOT_REAL_TIME set, frames after a strip's trigger are paced in real time and skip decodes.

    // Runs due work until nothing more fires, optionally waiting a while for image decodes first.
    fn drain(&self, images: bool) -> Result<(), String> {
        let waiting = Instant::now();
        for _ in 0..400 {
            let fired = ask(|ui| ui.fire_due())?;
            let busy = images && ask(|_| peebify_ui::image::busy() || peebify_ui::image::warming())?;
            if busy && waiting.elapsed() < IMAGE_WAIT {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if !fired && !ask(|ui| ui.fire_due())? {
                return Ok(());
            }
        }
        Ok(())
    }

    // Moves the held clock forward by a total, one frame at a time, stopping at each pending delay.
    fn advance(&self, total: Duration, images: bool, paced: bool) -> Result<(), String> {
        let end = clock::elapsed() + total;
        self.drain(false)?;
        while clock::elapsed() < end {
            let next = ask(|ui| ui.next_due())?;
            let now = clock::now();
            let mut step = FRAME.min(end - clock::elapsed());
            if let Some(next) = next {
                step = step.min(next.saturating_duration_since(now));
            }
            if !step.is_zero() {
                clock::advance(step);
                if paced {
                    std::thread::sleep(step);
                }
                ask(|ui| {
                    pacer::step(ui);
                })?;
            }
            self.drain(images)?;
        }
        Ok(())
    }

    // ------------ Steps ------------
    // Steps run inside the app: clicks, hovers and typing are window messages the kit routes like real ones.
    // A pause waits in real time while the clock stays held, and a block makes the UI thread itself wait.

    // Runs one contract step inside the app, failing on an unknown step or a missing target.
    fn step(&mut self, index: usize, step: &Value) -> Result<(), String> {
        match op(step) {
            "settle" => self.advance(SETTLE, true, false),
            "wait" => {
                let ms = step.get("ms").and_then(Value::as_u64).unwrap_or(0);
                self.advance(Duration::from_millis(ms), false, false)
            }
            "pause" | "block" => {
                let ms = Duration::from_millis(step.get("ms").and_then(Value::as_u64).unwrap_or(0));
                if op(step) == "block" {
                    ask(move |_| std::thread::sleep(ms))?;
                } else {
                    std::thread::sleep(ms);
                }
                self.drain(false)
            }
            "navigate" => {
                let page = step.get("page").and_then(Value::as_str).unwrap_or("home");
                let name = self.contract.scenes.pointer(&format!("/pages/{page}")).cloned().unwrap_or(Value::Null);
                let target = json!({ "role": "button", "name": name, "in": "sidebar" });
                let found = self.find(index, &target)?;
                self.click(found.rect)
            }
            "tab" => {
                let name = step.get("name").cloned().unwrap_or(Value::Null);
                let nth = step.get("index").cloned().unwrap_or(Value::Null);
                let tab = self.find(index, &json!({ "role": "tab", "name": name.clone(), "index": nth.clone() }));
                let found =
                    tab.or_else(|_| self.find(index, &json!({ "role": "radio", "name": name, "index": nth })))?;
                self.click(found.rect)
            }
            "click" => {
                let found = self.find(index, step)?;
                self.click(found.rect)
            }
            "hover" => {
                let found = self.find(index, step)?;
                self.pointer(WM_MOUSEMOVE, 0, found.rect)
            }
            "sweep" => self.sweep(index, step),
            "focus" => {
                let found = self.find(index, step)?;
                self.on_window(move |ui, window| probe::focus_key(ui, window, found.node))
            }
            "type" => {
                let found = self.find(index, step)?;
                let node = found.node;
                self.on_window(move |ui, window| {
                    probe::focus_key(ui, window, node);
                    probe::select_all(ui, window, node);
                })?;
                let text = step.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                for unit in text.encode_utf16() {
                    self.on_window(move |ui, window| probe::send(ui, window, WM_CHAR, usize::from(unit), 1))?;
                }
                Ok(())
            }
            "scroll" => self.scroll(index, step),
            "emit" => {
                let name = step.get("event").and_then(Value::as_str).unwrap_or("").to_string();
                let payload = step.get("payload").cloned().unwrap_or(Value::Null);
                let (kind, app) = (self.scene.kind, self.app.clone());
                ask(move |ui| emit(ui, kind, &app, &name, payload))?;
                self.drain(false)
            }
            other => Err(format!("unknown-step: {other} at step {index}")),
        }
    }

    // Runs a job on the scene's window, if it still exists, then lets the due work run.
    fn on_window(&self, job: impl FnOnce(&mut Ui, WindowId) + Send + 'static) -> Result<(), String> {
        let kind = self.scene.kind;
        ask(move |ui| {
            if let Some(window) = window_of(ui, kind) {
                job(ui, window);
            }
        })?;
        self.drain(false)
    }

    // Sends one pointer message to the middle of a rect on the scene's window.
    fn pointer(&self, message: u32, wparam: usize, rect: Rect) -> Result<(), String> {
        self.on_window(move |ui, window| pointed(ui, window, message, wparam, rect))
    }

    // Moves the pointer over several targets in turn, later moves waiting as delays on the held clock.
    fn sweep(&mut self, index: usize, step: &Value) -> Result<(), String> {
        let every = Duration::from_millis(step.get("every").and_then(Value::as_u64).unwrap_or(30));
        let targets = step.get("targets").and_then(Value::as_array).cloned().unwrap_or_default();
        let rects = targets.iter().map(|target| self.find(index, target).map(|found| found.rect));
        let rects = rects.collect::<Result<Vec<Rect>, String>>()?;
        let kind = self.scene.kind;
        ask(move |ui| {
            for (at, rect) in rects.into_iter().enumerate() {
                let reach = move |ui: &mut Ui| {
                    if let Some(window) = window_of(ui, kind) {
                        pointed(ui, window, WM_MOUSEMOVE, 0, rect);
                    }
                };
                if at == 0 {
                    reach(ui);
                } else {
                    ui.after(every * at as u32, reach);
                }
            }
        })?;
        self.drain(false)
    }

    // Clicks the middle of a rect with a move, a left button press and a release.
    fn click(&self, rect: Rect) -> Result<(), String> {
        self.pointer(WM_MOUSEMOVE, 0, rect)?;
        self.pointer(WM_LBUTTONDOWN, MK_LBUTTON, rect)?;
        self.pointer(WM_LBUTTONUP, 0, rect)
    }

    // Scrolls the page or a target, either instantly or with wheel messages when the environment asks.
    fn scroll(&mut self, index: usize, step: &Value) -> Result<(), String> {
        let y = step.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        if step.get("role").and_then(Value::as_str) == Some("page") {
            let listing = self.listing()?;
            let rail = rail_edge(self.contract, &listing);
            let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
            let x = rail + (w - rail) / 2.0;
            if std::env::var_os(WHEEL).is_some() {
                return self.on_window(move |ui, window| probe::wheel(ui, window, x, h / 2.0, y.min(WHEEL_MOST)));
            }
            return self.on_window(move |ui, window| probe::scroll_at(ui, window, x, h / 2.0, y));
        }
        let found = self.find(index, step)?;
        if std::env::var_os(WHEEL).is_some() {
            let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
            let x = (found.rect.x + found.rect.w / 2.0).clamp(0.0, w - 1.0);
            let top = found.rect.y.clamp(0.0, h - 1.0);
            let at = (top + (found.rect.y + found.rect.h).clamp(top, h - 1.0)) / 2.0;
            return self.on_window(move |ui, window| probe::wheel(ui, window, x, at, y.min(WHEEL_MOST)));
        }
        self.on_window(move |ui, window| probe::scroll_to(ui, window, found.node, y))
    }

    // ------------ Targets ------------
    // Targets come from the reader's tree, narrowed by role, name and area, counted in reading order.
    // A target found only outside the window is scrolled into view, then kindred roles and a looser name are tried.

    // Returns the reader's tree of the scene's window, empty when the window is gone.
    fn listing(&self) -> Result<Vec<Found>, String> {
        let kind = self.scene.kind;
        ask(move |ui| window_of(ui, kind).map(|window| probe::listing(ui, window)).unwrap_or_default())
    }

    // Finds a step's target, scrolling it into view and looking it up again when it was off screen.
    fn find(&self, index: usize, target: &Value) -> Result<Found, String> {
        let (found, offscreen) = self.seek(index, target)?;
        if !offscreen {
            return Ok(found);
        }
        let node = found.node;
        self.on_window(move |ui, window| probe::reveal(ui, window, node))?;
        ask(|ui| {
            pacer::step(ui);
        })?;
        self.drain(false)?;
        Ok(self.listing()?.into_iter().find(|seen| seen.node == node).unwrap_or(found))
    }

    // Looks a target up by role, name, area and index, telling whether the match lies off screen.
    fn seek(&self, index: usize, target: &Value) -> Result<(Found, bool), String> {
        let listing = self.listing()?;
        let role = target.get("role").and_then(Value::as_str).unwrap_or("");
        let wanted = Wanted::of(target.get("name").unwrap_or(&Value::Null));
        let area = target.get("in").and_then(Value::as_str);
        let nth = target.get("index").and_then(Value::as_u64).map(|nth| nth as usize);
        let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
        let rail = rail_edge(self.contract, &listing);
        let scope = scope(&listing, area);
        let gather = |role: &str, wanted: &Wanted| {
            let (mut shown, mut hidden): (Vec<&Found>, Vec<&Found>) = (Vec::new(), Vec::new());
            for (at, found) in listing.iter().enumerate() {
                let rect = found.rect;
                let centre = rect.x + rect.w / 2.0;
                let placed = match area {
                    Some("sidebar") => centre < rail,
                    Some("page") => centre >= rail,
                    Some("nav") => centre < w * NAV_SHARE,
                    Some("dialog") | Some("menu") => scope.is_some_and(|top| under(&listing, at, top)),
                    _ => true,
                };
                let fits = role_fits(role, found.role) && wanted.fits(&found.name);
                if rect.w <= 0.0 || rect.h <= 0.0 || found.inert || !placed || !fits {
                    continue;
                }
                let inside = rect.x < w && rect.y < h && rect.x + rect.w > 0.0 && rect.y + rect.h > 0.0;
                if inside {
                    shown.push(found);
                } else {
                    hidden.push(found);
                }
            }
            for list in [&mut shown, &mut hidden] {
                list.sort_by_key(|found| (found.rect.y.round() as i64, found.rect.x.round() as i64));
            }
            (shown, hidden)
        };
        let pick = |(shown, hidden): (Vec<&Found>, Vec<&Found>)| {
            let count = shown.len();
            let at = nth.unwrap_or(0);
            shown.into_iter().chain(hidden).nth(at).map(|found| (found.clone(), at >= count))
        };
        let (shown, hidden) = gather(role, &wanted);
        if std::env::var_os("PEEBIFY_SNAPSHOT_DUMP").is_some() || shown.len() != 1 {
            for found in &listing {
                let rect = found.rect;
                eprintln!("[snapshot] {:?} \"{}\" at {:.0},{:.0} {:.0}x{:.0}{}", found.role, found.name, rect.x, rect.y, rect.w, rect.h, if found.inert { " inert" } else { "" });
            }
        }
        if let Some(found) = shown.get(nth.unwrap_or(0)) {
            return Ok(((*found).clone(), false));
        }
        let missing = || format!("target-missing: {role} \"{}\" in {} at step {index}", wanted.shown(), area.unwrap_or("window"));
        if role == "page" {
            return Err(missing());
        }
        if let Some(found) = pick((shown, hidden)) {
            return Ok(found);
        }
        let alternates = role_alternates(role);
        for alternate in alternates {
            if let Some(found) = pick(gather(alternate, &wanted)) {
                return Ok(found);
            }
        }
        let loose = wanted.loose();
        for each in std::iter::once(&role).chain(alternates) {
            if let Some(found) = pick(gather(each, &loose)) {
                return Ok(found);
            }
        }
        Err(missing())
    }

    // ------------ Capture ------------
    // Every moving value posed at the held clock, then after a short real pause so the compositor has drawn the last
    // commit, the window's root visual is captured.

    // Poses moving values, captures the window into the named file and writes a blank one for a missing HUD.
    fn capture(&self, name: &str) -> Result<(), String> {
        let (kind, size) = (self.scene.kind, self.scene.size);
        ask(move |ui| {
            if let Some(window) = window_of(ui, kind) {
                probe::pose(ui, window);
            }
        })?;
        std::thread::sleep(SHOW_WAIT);
        let begun = ask(move |ui| match window_of(ui, kind) {
            Some(window) => capture::begin(ui, window, size),
            None if kind == Kind::Hud => Ok(false),
            None => Err("the window is gone".to_string()),
        })??;
        let path = self.out.join(name);
        if !begun {
            return capture::write_empty(&path, size);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(frame) = ask(capture::poll)? {
                return capture::write(&path, frame?, size);
            }
            if Instant::now() > deadline {
                ask(capture::end)?;
                return Err("capture-timeout: no frame arrived".to_string());
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

// ------------ The Interface Size ------------
// A changed Interface size runs the backend's transition on the held clock: the same phases and pauses as
// native_window's rezoom, the window grown or shrunk where it stands off screen and never activated.

// Runs the Interface size transition on the held clock with the same phases as the real window.
pub fn rezoom(ui: &mut Ui, ratio: f32, maximized: bool) {
    use crate::backend::system::window_manager::{SCALE_ANIMATION, SCALE_FADE, SCALE_PIN, SCALE_SETTLE, SCALE_TAIL};
    use crate::views::lib::scale_transition::Phase;
    use crate::views::rescale;
    let Some(window) = window_of(ui, Kind::Main) else {
        return;
    };
    let to = peebify_ui::window::zoom(ui, window) * ratio;
    if maximized {
        rescale(ui, Phase::Darken);
        ui.after(SCALE_FADE, move |ui| {
            rescale(ui, Phase::Zoom { zoom: to, focus: false });
            ui.after(SCALE_SETTLE, |ui| rescale(ui, Phase::Lighten));
        });
        return;
    }
    rescale(ui, Phase::Pin);
    ui.after(SCALE_PIN, move |ui| {
        if ratio > 1.0 {
            resize(ui, window, ratio);
        }
        ui.after(SCALE_SETTLE, move |ui| {
            rescale(ui, Phase::Start { ratio, zoom: to, ms: SCALE_ANIMATION.as_millis() as u32 });
            ui.after(SCALE_ANIMATION + SCALE_TAIL, move |ui| {
                rescale(ui, Phase::Zoom { zoom: to, focus: true });
                if ratio < 1.0 {
                    resize(ui, window, ratio);
                }
            });
        });
    });
}

// Grows or shrinks the window by a ratio where it stands, without activating it.
fn resize(ui: &mut Ui, window: WindowId, ratio: f32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    };
    let Some(hwnd) = peebify_ui::window::hwnd(ui, window) else {
        return;
    };
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd as _, &mut rect) } == 0 {
        return;
    }
    let w = ((rect.right - rect.left) as f32 * ratio).round() as i32;
    let h = ((rect.bottom - rect.top) as f32 * ratio).round() as i32;
    unsafe { SetWindowPos(hwnd as _, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

const NAV_SHARE: f32 = 0.22;

// Sends a backend event to the HUD or the views, first showing or hiding the drawer for open and close.
fn emit(ui: &mut Ui, kind: Kind, app: &App, name: &str, payload: Value) {
    super::note_event(name, &payload);
    let shown = match name {
        "overlay-opened" => Some(true),
        "overlay-closed" => Some(false),
        _ => None,
    };
    if let (Kind::Drawer, Some(shown)) = (kind, shown) {
        crate::views::overlay::place(ui, None, Some(shown), None);
    }
    match kind {
        Kind::Hud => crate::backend::overlay::hud::feedback(app, name, &payload),
        _ => crate::views::event(ui, name, payload),
    }
}

// Returns the right edge of the sidebar, judged from the Home button, or zero when it is missing.
fn rail_edge(contract: &Contract, listing: &[Found]) -> f32 {
    let home = Wanted::of(contract.scenes.pointer("/pages/home").unwrap_or(&Value::Null));
    listing
        .iter()
        .find(|found| found.role == Role::Button && home.fits(&found.name))
        .map_or(0.0, |found| found.rect.x * 2.0 + found.rect.w)
}

// Returns the topmost live dialog or menu in the listing when the area asks for one.
fn scope(listing: &[Found], area: Option<&str>) -> Option<usize> {
    let tops: &[Role] = match area {
        Some("dialog") => &[Role::Dialog, Role::AlertDialog],
        Some("menu") => &[Role::Menu, Role::ListBox],
        _ => return None,
    };
    listing.iter().rposition(|found| tops.contains(&found.role) && !found.inert)
}

// Tells whether a listing entry sits anywhere under the given ancestor.
fn under(listing: &[Found], at: usize, top: usize) -> bool {
    let mut parent = listing.get(at).and_then(|found| found.parent);
    while let Some(up) = parent {
        if up == top {
            return true;
        }
        parent = listing.get(up).and_then(|found| found.parent);
    }
    false
}

// Returns the kindred roles tried when no target with the asked role is found.
fn role_alternates(web: &str) -> &'static [&'static str] {
    match web {
        "menuitem" => &["button", "option"],
        "button" => &["menuitem", "link", "tab", "radio", "option", "checkbox", "switch", "combobox"],
        "radio" => &["tab", "button", "option"],
        "tab" => &["radio", "button"],
        "combobox" => &["button", "listbox"],
        "link" => &["button"],
        "img" => &["group", "region", "button"],
        "textbox" => &["combobox"],
        "switch" => &["checkbox", "button"],
        "checkbox" => &["switch", "button"],
        "option" => &["menuitem", "button", "radio"],
        _ => &[],
    }
}

// Tells whether a kit role answers to the given web role name.
fn role_fits(web: &str, role: Role) -> bool {
    match web {
        "button" => role == Role::Button,
        "link" => role == Role::Link,
        "switch" => role == Role::Toggle,
        "checkbox" => role == Role::Checkbox,
        "radio" => role == Role::Radio,
        "radiogroup" => role == Role::RadioGroup,
        "tab" => role == Role::Tab,
        "tablist" => role == Role::TabList,
        "tabpanel" => role == Role::TabPanel,
        "slider" => role == Role::Slider,
        "textbox" => role == Role::TextInput,
        "combobox" => role == Role::Combobox,
        "listbox" => role == Role::ListBox,
        "option" => role == Role::Option,
        "menu" => role == Role::Menu,
        "menuitem" => role == Role::MenuItem,
        "dialog" => matches!(role, Role::Dialog | Role::AlertDialog),
        "img" => role == Role::Image,
        "progressbar" => role == Role::ProgressBar,
        "heading" => matches!(role, Role::Heading(_)),
        "region" => role == Role::Region,
        "group" => role == Role::Group,
        "status" => role == Role::Status,
        "alert" => role == Role::Alert,
        "list" => role == Role::List,
        "listitem" => role == Role::ListItem,
        "tooltip" => role == Role::Tooltip,
        _ => false,
    }
}

// ------------ Names ------------
// A name from this side's own strings (or literal text), with "*" variables as holes, compared after whitespace is
// collapsed: exactly, as a prefix, or anywhere, or anywhere in any case as the last resort.

const LOOSE: &str = "loose";

struct Wanted {
    parts: Vec<String>,
    how: String,
}

// Collapses every run of whitespace into a single space and trims the ends.
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Wanted {
    // Builds a wanted name from a string key or literal text, with a hole for each wildcard.
    fn of(name: &Value) -> Wanted {
        let how = name.get("match").and_then(Value::as_str).unwrap_or("exact").to_string();
        let text = match name.get("t").and_then(Value::as_str) {
            Some(key) => {
                let vars: Vec<(String, Arg)> = name
                    .get("vars")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .map(|(var, value)| {
                        let arg = match value {
                            Value::String(text) if text == "*" => Arg::Text(WILD.to_string()),
                            Value::String(text) => Arg::Text(text.clone()),
                            Value::Number(number) => Arg::Number(number.as_f64().unwrap_or(0.0)),
                            other => Arg::Text(other.to_string()),
                        };
                        (var.clone(), arg)
                    })
                    .collect();
                let borrowed: Vec<(&str, Arg)> = vars.iter().map(|(var, arg)| (var.as_str(), arg.clone())).collect();
                i18n::tv(key, &borrowed)
            }
            None => name.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        };
        Wanted { parts: clean(&text).split(WILD).map(str::to_string).collect(), how }
    }

    // Returns the wanted name as text with a star in each hole, for error messages.
    fn shown(&self) -> String {
        self.parts.join("*")
    }

    // Returns a lowercase copy of the name that matches anywhere in any case.
    fn loose(&self) -> Wanted {
        Wanted { parts: self.parts.iter().map(|part| part.to_lowercase()).collect(), how: LOOSE.to_string() }
    }

    // Tells whether a name matches exactly, as a prefix or anywhere, with every hole filled in order.
    fn fits(&self, name: &str) -> bool {
        let folded = self.how == LOOSE;
        let name = if folded { clean(name).to_lowercase() } else { clean(name) };
        let how = if folded { "contains" } else { self.how.as_str() };
        let anchored = how != "contains";
        let (Some(first), Some(last)) = (self.parts.first(), self.parts.last()) else {
            return false;
        };
        if self.parts.len() == 1 {
            return match how {
                "prefix" => name.starts_with(first.as_str()),
                "contains" => name.contains(first.as_str()),
                _ => name == *first,
            };
        }
        let mut at = 0;
        for (index, part) in self.parts.iter().enumerate() {
            if index == 0 && anchored {
                if !name.starts_with(part.as_str()) {
                    return false;
                }
                at = part.len();
                continue;
            }
            match name[at..].find(part.as_str()) {
                Some(found) => at += found + part.len(),
                None => return false,
            }
        }
        how != "exact" || (name.ends_with(last.as_str()) && name.len() >= first.len() + last.len())
    }
}

// ------------ Snapshot Driver Tests ------------
// Name matching with holes, prefixes and collapsed whitespace, and the web roles each kit role answers to.

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(parts: &[&str], how: &str) -> Wanted {
        Wanted { parts: parts.iter().map(|part| part.to_string()).collect(), how: how.to_string() }
    }

    #[test]
    fn names_match_exactly_by_prefix_or_anywhere_with_holes() {
        assert!(wanted(&["Downloads"], "prefix").fits("Downloads  3"));
        assert!(!wanted(&["Downloads"], "exact").fits("Downloads 3"));
        assert!(wanted(&["Mods"], "contains").fits("Open Mods now"));
        assert!(wanted(&["Installing ", "% done"], "exact").fits("Installing 42% done"));
        assert!(!wanted(&["Installing ", "% done"], "exact").fits("Installing 42% done!"));
        assert!(wanted(&["a", "b"], "prefix").fits("a x b y"));
    }

    #[test]
    fn web_roles_map_to_kit_roles() {
        assert!(role_fits("switch", Role::Toggle));
        assert!(role_fits("heading", Role::Heading(3)));
        assert!(role_fits("dialog", Role::AlertDialog));
        assert!(!role_fits("button", Role::Link));
        assert_eq!(role_alternates("link"), ["button"]);
    }
}
