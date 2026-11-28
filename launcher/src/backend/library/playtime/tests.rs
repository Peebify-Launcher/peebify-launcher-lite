// ------------ Playtime Tracker Tests ------------
// Recording and removing sessions, the totals, days and history they make, the open session and its checkpoint,
// and active time across gaps, midnight and a clock going back.

use super::*;

fn sample_playtime() -> serde_json::Map<String, Value> {
    let end_a = 1_700_000_000_000i64 + 3_600_000;
    let end_b = 1_700_100_000_000i64 + 32_400_000;
    let mut daily = serde_json::Map::new();
    daily.insert(local_day_key(end_a).unwrap(), json!(3_600_000.0));
    daily.insert(local_day_key(end_b).unwrap(), json!(33_000_000.0));
    json!({
        "totalPlaytime": 36_600_000.0,
        "sessionCount": 3.0,
        "dailyPlaytime": Value::Object(daily),
        "mostRecentSession": { "startTime": 1_700_100_000_000i64, "duration": 32_400_000 },
        "sessions": [
            { "gameId": "wuwa", "startTime": 1_700_000_000_000i64, "endTime": end_a, "duration": 3_600_000 },
            { "gameId": "wuwa", "startTime": 1_700_099_000_000i64, "endTime": 1_700_099_600_000i64, "duration": 600_000 },
            { "gameId": "wuwa", "startTime": 1_700_100_000_000i64, "endTime": end_b, "duration": 32_400_000 },
        ],
    })
    .as_object()
    .cloned()
    .unwrap()
}

#[test]
fn removing_a_session_takes_it_out_of_every_total() {
    let mut pt = sample_playtime();
    let day_b = local_day_key(1_700_100_000_000i64 + 32_400_000).unwrap();
    assert_eq!(remove_session(&mut pt, 1_700_100_000_000), Some(32_400_000.0));
    assert_eq!(pt["totalPlaytime"], json!(4_200_000.0));
    assert_eq!(pt["sessionCount"], json!(2.0));
    assert_eq!(pt["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(pt["dailyPlaytime"][&day_b].as_f64(), Some(600_000.0));
    assert_eq!(pt["mostRecentSession"]["startTime"], json!(1_700_099_000_000i64));
}

#[test]
fn removing_the_last_minutes_of_a_day_drops_the_day_and_totals_stay_non_negative() {
    let mut pt = sample_playtime();
    pt.insert("totalPlaytime".to_string(), json!(1_000.0));
    pt.insert("sessionCount".to_string(), json!(0.0));
    let day_a = local_day_key(1_700_000_000_000i64 + 3_600_000).unwrap();
    assert!(remove_session(&mut pt, 1_700_000_000_000).is_some());
    assert_eq!(pt["totalPlaytime"], json!(0.0));
    assert_eq!(pt["sessionCount"], json!(0.0));
    assert!(pt["dailyPlaytime"].get(&day_a).is_none());
    assert_eq!(pt["mostRecentSession"]["startTime"], json!(1_700_100_000_000i64));
}

#[test]
fn removing_the_only_session_clears_the_most_recent_marker() {
    let mut pt = json!({
        "totalPlaytime": 60_000.0,
        "sessionCount": 1.0,
        "mostRecentSession": { "startTime": 1_700_000_000_000i64, "duration": 60_000 },
        "sessions": [{ "startTime": 1_700_000_000_000i64, "endTime": 1_700_000_060_000i64, "duration": 60_000 }],
    })
    .as_object()
    .cloned()
    .unwrap();
    assert!(remove_session(&mut pt, 1_700_000_000_000).is_some());
    assert!(pt.get("mostRecentSession").is_none());
}

#[test]
fn an_unknown_session_changes_nothing() {
    let mut pt = sample_playtime();
    let before = pt.clone();
    assert!(remove_session(&mut pt, 42).is_none());
    assert_eq!(pt, before);
}

#[test]
fn sessions_under_thirty_seconds_are_not_recorded() {
    assert!(!counts_as_session(10_000));
    assert!(!counts_as_session(29_999));
    assert!(counts_as_session(30_000));
    assert!(counts_as_session(3_600_000));
}

fn rows(starts: &[i64]) -> Vec<SessionRow> {
    starts
        .iter()
        .map(|&start| SessionRow {
            start,
            end: start + 60_000,
            game_id: "wuwa".to_string(),
            minutes: 1.0,
            local: true,
            live: false,
        })
        .collect()
}

#[test]
fn a_session_page_starts_strictly_before_the_cursor() {
    let all = rows(&[500, 400, 300, 200, 100]);
    let (page, more) = session_page(&all, 400, 2);
    assert_eq!(page.iter().map(|r| r.start).collect::<Vec<_>>(), vec![300, 200]);
    assert!(more);
    let (page, more) = session_page(&all, 200, 5);
    assert_eq!(page.iter().map(|r| r.start).collect::<Vec<_>>(), vec![100]);
    assert!(!more);
    let (page, more) = session_page(&all, 50, 5);
    assert!(page.is_empty());
    assert!(!more);
}

fn live(game_id: &str, start_ms: i64, active_ms: i64, days: &[(&str, i64)]) -> LiveSession {
    LiveSession {
        game_id: game_id.to_string(),
        start_ms,
        active_ms,
        last_ms: start_ms + active_ms,
        days: days.iter().map(|(d, ms)| ((*d).to_string(), *ms)).collect(),
    }
}

#[test]
fn a_session_ends_at_its_recorded_end_or_after_its_active_time() {
    let slept = json!({ "startTime": 1_000_000, "endTime": 40_000_000, "duration": 2_700_000 });
    assert_eq!(session_end(&slept, 1_000_000, 2_700_000.0), 40_000_000);
    let old = json!({ "startTime": 1_000_000, "duration": 2_700_000 });
    assert_eq!(session_end(&old, 1_000_000, 2_700_000.0), 3_700_000);
    let junk = json!({ "startTime": 1_000_000, "endTime": 5, "duration": 60_000 });
    assert_eq!(session_end(&junk, 1_000_000, 60_000.0), 1_060_000);
}

#[test]
fn the_open_session_counts_toward_totals_days_and_sessions() {
    let games = json!({
        "wuwa": { "playtime": {
            "totalPlaytime": 3_600_000.0,
            "sessionCount": 1.0,
            "dailyPlaytime": { "2026-09-24": 3_600_000.0 },
            "sessions": [{ "startTime": 1_000, "endTime": 3_601_000, "duration": 3_600_000 }],
        } },
    });
    let open = [
        live("wuwa", 9_000_000, 7_200_000, &[("2026-09-24", 1_800_000), ("2026-09-25", 5_400_000)]),
        live("zzz", 9_500_000, 600_000, &[("2026-09-25", 600_000)]),
    ];
    let (totals, daily) = collect(&games, &open);
    assert_eq!(totals["wuwa"].total_minutes, 180.0);
    assert_eq!(totals["wuwa"].sessions, 2.0);
    assert_eq!(totals["zzz"].total_minutes, 10.0);
    assert_eq!(daily["2026-09-24"]["wuwa"], 90.0);
    assert_eq!(daily["2026-09-25"]["wuwa"], 90.0);
    assert_eq!(daily["2026-09-25"]["zzz"], 10.0);

    let (_, rows) = session_rows(&games, &open);
    let open_row = rows.iter().find(|r| r.game_id == "wuwa" && r.live).unwrap();
    assert!(!open_row.local, "an open session cannot be removed");
    assert_eq!(session_json(open_row)["live"], json!(true));
    assert!(session_json(&rows[rows.len() - 1]).get("live").is_none());
}

#[test]
fn last_played_is_the_latest_session_end() {
    let games = json!({
        "wuwa": { "playtime": {
            "mostRecentSession": { "startTime": 1_000_000, "duration": 60_000 },
            "sessions": [{ "startTime": 1_000_000, "endTime": 50_000_000, "duration": 60_000 }],
        } },
        "zzz": { "playtime": { "mostRecentSession": { "startTime": 2_000_000, "duration": 60_000 } } },
    });
    let (totals, _) = collect(&games, &[]);
    let (_, rows) = session_rows(&games, &[]);
    let last = last_played(&rows, &totals);
    assert_eq!(last["wuwa"], 50_000_000, "the end, not the start");
    assert_eq!(last["zzz"], 2_060_000, "no rows left, so the saved marker");
    assert_eq!(session_json(&rows[0])["end"], json!(50_000_000));
}

#[test]
fn an_open_session_already_recorded_is_not_listed_twice() {
    let games = json!({ "wuwa": { "playtime": {
        "sessions": [{ "startTime": 1_700_000_000_000i64, "duration": 60_000 }],
    } } });
    let open = [live("wuwa", 1_700_000_000_000, 120_000, &[])];
    let (_, rows) = session_rows(&games, &open);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].local);
}

fn open_session(start: i64) -> ActiveSession {
    ActiveSession::new("wuwa".to_string(), "Client-Win64-Shipping.exe".to_string(), start)
}

#[test]
fn active_time_caps_long_gaps_and_ignores_clock_going_back() {
    let mut s = open_session(1_000_000);
    s.advance(1_001_000, "2026-09-24");
    s.advance(1_002_000, "2026-09-24");
    assert_eq!(s.active_ms, 2_000);
    s.advance(1_002_000 + 8 * 3_600_000, "2026-09-24");
    assert_eq!(s.active_ms, 2_000 + TICK_CAP_MS);
    let before = s.active_ms;
    s.advance(500_000, "2026-09-24");
    assert_eq!(s.active_ms, before);
    s.advance(501_000, "2026-09-24");
    assert_eq!(s.active_ms, before + 1_000);
}

#[test]
fn a_session_across_midnight_credits_each_day() {
    let mut s = open_session(1_000_000);
    for i in 1..=60 {
        let day = if i <= 20 { "2026-09-24" } else { "2026-09-25" };
        s.advance(1_000_000 + i * 1_000, day);
    }
    let mut pt = serde_json::Map::new();
    let total = record_session(&mut pt, &s, 1_060_000);
    assert_eq!(total, Some(60_000.0));
    assert_eq!(pt["dailyPlaytime"]["2026-09-24"].as_f64(), Some(20_000.0));
    assert_eq!(pt["dailyPlaytime"]["2026-09-25"].as_f64(), Some(40_000.0));
    assert_eq!(pt["sessions"][0]["duration"], json!(60_000));
    assert_eq!(pt["sessions"][0]["days"]["2026-09-24"], json!(20_000));

    assert_eq!(remove_session(&mut pt, 1_000_000), Some(60_000.0));
    assert!(pt["dailyPlaytime"].as_object().unwrap().is_empty());
    assert_eq!(pt["totalPlaytime"], json!(0.0));
}

#[test]
fn the_same_session_is_never_recorded_twice() {
    let mut s = open_session(1_000_000);
    s.advance(1_030_000, "2026-09-24");
    s.advance(1_060_000, "2026-09-24");
    let mut pt = serde_json::Map::new();
    assert!(record_session(&mut pt, &s, 1_060_000).is_some());
    assert!(record_session(&mut pt, &s, 1_060_000).is_none());
    assert_eq!(pt["sessionCount"], json!(1.0));
    assert_eq!(pt["totalPlaytime"], json!(60_000.0));
    assert!(pt["sessions"][0].get("days").is_none());
}

#[test]
fn an_open_session_survives_the_checkpoint_file() {
    let mut s = open_session(1_000_000);
    s.advance(1_030_000, "2026-09-24");
    s.advance(1_045_000, "2026-09-25");
    let back = ActiveSession::from_json(&s.to_json()).unwrap();
    assert_eq!(back.game_id, "wuwa");
    assert_eq!(back.proc_name, "Client-Win64-Shipping.exe");
    assert_eq!(back.start_ms, 1_000_000);
    assert_eq!(back.active_ms, 45_000);
    assert_eq!(back.last_tick_ms, 1_045_000);
    assert_eq!(back.days, s.days);
    assert_eq!(back.pid, None);
    assert_eq!(back.created_ms, None);
    assert!(ActiveSession::from_json(&json!({ "gameId": "a.b", "startMs": 5 })).is_none());
    assert!(ActiveSession::from_json(&json!({ "gameId": "wuwa", "startMs": 0 })).is_none());
}

#[test]
fn the_tracked_process_survives_the_checkpoint_file() {
    let mut s = open_session(1_000_000);
    s.pid = Some(4242);
    s.created_ms = Some(999_000);
    let saved = s.to_json();
    assert_eq!(saved["pid"], json!(4242));
    let back = ActiveSession::from_json(&saved).unwrap();
    assert_eq!(back.pid, Some(4242));
    assert_eq!(back.created_ms, Some(999_000));
    let old = json!({ "gameId": "wuwa", "startMs": 5, "pid": "x", "createdMs": -1 });
    let back = ActiveSession::from_json(&old).unwrap();
    assert_eq!((back.pid, back.created_ms), (None, None));
}

fn running(image: &str, created_ms: i64) -> Option<ProcessIdentity> {
    Some(ProcessIdentity {
        image: image.to_string(),
        created_ms,
    })
}

#[test]
fn only_the_same_run_of_the_game_is_picked_up_again() {
    let mut s = open_session(1_000_000);
    s.advance(1_060_000, "2026-09-24");
    s.pid = Some(4242);
    s.created_ms = Some(999_000);
    let exe = "client-win64-shipping.exe";
    assert_eq!(s.resumable_pid(Some(4242), |_| running(exe, 999_000)), Some(4242));
    assert_eq!(s.resumable_pid(Some(4242), |_| running(exe, 1_200_000)), None);
    assert_eq!(s.resumable_pid(Some(7), |_| running("notepad.exe", 999_000)), None);
    assert_eq!(s.resumable_pid(Some(4242), |_| None), None);
}

#[test]
fn a_session_without_a_creation_time_needs_a_process_that_ran_at_its_checkpoint() {
    let mut s = open_session(1_000_000);
    s.advance(1_060_000, "2026-09-24");
    let exe = "Client-Win64-Shipping.exe";
    assert_eq!(s.resumable_pid(Some(51), |_| running(exe, 990_000)), Some(51));
    assert_eq!(s.resumable_pid(Some(51), |_| running(exe, 1_100_000)), None);
    assert_eq!(s.resumable_pid(None, |_| running(exe, 990_000)), None);
    assert_eq!(s.resumable_pid(Some(51), |_| None), None);
    s.pid = Some(51);
    assert_eq!(s.resumable_pid(Some(51), |_| None), Some(51));
    assert_eq!(s.resumable_pid(Some(52), |_| None), None);
    assert_eq!(s.resumable_pid(Some(51), |_| running(exe, 1_100_000)), None);
}

#[test]
fn day_keys_step_back_by_calendar_day() {
    let today = chrono::Local::now().date_naive();
    assert_eq!(days_ago_key(0), today.format("%Y-%m-%d").to_string());
    assert_eq!(
        days_ago_key(1),
        today.pred_opt().unwrap().format("%Y-%m-%d").to_string()
    );
    assert_eq!(
        days_ago_key(372),
        (today - chrono::Days::new(372)).format("%Y-%m-%d").to_string()
    );
}
