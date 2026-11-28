// ------------ Playtime Page Tests ------------
// The filter's fallback to every game, older sessions kept across a refresh and merged without repeats, and ranges.
// Also the button under the days, the wording, the two layouts and the superscript's lift.

use chrono::{Local, TimeZone};

use super::*;
use crate::views::lib::ipc::DailyMap;

fn at(day: u32, hour: u32) -> f64 {
    Local.with_ymd_and_hms(2026, 3, day, hour, 0, 0).earliest().unwrap().timestamp_millis() as f64
}

fn session(id: &str, start: f64, minutes: f64) -> SessionEntry {
    SessionEntry { game_id: id.into(), start, minutes, local: true, end: None, live: false }
}

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, 15).unwrap()
}

fn dashboard() -> PlaytimeDashboard {
    let stat = |id: &str, minutes: f64| GameStat { id: id.into(), minutes, sessions: 2.0, ..GameStat::default() };
    PlaytimeDashboard {
        games: vec![stat("zzz", 30.0), stat("wuwa", 90.0), stat("someday", 50.0), stat("hsr", 0.0)],
        daily: DailyMap::new(),
        recent_sessions: vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(14, 20), 30.0)],
        sessions_truncated: false,
    }
}

#[test]
fn only_known_games_with_time_are_played_and_a_picked_game_without_time_falls_back() {
    let played = played_of(&dashboard());
    assert_eq!(played.iter().map(|total| total.id).collect::<Vec<_>>(), [GameId::Wuwa, GameId::Zzz]);
    assert_eq!(shown_filter(GameFilter::Game(GameId::Zzz), &played), GameFilter::Game(GameId::Zzz));
    assert_eq!(shown_filter(GameFilter::Game(GameId::Hsr), &played), GameFilter::All);
    assert!(takes(GameFilter::All, "wuwa") && !takes(GameFilter::All, "someday"));
    assert!(!takes(GameFilter::Game(GameId::Zzz), "wuwa"));
}

#[test]
fn a_refresh_keeps_the_sessions_that_fell_off_the_recent_list() {
    let before = vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(14, 20), 30.0)];
    let now = vec![session("hsr", at(15, 12), 5.0), session("wuwa", at(15, 10), 60.0)];
    let mut older = Some(Older { epoch: 2, sessions: vec![session("zzz", at(10, 9), 5.0)], ..Older::default() });
    carry(&mut older, 2, &before, &now);
    let starts: Vec<f64> = older.unwrap().sessions.iter().map(|s| s.start).collect();
    assert_eq!(starts, [at(14, 20), at(10, 9)]);
    let mut stale = Some(Older { epoch: 1, ..Older::default() });
    carry(&mut stale, 2, &before, &now);
    assert!(stale.unwrap().sessions.is_empty());
}

#[test]
fn older_sessions_join_below_the_recent_ones_once_each_and_never_when_removed() {
    let recent = vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(12, 10), 30.0)];
    let (gone, hsr) = (session("wuwa", at(10, 8), 20.0), session("hsr", at(11, 8), 20.0));
    let sessions = vec![session("zzz", at(12, 10), 30.0), hsr.clone(), hsr, gone.clone()];
    let older = Older { epoch: 1, sessions, has_more: true, removed: vec![session_key(&gone)] };
    let starts: Vec<f64> = merged(&recent, Some(&older)).iter().map(|s| s.start).collect();
    assert_eq!(starts, [at(15, 10), at(12, 10), at(11, 8)]);
    assert_eq!((merged(&recent, None).len(), oldest_start(&[])), (2, f64::INFINITY));
    assert_eq!(session_key(&session("wuwa", 1_700_000_000_000.0, 1.0)), "wuwa:1700000000000");
}

#[test]
fn a_cut_history_whose_oldest_session_is_inside_the_range_may_have_more_in_it() {
    let data = PlaytimeDashboard { sessions_truncated: true, ..dashboard() };
    let derived = derive(today(), &data, 0, None, PlaytimeRange::Week, GameFilter::All);
    assert!(derived.incomplete);
    assert_eq!((derived.in_range, derived.groups.len(), derived.range_minutes), (2, 2, 90.0));
    let older = Older { epoch: 0, sessions: vec![session("zzz", at(1, 9), 5.0)], ..Older::default() };
    let derived = derive(today(), &data, 0, Some(&older), PlaytimeRange::Week, GameFilter::All);
    assert!(!derived.incomplete);
    assert_eq!((derived.sessions.len(), derived.in_range), (3, 2));
    let picked = derive(today(), &data, 0, None, PlaytimeRange::All, GameFilter::Game(GameId::Zzz));
    assert_eq!((picked.filter, picked.in_range), (GameFilter::Game(GameId::Zzz), 1));
}

#[test]
fn the_button_under_the_days_shows_earlier_then_less() {
    let earlier = Some(More::Earlier);
    assert_eq!((more_of(10, 6, false), more_of(3, 6, true), more_of(0, 6, true)), (earlier, earlier, earlier));
    assert_eq!((more_of(10, 14, false), more_of(6, 6, false), more_of(0, 6, false)), (Some(More::Less), None, None));
}

#[test]
fn the_wording_follows_the_range_and_the_cut() {
    assert!(summary_line(PlaytimeRange::Week, false, 2, 90.0).contains("last 7 days"));
    assert!(summary_line(PlaytimeRange::Month, true, 1, 5.0).starts_with("Latest 1 session"));
    assert!(summary_line(PlaytimeRange::All, false, 3, 61.0).ends_with("recorded"));
    assert!(!summary_line(PlaytimeRange::All, true, 3, 61.0).contains("days"));
    assert_eq!(empty_line(true, PlaytimeRange::Week), t("playtime.empty.filtered"));
    assert_eq!(empty_line(false, PlaytimeRange::All), t("playtime.empty.all"));
    assert!(empty_line(false, PlaytimeRange::Month).contains("30 days"));
    assert_eq!((session_clock(0.4), session_clock(0.0)), (t("playtime.lessThanMinute"), fmt_hm(0.0)));
}

#[test]
fn a_wide_page_puts_the_rail_beside_the_sessions_and_a_narrow_one_stacks_them() {
    let [body, aside, rail, section] = layout(true);
    assert_eq!((body.direction, body.size.1, aside.size.0), (Direction::Row, Dim::Pct(100.0), Dim::Px(326.0)));
    assert_eq!((aside.padding.bottom, rail.max.0, section.grow, section.padding.top), (28.0, Dim::Auto, 1.0, 30.0));
    let [body, aside, rail, section] = layout(false);
    assert_eq!((body.direction, aside.size.0, rail.max.0), (Direction::Column, Dim::Auto, Dim::Px(420.0)));
    assert_eq!((section.padding.left, section.padding.top, section.shrink), (32.0, 32.0, 0.0));
    assert_eq!(sup_offset(), -1.75);
}
