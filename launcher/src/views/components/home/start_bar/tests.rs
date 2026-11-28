// ------------ Start Bar Tests ------------
// The button's state for each game situation, the update tip, the lift, and the last-played wording.

use super::*;

fn pending() -> PendingInstall {
    PendingInstall { path: "D:/Games".into(), version_type: "default".into() }
}

#[test]
fn the_button_installs_resumes_updates_or_launches() {
    assert_eq!(button_state(&Facts::default()), (ButtonState::Install, Press::Install));
    let unfinished = Facts { pending: Some(pending()), ..Facts::default() };
    assert_eq!(button_state(&unfinished), (ButtonState::Resume, Press::ResumeInstall(pending())));
    let installed = Facts { installed: true, ..Facts::default() };
    assert_eq!(button_state(&installed), (ButtonState::Launch, Press::Launch));
    let update = Facts { update: true, switch_to: Some(ResourceQuality::Hd), ..installed.clone() };
    assert_eq!(button_state(&update), (ButtonState::Update, Press::Enqueue));
    let switching = Facts { switch_to: Some(ResourceQuality::Uhd), ..installed.clone() };
    assert_eq!(button_state(&switching), (ButtonState::Resume, Press::Enqueue));
}

#[test]
fn a_launch_under_way_or_a_running_game_has_no_action() {
    let installed = Facts { installed: true, ..Facts::default() };
    let starting = Facts { starting: true, ..installed.clone() };
    assert_eq!(button_state(&starting), (ButtonState::Starting, Press::Nothing));
    let steam = Facts { steam_wait: true, ..starting.clone() };
    assert_eq!(button_state(&steam), (ButtonState::SteamWait, Press::Nothing));
    let running = Facts { running: true, ..steam };
    assert_eq!(button_state(&running), (ButtonState::Running, Press::Nothing));
    assert!(ButtonState::SteamWait.busy() && !ButtonState::Running.busy());
    assert_eq!(ButtonState::SteamWait.label(), t("home.startBar.buttons.waitingForSteam"));
}

#[test]
fn the_update_tip_names_plain_versions_only() {
    let versions = |current: Option<&str>, latest: Option<&str>| GameUpdateVersions {
        current_version: current.map(str::to_string),
        latest_version: latest.map(str::to_string),
    };
    assert_eq!(update_version_hint(Some(&versions(None, Some("1.3")))).as_deref(), Some("Update to 1.3"));
    let from = update_version_hint(Some(&versions(Some(" 1.2 "), Some("1.3.0"))));
    assert_eq!(from.as_deref(), Some("Update from 1.2 to 1.3.0"));
    assert_eq!(update_version_hint(Some(&versions(Some("1.3"), Some("1.3")))), None);
    assert_eq!(update_version_hint(Some(&versions(Some("beta"), Some("1.3")))), None);
    assert_eq!(update_version_hint(Some(&versions(None, Some("1")))), None);
    assert_eq!(update_version_hint(Some(&versions(None, Some("1.a")))), None);
    assert_eq!(update_version_hint(None), None);
    assert!(plain_version("10.20.3") && !plain_version("1..2") && !plain_version(""));
}

#[test]
fn the_button_rises_under_the_pointer_and_sinks_while_held() {
    assert_eq!(lift_of(true, false, false, false), Lift::Rest);
    assert_eq!(lift_of(true, true, false, false), Lift::Raised);
    assert_eq!(lift_of(true, true, true, false), Lift::Pressed);
    assert_eq!(lift_of(true, false, false, true), Lift::Raised);
    assert_eq!(lift_of(false, true, true, true), Lift::Rest);
    assert_eq!([button_look(Lift::Raised).shadows, under_look().shadows].concat(), START_RAISED.to_vec());
    assert_eq!(button_look(Lift::Pressed).shadows, vec![START_PRESSED]);
    assert!(button_look(Lift::Rest).shadows.is_empty());
    assert_eq!(button_look(Lift::Rest).radius, Corners::all(12.0));
}

#[test]
fn last_played_counts_minutes_then_hours_then_days() {
    let now = Local.with_ymd_and_hms(2026, 3, 10, 18, 0, 0).single().map_or(0.0, |at| at.timestamp_millis() as f64);
    let ago = |minutes: f64| Some(now - minutes * 60000.0);
    assert_eq!(fmt_last_played(None, now), t("format.never"));
    assert_eq!(fmt_last_played(ago(0.5), now), t("format.justNowCapital"));
    assert_eq!(fmt_last_played(ago(5.0), now), tv("format.minutesAgo", &[("n", Arg::Number(5.0))]));
    assert_eq!(fmt_last_played(ago(180.0), now), tv("format.hoursAgo", &[("n", Arg::Number(3.0))]));
    assert_eq!(fmt_last_played(ago(20.0 * 60.0), now), t("home.playtimeTracker.yesterday"));
    assert!(!fmt_last_played(ago(4.0 * 24.0 * 60.0), now).is_empty());
}

#[test]
fn last_played_reads_stamps_with_and_without_a_zone() {
    assert_eq!(last_played_ms(Some("1970-01-01T00:00:01Z")), Some(1000.0));
    assert_eq!(last_played_ms(Some("1970-01-01T00:00:01.500+00:00")), Some(1500.0));
    assert!(last_played_ms(Some("2026-03-10T08:00:00")).is_some());
    assert_eq!(last_played_ms(Some("")), None);
    assert_eq!(last_played_ms(Some("yesterday")), None);
    assert_eq!(last_played_ms(None), None);
}
