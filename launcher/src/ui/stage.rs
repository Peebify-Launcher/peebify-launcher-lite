// ------------ Stage ------------
// What the drawing windows share (devices, text, scenes and clocks), the one flush that ends a turn, and the
// recorded messages of a drawing window handed to its input, with the events input raised.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows::UI::Composition::Compositor;

use crate::compose::{self, Compose};
use crate::devices::{retry_after, Devices, Notice};
use crate::flush::{self, Ink, Later, Pass};
use crate::scene::Scene;
use crate::surface::{self, WindowEvent};
use crate::text::{Measured, Text, TextLook};
use crate::thread::{Delay, Message, Ui};
use crate::window::{self, WindowId};
use crate::{field, focus, image, input, layer};

const ROUNDS: usize = 2;
const WAKE_SLACK: Duration = Duration::from_millis(1);

// ------------ The Stage ------------
// One per UI thread: the devices and text service every scene draws with, and one scene per composition window.
// Taking it only reads, and a scene lent out is still known, so no second scene is made for its window meanwhile.

#[derive(Default)]
pub struct Stage {
    devices: Rc<RefCell<Devices>>,
    text: Text,
    scenes: Vec<(WindowId, Scene)>,
    lent: Vec<WindowId>,
    made: u32,
    prepare: bool,
    asked: bool,
    attended: Option<u64>,
    wake: Option<(Instant, Delay)>,
}

struct Seen {
    window: WindowId,
    scale: f32,
    shown: bool,
}

impl Stage {
    // Returns the thread's stage, hooking it into the turn on first use and catching up on opened windows.
    pub fn of(ui: &mut Ui) -> &mut Stage {
        ui.at_turn_end(flush);
        ui.on_quit(quit);
        ui.on_message(handed);
        ui.before_rest(changed);
        let epoch = surface::epoch(ui);
        if ui.slot::<Stage>().attended != Some(epoch) {
            attend(ui);
        }
        ui.slot::<Stage>()
    }

    // Returns the scene of a composition window, none when it has no scene here.
    pub fn scene(&mut self, window: WindowId) -> Option<&mut Scene> {
        self.scenes.iter_mut().find(|(open, _)| *open == window).map(|(_, scene)| scene)
    }

    // Measures a text look at a scale with the stage's text service.
    pub fn measure(&mut self, look: &TextLook, scale: f32) -> Measured {
        self.text.measure(look, scale)
    }

    // Asks the next flush to make the devices even before anything needs them.
    pub fn prepare_devices(&mut self) {
        (self.prepare, self.asked) = (true, true);
    }

    // Sets how long the devices are held after the last draw before they are let go.
    pub fn set_device_hold(&mut self, quiet: Duration) {
        self.devices.borrow_mut().set_hold(quiet);
        self.asked = true;
    }

    // Drops the scenes of closed windows with their focus, field and layer state, and their pictures.
    fn leave(&mut self, open: &[WindowId]) {
        if self.scenes.iter().all(|(window, _)| open.contains(window)) {
            return;
        }
        let (kept, gone): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.scenes).into_iter().partition(|(window, _)| open.contains(window));
        self.scenes = kept;
        for (_, scene) in &gone {
            field::forget(scene.serial);
            focus::forget(scene.serial);
            layer::forget(scene.serial);
        }
        let mut devices = self.devices.borrow_mut();
        if self.scenes.is_empty() {
            devices.release();
        } else if let Some(generation) = devices.current() {
            for key in gone.iter().flat_map(|(_, scene)| scene.kept()) {
                generation.forget(key);
            }
        }
    }
}

// Returns a shared handle to the stage's devices.
pub(crate) fn devices(ui: &mut Ui) -> Rc<RefCell<Devices>> {
    ui.slot::<Stage>().devices.clone()
}

// Lends a window's scene and the text service to a job, putting them back after, none without a scene.
pub(crate) fn lend<R>(
    ui: &mut Ui,
    window: WindowId,
    job: impl FnOnce(&mut Ui, &mut Scene, &mut Text) -> R,
) -> Option<R> {
    let stage = ui.slot::<Stage>();
    let at = stage.scenes.iter().position(|(open, _)| *open == window)?;
    let (_, mut scene) = stage.scenes.remove(at);
    let mut text = std::mem::take(&mut stage.text);
    stage.lent.push(window);
    let done = job(ui, &mut scene, &mut text);
    let stage = ui.slot::<Stage>();
    stage.lent.retain(|lent| *lent != window);
    stage.text = text;
    stage.scenes.insert(at.min(stage.scenes.len()), (window, scene));
    Some(done)
}

// Hands a drawing window's message to its input and delivers the events that input raised.
fn handed(ui: &mut Ui, message: &Message) {
    let windows: Vec<WindowId> = ui.slot::<Stage>().scenes.iter().map(|(window, _)| *window).collect();
    let Some(window) = windows.into_iter().find(|window| window::hwnd(ui, *window) == Some(message.hwnd)) else {
        return;
    };
    if input::message(ui, window, message) {
        ui.mark();
    }
    for event in lend(ui, window, |_, scene, _| scene.raised()).unwrap_or_default() {
        surface::deliver(ui, window, WindowEvent::Input(event));
    }
}

// Tells whether the stage or any scene asks for a flush before the thread rests.
fn changed(ui: &mut Ui) -> bool {
    let stage = ui.slot::<Stage>();
    stage.asked || stage.scenes.iter().any(|(_, scene)| scene.touched())
}

// Makes scenes for newly opened composition windows, drops closed ones and returns the open windows.
fn attend(ui: &mut Ui) -> Vec<WindowId> {
    let (open, epoch) = (surface::panes(ui), surface::epoch(ui));
    let stage = ui.slot::<Stage>();
    stage.attended = Some(epoch);
    let known: Vec<WindowId> =
        stage.scenes.iter().map(|(window, _)| *window).chain(stage.lent.iter().copied()).collect();
    let mut arrived = Vec::new();
    for window in open.iter().filter(|window| !known.contains(window)) {
        if let (Some(compositor), Some(host)) = (surface::compositor(ui), surface::root(ui, *window)) {
            arrived.push((*window, compositor, host));
        }
    }
    let stage = ui.slot::<Stage>();
    stage.leave(&open);
    for (window, compositor, host) in arrived {
        stage.made = stage.made.wrapping_add(1);
        let canvas = Compose::new(compositor, host, stage.devices.clone(), stage.made);
        stage.scenes.push((window, Scene::with(Box::new(canvas), stage.made)));
    }
    open
}

// ------------ The Flush ------------
// Runs once at the end of a turn that marked anything or changed a scene, and settles every scene it looked at.
// A draw that loses the devices gets one more round, and devices let go take every unshown picture with them.

// Runs the end-of-turn flush over every open window and settles their scenes.
fn flush(ui: &mut Ui) {
    let now = crate::clock::now();
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    for window in attend(ui) {
        let (client, scale) = (window::client(ui, window), window::scale(ui, window));
        let shown = surface::shown(ui, window);
        sizes.push((window, (client.w, client.h), scale, shown));
        seen.push(Seen { window, scale, shown });
    }
    flush::steps(ui, &sizes, |ui| paint(ui, now, &seen));
    let stage = ui.slot::<Stage>();
    stage.asked = false;
    for (_, scene) in &stage.scenes {
        scene.settled();
    }
}

// Runs the paint step, then queues tidies and repeat legs and handles devices recovered or let go.
fn paint(ui: &mut Ui, now: Instant, seen: &[Seen]) {
    let compositor = surface::compositor(ui);
    let notice = Notice { poster: ui.poster(), removed };
    let (later, wake) = ui.slot::<Stage>().show(now, compositor.as_ref(), &notice, seen);
    for (window, later) in later {
        match later {
            Later::Tidy(node, run, after) => ui.after(after, move |ui| {
                if let Some(scene) = ui.slot::<Stage>().scene(window) {
                    scene.tidy(node, run);
                }
            }),
            Later::Leg(node, serial, after) => ui.after(after, move |ui| {
                if let Some(scene) = Stage::of(ui).scene(window) {
                    scene.next_leg(node, serial);
                }
            }),
        };
    }
    let recovered = ui.slot::<Stage>().devices.borrow_mut().recovered();
    if !recovered.is_empty() {
        ui.mark();
    }
    for hook in recovered {
        hook(ui);
    }
    let let_go = ui.slot::<Stage>().devices.borrow_mut().let_go();
    if let Some(hooks) = let_go {
        if !hooks.is_empty() {
            ui.mark();
        }
        image::let_go(ui);
        for hook in hooks {
            hook(ui);
        }
    }
    rearm(ui, wake, now);
}

impl Stage {
    // Draws every open scene with the devices, retrying once if they are lost, and returns what to run later.
    fn show(
        &mut self,
        now: Instant,
        compositor: Option<&Compositor>,
        notice: &Notice,
        seen: &[Seen],
    ) -> (Vec<(WindowId, Later)>, Option<Instant>) {
        let Stage { devices, text, scenes, prepare, .. } = self;
        let mut open: Vec<(&Seen, &mut Scene)> = scenes
            .iter_mut()
            .filter_map(|(window, scene)| Some((seen.iter().find(|seen| seen.window == *window)?, scene)))
            .collect();
        let mut need = std::mem::take(prepare);
        for (seen, scene) in open.iter_mut() {
            scene.arrange(seen.scale);
            if seen.shown && scene.takes_ink() {
                need = true;
                devices.borrow_mut().seen();
            }
        }
        let mut lost = false;
        for _ in 0..ROUNDS {
            devices.borrow_mut().update(need, now, compositor, notice);
            let number = devices.borrow_mut().current().map(|generation| generation.number());
            let mut pass = Pass::default();
            for (seen, scene) in open.iter_mut() {
                let forgotten = scene.forgotten();
                if let Some(generation) = devices.borrow_mut().current() {
                    for key in forgotten {
                        generation.forget(key);
                    }
                }
                let mut pen = |key, ink: Ink| compose::draw(&mut devices.borrow_mut(), text, key, ink, seen.scale);
                let painted = scene.paint(number, seen.shown, &mut pen);
                pass = Pass { drew: pass.drew || painted.drew, lost: pass.lost || painted.lost };
            }
            if pass.drew {
                devices.borrow_mut().drew(now);
            }
            lost = pass.lost;
            if !lost {
                break;
            }
        }
        let mut later = Vec::new();
        for (seen, scene) in open {
            later.extend(scene.reveal(now).into_iter().map(|after| (seen.window, after)));
        }
        let soon = lost.then(|| now + retry_after(0));
        (later, [soon, devices.borrow().wake_at()].into_iter().flatten().min())
    }
}

// ------------ Wake-Ups ------------
// The one delay the devices' rules need, the notice that Windows removed a device, and the end of the thread. Each
// only marks or drops; the drawing itself always happens in a flush.

// Moves the single wake-up for the devices' rules to a new time, or cancels it.
fn rearm(ui: &mut Ui, at: Option<Instant>, now: Instant) {
    let kept = ui.slot::<Stage>().wake;
    if kept.map(|(at, _)| at) == at {
        return;
    }
    if let Some((_, delay)) = kept {
        ui.cancel(delay);
    }
    let wake = at.map(|at| (at, ui.after(at.saturating_duration_since(now) + WAKE_SLACK, woken)));
    ui.slot::<Stage>().wake = wake;
}

// Clears the kept wake-up and asks for a flush.
fn woken(ui: &mut Ui) {
    ui.slot::<Stage>().wake = None;
    ui.mark();
}

// Tells the devices that Windows removed one and asks for a flush.
fn removed(ui: &mut Ui, number: u32) {
    ui.slot::<Stage>().devices.borrow_mut().removed(number);
    ui.mark();
}

// Releases the devices and cancels the wake-up when the UI thread ends.
fn quit(ui: &mut Ui) {
    let stage = ui.slot::<Stage>();
    stage.devices.borrow_mut().release();
    if let Some((_, delay)) = stage.wake.take() {
        ui.cancel(delay);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use crate::event::Event;
    use crate::look::{Border, BoxLook, Content, Corners, Fill, Shadow, Sides};
    use crate::motion::Timed;
    use crate::runs::Trim;
    use crate::scene::Property;
    use crate::text::{Font, LineHeight};
    use crate::thread::seat;
    use crate::thread::seat::TimerCall;
    use crate::{devices as gpu, Color, Curve, Px, Rect};

    use super::*;

    // ------------ Stage Tests ------------
    // The flush through the fake mailbox, then a real compositor and devices behind windows that are never shown. A
    // toast drawn, dropped with its devices and drawn again, events reaching views next turn, and a large upload.

    const EASE: Timed = Timed { curve: Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, ms: 160 };

    #[derive(Default)]
    struct Heard(Vec<WindowEvent>);

    fn heard(ui: &mut Ui, _: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::Input(_) | WindowEvent::Frame(_)) {
            ui.slot::<Heard>().0.push(event);
        }
    }

    fn title(tag: &str) -> String {
        format!("peebify-ui-test-{}-{tag}", std::process::id())
    }

    fn words(text: &str, wrap: Option<f32>) -> TextLook {
        TextLook {
            text: text.to_string(),
            font: Font { stack: &["Segoe UI Variable Text", "Segoe UI"], size: 13.0, weight: 400 },
            color: Color { r: 255, g: 255, b: 255, a: 0.9 },
            wrap,
            centered: true,
            line_height: LineHeight::Times(1.35),
            tracking_em: 0.0,
            trim: Trim::None,
            runs: Vec::new(),
            tabular: false,
            upper: false,
            language: Cow::Borrowed("en-us"),
            break_anywhere: false,
        }
    }

    fn plate() -> BoxLook {
        let black = Color { r: 0, g: 0, b: 0, a: 0.8 };
        let shadow = Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: black, inset: false };
        let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
        BoxLook {
            fill: Fill::Solid(Color { r: 10, g: 10, b: 14, a: 0.92 }),
            border: Some(Border { width: 1.0, color: white, sides: Sides::all(), dashed: false }),
            radius: Corners::all(10.0),
            shadows: vec![shadow],
        }
    }

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn generation(ui: &mut Ui) -> Option<u32> {
        let compositor = surface::compositor(ui);
        let notice = Notice { poster: ui.poster(), removed };
        let shared = devices(ui);
        let mut devices = shared.borrow_mut();
        let start = Instant::now();
        for round in 0..5 {
            devices.update(true, start + Duration::from_secs(10 * round), compositor.as_ref(), &notice);
            if devices.current().is_some() {
                break;
            }
        }
        devices.current().map(|generation| generation.number())
    }

    #[test]
    fn one_flush_runs_per_turn() {
        let calls = seat::take();
        seat::enter(|ui| {
            for _ in 0..5 {
                Stage::of(ui).prepare_devices();
            }
            ui.poster().post(|ui| Stage::of(ui).set_device_hold(Duration::from_secs(5)));
        });
        let set = calls.borrow().clone();
        let [TimerCall::Set(id, 251)] = set[..] else {
            panic!("one flush sets one delay for the next try of the devices: {set:?}");
        };
        seat::enter(|_| {});
        assert_eq!(calls.borrow().len(), 1);
        seat::timer_arrives(id);
        assert_eq!(*calls.borrow(), [TimerCall::Set(id, 251), TimerCall::Kill(id)]);
        seat::enter(|ui| {
            Stage::of(ui);
        });
        assert_eq!(calls.borrow().len(), 2);
        assert!(seat::enter(|ui| ui.slot::<Stage>().wake.is_none()));
    }

    #[test]
    fn a_toast_is_drawn_dropped_and_drawn_again_behind_a_window_that_is_never_shown() {
        let running = seat::started();
        let (window, toast, panel, label) = seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 640, h: 360 };
            let window = surface::open_overlay(ui, &title("pen"), rect, |_, _, _| {}).unwrap();
            let stage = Stage::of(ui);
            let look = words("Saved a clip with a name that is long enough to wrap", Some(180.0));
            let measured = stage.measure(&look, 1.5);
            assert!(measured.lines >= 2 && measured.height > 30.0, "{measured:?}");
            let scene = stage.scene(window).unwrap();
            let toast = scene.add(scene.root(), Content::Group);
            let panel = scene.add(toast, Content::Box(plate()));
            let label = scene.add(toast, Content::Text(look));
            scene.hide_until_drawn(toast, true);
            scene.set_rect(toast, at(100.0, 200.0, 214.0, measured.height + 20.0));
            scene.set_rect(panel, at(0.0, 0.0, 214.0, measured.height + 20.0));
            scene.set_rect(label, at(17.0, 10.0, 180.0, measured.height));
            scene.set(toast, Property::Opacity, 0.0);
            scene.animate(toast, &[(Property::Opacity, 1.0)], EASE);
            (window, toast, panel, label)
        });
        seat::ask(&running, move |ui| {
            let compositor = surface::compositor(ui);
            let notice = Notice { poster: ui.poster(), removed };
            let seen = |shown| [Seen { window, scale: 1.5, shown }];
            let stage = ui.slot::<Stage>();
            let number = |stage: &Stage| stage.devices.borrow_mut().current().map(|generation| generation.number());
            assert!(number(stage).is_none());
            assert!(!stage.scene(window).unwrap().drawn(toast));
            let start = Instant::now();
            let mut started = Vec::new();
            for round in 0..5 {
                let at = start + Duration::from_secs(10 * round);
                started.extend(stage.show(at, compositor.as_ref(), &notice, &seen(true)).0);
                if number(stage).is_some() {
                    break;
                }
            }
            let first = number(stage);
            assert!(first.is_some());
            assert_eq!(started.len(), 1);
            let scene = stage.scene(window).unwrap();
            assert!(scene.drawn(toast) && scene.drawn(panel) && scene.drawn(label));
            assert!(scene.sound());
            stage.devices.borrow_mut().release();
            let later = start + Duration::from_secs(100);
            stage.show(later, compositor.as_ref(), &notice, &seen(false));
            assert!(number(stage).is_none());
            assert!(!stage.scene(window).unwrap().drawn(toast));
            stage.show(later, compositor.as_ref(), &notice, &seen(true));
            assert!(number(stage) > first);
            let scene = stage.scene(window).unwrap();
            assert!(scene.drawn(toast));
            let spilling = words("Saved WutheringWaves20261112WutheringWaves20261112.mp4", Some(180.0));
            scene.set_content(label, Content::Text(spilling));
            scene.set_rect(panel, at(0.0, 0.0, 214.0, 38.0));
            assert!(!scene.drawn(toast));
            let (_, wake) = stage.show(later + Duration::from_secs(2), compositor.as_ref(), &notice, &seen(true));
            assert_eq!(wake, Some(later + Duration::from_secs(3)));
            let scene = stage.scene(window).unwrap();
            assert!(scene.drawn(toast) && scene.sound());
            surface::close(ui, window);
        });
        seat::settled(&running);
        seat::ask(&running, move |ui| {
            let stage = ui.slot::<Stage>();
            assert!(stage.scene(window).is_none() && stage.devices.borrow_mut().current().is_none());
        });
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn an_event_raised_in_a_flush_reaches_the_views_in_the_next_turn_and_frames_reach_them_too() {
        let running = seat::started();
        let (window, list) = seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 64, h: 64 };
            let window = surface::open_overlay(ui, &title("raised"), rect, heard).unwrap();
            let scene = Stage::of(ui).scene(window).unwrap();
            let list = scene.add(scene.root(), Content::Group);
            (window, list)
        });
        let rows = Event::Rows { node: list, first: 0, last: 12 };
        let raised = rows.clone();
        let inside = seat::ask(&running, move |ui| {
            Stage::of(ui).scene(window).unwrap().raise(raised);
            ui.slot::<Heard>().0.len()
        });
        assert_eq!(inside, 0);
        let mut delivered = Vec::new();
        for _ in 0..100 {
            delivered.extend(seat::ask(&running, |ui| std::mem::take(&mut ui.slot::<Heard>().0)));
            if !delivered.is_empty() {
                break;
            }
        }
        assert_eq!(delivered, [WindowEvent::Input(rows)]);
        let now = Instant::now();
        let framed = seat::ask(&running, move |ui| {
            flush::frame(ui, now, &[window]);
            let framed = std::mem::take(&mut ui.slot::<Heard>().0);
            surface::close(ui, window);
            framed
        });
        assert_eq!(framed, [WindowEvent::Frame(now)]);
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn a_large_still_is_uploaded_on_the_direct3d_path_and_the_devices_trim() {
        let running = seat::started();
        let (made, short, recovered) = seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 64, h: 64 };
            let window = surface::open_overlay(ui, &title("upload"), rect, heard).unwrap();
            assert!(generation(ui).is_some());
            let pixels = vec![0x80u8; 64 * 32 * 4];
            let made = gpu::upload_large(ui, 64, 32, &pixels).map(|surface| surface.Size().unwrap());
            let short = gpu::upload_large(ui, 64, 33, &pixels).is_none();
            gpu::trim(ui);
            gpu::on_recovered(ui, |ui| ui.slot::<Heard>().0.clear());
            let recovered = devices(ui).borrow_mut().recovered().len();
            devices(ui).borrow_mut().release();
            surface::close(ui, window);
            (made, short, recovered)
        });
        let size = made.unwrap();
        assert_eq!((size.Width, size.Height, short, recovered), (64.0, 32.0, true, 0));
        assert!(running.stop(Duration::from_secs(10)));
    }
}
