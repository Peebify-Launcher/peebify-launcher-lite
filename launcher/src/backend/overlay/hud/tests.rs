// ------------ Readout Tests ------------
// The toast and badge state, the placement and the counters as plain values, the two boxes measured with real text
// and no window, and a whole session on a real UI thread behind a window that is never shown.

use std::sync::mpsc;

use peebify_ui::thread::Running;
use serde_json::json;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow, IsWindowVisible};

use super::*;

const LONG_WAIT: Duration = Duration::from_secs(30);

fn ms(count: u64) -> Duration {
    Duration::from_millis(count)
}

fn step_of(event: &str, payload: Value) -> Step {
    rules::step(&rules::decode(event, &payload).unwrap(), true)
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
    let off = rules::step(&rules::decode("overlay-record-started", &json!({})).unwrap(), false);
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
    assert_eq!(rules::badge_text(64_995.0), rules::badge_text(65_020.0));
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
    let line = TOAST.size * rules::TOAST_LINE_HEIGHT;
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
        assert_eq!((look.text.as_str(), look.line_height, look.tracking_em), ("REC 1:05", LineHeight::Normal, 0.02));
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
    assert_eq!(badge.language, Cow::<str>::Owned(i18n::text_language()));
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
