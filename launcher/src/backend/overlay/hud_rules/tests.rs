// ------------ Readout Rules Tests ------------
// Every rule against the payload shapes and the web readout's values (hud.css, main.ts and the hud strings), pinned
// here as numbers, plus the backend lines the readout depends on.

use super::*;
use crate::views::lib::i18n::has;
use crate::views::lib::translator::interpolate;
use serde_json::json;

const OVERLAY: &str = include_str!("../../overlay.rs");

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
        ("fps-unlock-status", json!({ "gameId": "genshin", "state": "failed", "error": "e" }), Some(Feedback::FpsFailed)),
        ("fps-unlock-status", json!({ "gameId": "genshin", "state": "ready", "error": null }), None),
        ("fps-unlock-status", json!({ "gameId": "genshin", "state": "idle" }), None),
    ];
    for (event, payload, wanted) in cases {
        assert_eq!(decode(event, &payload), wanted, "{event}");
    }
    assert_eq!(decode("overlay-capture", &Value::Null), Some(Feedback::Captured { file: None }));
    assert_eq!(decode("overlay-record-started", &json!("text")), Some(Feedback::RecordStarted { warnings: vec![] }));
    assert_eq!(
        decode("overlay-record-started", &json!({ "audioWarnings": [1, null, true] })),
        Some(Feedback::RecordStarted { warnings: vec!["1".into(), "null".into(), "true".into()] })
    );
    assert_eq!(
        decode("overlay-record-stopped", &json!({ "durationMs": " 61500 " })),
        Some(Feedback::RecordStopped { file: None, duration_ms: 61_500.0, reason: None })
    );
    assert_eq!(decode("overlay-capture-failed", &json!({ "error": 404 })), Some(Feedback::CaptureFailed { error: Some("404".into()) }));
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
    for payload in [json!({}), json!({ "path": null }), json!({ "path": "" }), json!({ "path": "C:\\captures\\" })] {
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
    for payload in [json!({}), json!({ "durationMs": null }), json!({ "durationMs": "soon" }), json!({ "durationMs": {} })] {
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
    let off = [json!(false), json!("false"), json!("yes"), json!("True"), json!(1), json!(0), json!({}), json!([true])];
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
    assert_eq!(EASE, [0.25, 0.1, 0.25, 1.0]);
    assert_eq!(EASE_IN_OUT, [0.42, 0.0, 0.58, 1.0]);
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
