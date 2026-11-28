// ------------ Overlay Tests ------------
// Covers hotkey parsing, the clash report, replayed capture feedback, the tracker's wait, who owns the shortcuts, the
// readout after every drawer move, a window that could not open, and when a silent helper counts as unresponsive.
use serde_json::{json, Value};
use windows_sys::Win32::Foundation::HWND;

use super::windows::{feedback_json, is_game_or_overlay, wait_ms, Feedback, DEBOUNCE_MS, RECONCILE_MS};
use super::*;

fn storable(text: &str) -> bool {
    parse_accelerator(text).is_some()
}

#[test]
fn hotkey_report_splits_by_registration_bits() {
    let report = hotkey_report(|_| Value::Null, 0b011);
    assert_eq!(report.registered, vec!["Alt+P", "Alt+S"]);
    assert_eq!(report.unregistered, vec!["Alt+R"]);
    assert!(report.invalid.is_empty());
    assert!(!report.describe().contains("invalid"));

    let custom = hotkey_report(
        |key| {
            if key == "behavior.overlayShotHotkey" {
                json!("Alt+Nope")
            } else {
                json!("")
            }
        },
        0,
    );
    assert_eq!(custom.invalid, vec!["Alt+Nope"]);
    assert!(custom.registered.is_empty());
    assert!(custom.describe().starts_with("hotkeys registered: none;"));
    assert!(custom.describe().ends_with("; invalid: Alt+Nope"));
}

#[test]
fn an_overlay_shortcut_and_a_mod_loader_key_clash_when_they_are_the_same_keys() {
    use crate::backend::mods::xxmi::{accelerator_to_ini, ini_to_accelerator};
    assert!(same_key(&ini_to_accelerator("no_modifiers VK_F10"), "F10"));
    assert!(same_key(&ini_to_accelerator("alt VK_P"), "alt + p"));
    assert!(same_key(&ini_to_accelerator(&accelerator_to_ini("Ctrl+Shift+End").unwrap()), "Shift+Ctrl+End"));
    assert!(!same_key(&ini_to_accelerator("ctrl VK_P"), "Alt+P"));
    assert!(!same_key(&ini_to_accelerator("no_modifiers K"), "K"), "a bare letter is never an overlay shortcut");
    assert!(!same_key("Alt+Nope", "Alt+Nope"));
}

#[test]
fn arrows_enter_and_backspace_map_to_their_virtual_keys() {
    assert_eq!(parse_accelerator("Alt+ArrowLeft"), Some((0x0001, 0x25)));
    assert_eq!(parse_accelerator("Alt+ArrowUp"), Some((0x0001, 0x26)));
    assert_eq!(parse_accelerator("Ctrl+ArrowRight"), Some((0x0002, 0x27)));
    assert_eq!(parse_accelerator("Shift+ArrowDown"), Some((0x0004, 0x28)));
    assert_eq!(parse_accelerator("Alt+Enter"), Some((0x0001, 0x0D)));
    assert_eq!(parse_accelerator("Alt+Backspace"), Some((0x0001, 0x08)));
}

#[test]
fn modifier_order_and_case_do_not_hide_a_clash() {
    assert_eq!(parse_accelerator("Ctrl+Alt+S"), parse_accelerator("alt+ctrl+s"));
    assert_ne!(parse_accelerator("Alt+S"), parse_accelerator("Alt+Shift+S"));
}

#[test]
fn rejects_shortcuts_the_helper_cannot_register() {
    assert!(!storable("Shift+!"));
    assert!(!storable("Alt+ScrollLock"));
    assert!(!storable("Alt+&"));
    assert!(!storable("Alt+Ы"));
    assert!(!storable("S"));
    assert!(!storable("F25"));
}

#[test]
fn every_hotkey_has_a_matching_default() {
    let mut merged = json!({});
    crate::backend::system::config::sanitize_behavior(&mut merged);
    for (key, _, default) in HOTKEYS {
        assert_eq!(merged["behavior"][key], json!(default), "{key}");
        assert!(storable(default), "{key}");
    }
}

#[test]
fn a_late_readout_replays_only_recent_capture_feedback() {
    let feedback = Feedback {
        at_ms: 10_000,
        event: "overlay-capture",
        payload: r#"{"path":"C:\\shots\\a.png"}"#.to_string(),
    };
    let replay = feedback_json(&feedback, 10_000 + FEEDBACK_HOLD_MS).unwrap();
    assert_eq!(replay["event"], "overlay-capture");
    assert_eq!(replay["payload"]["path"], "C:\\shots\\a.png");
    assert!(feedback_json(&feedback, 10_001 + FEEDBACK_HOLD_MS).is_none());

    let empty = Feedback {
        at_ms: 0,
        event: "overlay-record-failed",
        payload: String::new(),
    };
    assert_eq!(feedback_json(&empty, 0).unwrap()["payload"], serde_json::Value::Null);
}

#[test]
fn the_tracker_sleeps_until_a_change_settles_or_the_next_tick() {
    use std::time::{Duration, Instant};
    let now = Instant::now() + Duration::from_secs(1);
    let ago = |ms: u64| now - Duration::from_millis(ms);
    assert_eq!(wait_ms(None, now, now, RECONCILE_MS), RECONCILE_MS as u32);
    assert_eq!(wait_ms(None, ago(200), now, RECONCILE_MS), 300);
    assert_eq!(wait_ms(None, ago(900), now, RECONCILE_MS), 0);
    assert_eq!(wait_ms(Some(now), now, now, RECONCILE_MS), DEBOUNCE_MS as u32);
    assert_eq!(wait_ms(Some(ago(10)), ago(100), now, RECONCILE_MS), 6);
    assert_eq!(wait_ms(Some(ago(10)), ago(495), now, RECONCILE_MS), 5);
    assert_eq!(wait_ms(Some(ago(40)), ago(100), now, RECONCILE_MS), 0);
}

#[test]
fn a_silent_helper_is_called_unresponsive_after_three_seconds_whatever_the_tick() {
    use super::manager::{STALE_AFTER, STALE_TICKS, STATUS_INTERVAL};
    assert_eq!(STALE_AFTER, std::time::Duration::from_secs(3));
    assert_eq!(STATUS_INTERVAL * STALE_TICKS, STALE_AFTER);
}

#[test]
fn shortcuts_belong_to_the_game_only_while_it_or_the_overlay_is_in_front() {
    let game = 0x1000 as HWND;
    let drawer = 0x2000 as HWND;
    let other = 0x3000 as HWND;
    let ours = [drawer];
    assert!(is_game_or_overlay(game, Some(game), 0, &ours));
    assert!(is_game_or_overlay(drawer, Some(game), 0, &ours));
    assert!(!is_game_or_overlay(other, Some(game), 0, &ours));
    assert!(!is_game_or_overlay(other, None, u32::MAX, &ours));
    assert!(!is_game_or_overlay(std::ptr::null_mut(), Some(game), 0, &ours));
}

#[test]
fn the_hud_is_raised_after_each_of_the_three_places_that_move_the_drawer() {
    let code = include_str!("windows.rs");
    let calls = code.matches("    hud_above_drawer();").count();
    assert_eq!(calls, 3, "the visibility block, the covered check and activate_drawer");
    let activate = &code[code.find("pub(super) fn activate_drawer()").unwrap()..];
    let body = &activate[..activate.find("\n}\n").unwrap()];
    assert!(body.trim_end().ends_with("hud_above_drawer();"));
    assert!(body.contains("native::post(crate::views::overlay::activate)"));
    let above = &code[code.find("fn hud_above_drawer()").unwrap()..];
    let above = &above[..above.find("\n}\n").unwrap()];
    assert_eq!(above.trim_end(), "fn hud_above_drawer() {\n    hud::place(None, None, true);");
    assert!(!code.contains("run_on_main_thread"));
}

#[test]
fn a_window_that_could_not_open_is_reported_in_the_status_and_its_event() {
    use crate::backend::system::config::LauncherConfig;
    use crate::backend::system::fs_util;
    use super::super::BackendState;

    let dir = fs_util::TempDir::new("overlay-window-failed");
    let app = App::new();
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = std::sync::Arc::clone(&seen);
    app.subscribe(move |event| log.lock().push((event.name.to_string(), event.payload.clone())));
    let config = LauncherConfig::load(dir.path());
    app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
    app.backend().config.set("behavior.osNotifications", json!(false));

    app.backend().overlay.window_failed("no drawer".into());

    assert_eq!(app.backend().overlay.status()["windowError"], json!("no drawer"));
    let told = seen.lock().iter().rev().find(|(name, _)| name == "overlay-status").map(|(_, payload)| payload.clone());
    assert_eq!(told, Some(json!({ "state": "idle", "error": "no drawer", "windowError": "no drawer" })));
}
