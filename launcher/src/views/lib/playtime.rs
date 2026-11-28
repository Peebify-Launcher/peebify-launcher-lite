// ------------ Playtime Stats ------------
// Math and formatting behind the playtime page: totals per range, streaks, percent change, daily bars, and grouping
// sessions by day, all in local calendar days. Also the small shapes the playtime charts pass around.

use std::collections::HashMap;

use chrono::{Datelike, Days, Local, NaiveDate, NaiveTime, TimeZone, Utc};

use super::format::{fmt_clock_time, fmt_date, DateParts, TimeFormat};
use super::hooks::{now_ms, pinned};
use super::i18n::{t, tv, Arg};
use super::ipc::{DailyMap, SessionEntry};
use crate::views::data::games::GameId;

#[derive(Clone, Debug, PartialEq)]
pub struct ShareSlice {
    pub id: GameId,
    pub name: String,
    pub minutes: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameTotal {
    pub id: GameId,
    pub name: String,
    pub minutes: f64,
    pub sessions: f64,
    pub longest_session_minutes: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GameFilter {
    #[default]
    All,
    Game(GameId),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlaytimeRange {
    #[default]
    Week,
    Month,
    All,
}

impl PlaytimeRange {
    // Returns how many days the range covers, with zero meaning all time.
    pub fn days(self) -> u32 {
        match self {
            PlaytimeRange::Week => 7,
            PlaytimeRange::Month => 30,
            PlaytimeRange::All => 0,
        }
    }

    // Returns the range's name as the playtime page shows it.
    pub fn label(self) -> String {
        match self {
            PlaytimeRange::Week => t("games.playtime.range.week"),
            PlaytimeRange::Month => t("games.playtime.range.month"),
            PlaytimeRange::All => t("common.allTime"),
        }
    }
}

pub const MINI_DAYS: u32 = 14;

// ------------ Days ------------
// Days are local calendar days keyed YYYY-MM-DD, counted back from the day the caller passes as today.

// Returns today's local date, or the held clock's day during a snapshot run.
pub fn today() -> NaiveDate {
    if pinned() {
        return local_day(now_ms()).unwrap_or_default();
    }
    Local::now().date_naive()
}

// Formats a day as its YYYY-MM-DD key in the daily playtime map.
fn date_key(day: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", day.year(), day.month(), day.day())
}

// Returns the day the given number of days before today, or today if that cannot be counted.
fn days_ago(today: NaiveDate, n: u32) -> NaiveDate {
    today.checked_sub_days(Days::new(u64::from(n))).unwrap_or(today)
}

// Returns the moment a local day and time fall at in milliseconds, or NaN when the time does not exist.
fn local_ms(day: NaiveDate, time: NaiveTime) -> f64 {
    if pinned() {
        return Utc.from_utc_datetime(&day.and_time(time)).timestamp_millis() as f64;
    }
    Local.from_local_datetime(&day.and_time(time)).earliest().map_or(f64::NAN, |at| at.timestamp_millis() as f64)
}

// Returns the moment of noon on a local day in milliseconds.
fn noon(day: NaiveDate) -> f64 {
    local_ms(day, NaiveTime::from_hms_opt(12, 0, 0).unwrap_or_default())
}

// Returns the local day a moment in milliseconds falls on, or none for a non-finite moment.
fn local_day(ms: f64) -> Option<NaiveDate> {
    if !ms.is_finite() {
        return None;
    }
    if pinned() {
        return Utc.timestamp_millis_opt(ms as i64).single().map(|at| at.date_naive());
    }
    Local.timestamp_millis_opt(ms as i64).single().map(|at| at.date_naive())
}

// Tells whether a game id passes the filter, which every game does when all are shown.
fn takes(filter: GameFilter, id: &str) -> bool {
    match filter {
        GameFilter::All => true,
        GameFilter::Game(only) => only.as_str() == id,
    }
}

// Adds up one day's minutes for the games the filter takes, zero when the day has nothing.
fn day_minutes(daily: &DailyMap, key: &str, filter: GameFilter) -> f64 {
    let Some(day) = daily.get(key) else {
        return 0.0;
    };
    day.iter().filter(|(id, _)| takes(filter, id)).map(|(_, minutes)| minutes).sum()
}

// ------------ Totals And Streaks ------------
// Minutes over a range of days, per game, against the previous range, per day for the mini chart, and the current
// and longest runs of days played over the last year.

// Adds up the filtered minutes over a run of days that starts the given number of days back.
pub fn range_total(today: NaiveDate, daily: &DailyMap, days: u32, filter: GameFilter, offset_days: u32) -> f64 {
    (offset_days..offset_days + days).map(|i| day_minutes(daily, &date_key(days_ago(today, i)), filter)).sum()
}

// Adds up each game's minutes over the last given number of days, today included.
pub fn totals_by_game(today: NaiveDate, daily: &DailyMap, days: u32) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    for i in 0..days {
        for (id, minutes) in daily.get(&date_key(days_ago(today, i))).into_iter().flatten() {
            *out.entry(id.clone()).or_insert(0.0) += minutes;
        }
    }
    out
}

// Returns the rounded percent change from the previous total, or none when there was none or no change.
pub fn pct_change(current: f64, previous: f64) -> Option<f64> {
    if previous <= 0.0 {
        return None;
    }
    let pct = ((current - previous) / previous * 100.0 + 0.5).floor();
    (pct != 0.0).then_some(pct)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MiniDay {
    pub key: String,
    pub date: NaiveDate,
    pub minutes: f64,
    pub by_game: HashMap<String, f64>,
}

// Builds the mini chart's days, oldest first, each with its filtered minutes per game and in total.
pub fn build_mini_days(today: NaiveDate, daily: &DailyMap, days: u32, filter: GameFilter) -> Vec<MiniDay> {
    (0..days)
        .map(|i| {
            let date = days_ago(today, days - 1 - i);
            let key = date_key(date);
            let entries = daily.get(&key).into_iter().flatten();
            let by_game: HashMap<String, f64> =
                entries.filter(|(id, _)| takes(filter, id)).map(|(id, minutes)| (id.clone(), *minutes)).collect();
            let minutes = by_game.values().sum();
            MiniDay { key, date, minutes, by_game }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Streaks {
    pub current: u32,
    pub longest: u32,
}

// Counts the current run of played days and the longest run over the last year.
pub fn compute_streaks(today: NaiveDate, daily: &DailyMap, filter: GameFilter) -> Streaks {
    let active_at = |i: u32| day_minutes(daily, &date_key(days_ago(today, i)), filter) > 0.0;
    let (mut longest, mut run) = (0, 0);
    for i in (0..365).rev() {
        run = if active_at(i) { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let from = if active_at(0) { 0 } else { 1 };
    let current = (from..365).take_while(|i| active_at(*i)).count() as u32;
    Streaks { current, longest }
}

// Returns the moment a range starts at, the start of its first day, or no limit for all time.
pub fn range_cutoff(today: NaiveDate, range: PlaytimeRange) -> f64 {
    match range.days() {
        0 => f64::NEG_INFINITY,
        days => local_ms(days_ago(today, days - 1), NaiveTime::MIN),
    }
}

// ------------ Grouping By Day ------------
// Items grouped under their local day in first-seen order, each group dated by its day, and sessions newest first
// with each day's minutes added up.

#[derive(Clone, Debug, PartialEq)]
pub struct DayGroup<T> {
    pub key: String,
    pub date: NaiveDate,
    pub items: Vec<T>,
}

// Groups items under their local day in first-seen order, skipping items without a valid moment.
pub fn group_by_day<T>(items: impl IntoIterator<Item = T>, at: impl Fn(&T) -> f64) -> Vec<DayGroup<T>> {
    let mut groups: Vec<DayGroup<T>> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for item in items {
        let Some(date) = local_day(at(&item)) else {
            continue;
        };
        let key = date_key(date);
        let slot = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(DayGroup { key, date, items: Vec::new() });
            groups.len() - 1
        });
        groups[slot].items.push(item);
    }
    groups
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionDay {
    pub key: String,
    pub date: NaiveDate,
    pub items: Vec<SessionEntry>,
    pub minutes: f64,
}

// Groups sessions by day, newest first, with each day's minutes added up.
pub fn group_sessions_by_day(sessions: &[SessionEntry]) -> Vec<SessionDay> {
    let mut sorted = sessions.to_vec();
    sorted.sort_by(|a, b| b.start.total_cmp(&a.start));
    group_by_day(sorted, |session| session.start)
        .into_iter()
        .map(|day| {
            let minutes = day.items.iter().map(|session| session.minutes).sum();
            SessionDay { key: day.key, date: day.date, items: day.items, minutes }
        })
        .collect()
}

// Returns when a session ended, worked out from its length when no valid end was saved.
pub fn session_end(session: &SessionEntry) -> f64 {
    match session.end {
        Some(end) if end >= session.start => end,
        _ => session.start + session.minutes * 60_000.0,
    }
}

// Counts how many days after its start day a session ended, never less than zero.
pub fn end_day_offset(start_ms: f64, end_ms: f64) -> i64 {
    match (local_day(start_ms), local_day(end_ms)) {
        (Some(start), Some(end)) => (end - start).num_days().max(0),
        _ => 0,
    }
}

// ------------ Wording ------------
// Hours in short, a day's tooltip and heading, and a session's time range in the chosen clock.

// Formats minutes as rounded hours in short, or as less than an hour for a short time.
pub fn fmt_hours_short(min: f64) -> String {
    if min <= 0.0 {
        return tv("games.playtime.hoursShort", &[("h", Arg::Number(0.0))]);
    }
    let h = (min / 60.0 + 0.5).floor();
    if h < 1.0 {
        t("games.playtime.lessThanHour")
    } else {
        tv("games.playtime.hoursShort", &[("h", Arg::Number(h))])
    }
}

// Formats a day for its chart tooltip with weekday, day and month.
pub fn fmt_day_tip(date: NaiveDate) -> String {
    fmt_date(noon(date), DateParts { weekday: true, day: true, month: true, year: false })
}

// Formats a day's heading, naming today and yesterday and adding the year for another year.
pub fn fmt_day_heading(today: NaiveDate, date: NaiveDate) -> String {
    let tip = || Arg::Text(fmt_day_tip(date));
    match (today - date).num_days() {
        0 => tv("games.playtime.todayHeading", &[("date", tip())]),
        1 => tv("games.playtime.yesterdayHeading", &[("date", tip())]),
        _ if date.year() != today.year() => {
            fmt_date(noon(date), DateParts { weekday: true, day: true, month: true, year: true })
        }
        _ => fmt_day_tip(date),
    }
}

// Formats a session's start and end times in the chosen clock.
pub fn fmt_time_range(start_ms: f64, end_ms: f64, fmt: TimeFormat) -> String {
    let (start, end) = (fmt_clock_time(start_ms, fmt), fmt_clock_time(end_ms, fmt));
    tv("games.playtime.timeRange", &[("start", Arg::Text(start)), ("end", Arg::Text(end))])
}

// ------------ Tests ------------
// Range totals, streaks and grouping by day, against a fixed local "today".

#[cfg(test)]
mod tests {
    use super::*;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap()
    }

    fn key(days_back: u32) -> String {
        date_key(days_ago(today(), days_back))
    }

    fn daily(days: &[(u32, &[(&str, f64)])]) -> DailyMap {
        days.iter()
            .map(|(back, games)| (key(*back), games.iter().map(|(id, min)| (id.to_string(), *min)).collect()))
            .collect()
    }

    fn at(y: i32, m: u32, d: u32, h: u32, min: u32) -> f64 {
        Local.with_ymd_and_hms(y, m, d, h, min, 0).earliest().unwrap().timestamp_millis() as f64
    }

    fn wuwa() -> GameFilter {
        GameFilter::Game(GameId::Wuwa)
    }

    fn zzz() -> GameFilter {
        GameFilter::Game(GameId::Zzz)
    }

    fn sample() -> DailyMap {
        daily(&[
            (0, &[("wuwa", 30.0), ("zzz", 10.0)]),
            (6, &[("wuwa", 20.0)]),
            (7, &[("wuwa", 100.0)]),
            (13, &[("zzz", 5.0)]),
        ])
    }

    #[test]
    fn adds_every_games_minutes_over_the_last_n_days_today_included() {
        assert_eq!(key(0), "2026-03-15");
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::All, 0), 60.0);
        assert_eq!(range_total(today(), &sample(), 1, GameFilter::All, 0), 40.0);
    }

    #[test]
    fn counts_only_the_filtered_game() {
        assert_eq!(range_total(today(), &sample(), 7, wuwa(), 0), 50.0);
        assert_eq!(range_total(today(), &sample(), 7, zzz(), 0), 10.0);
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::Game(GameId::Genshin), 0), 0.0);
    }

    #[test]
    fn starts_the_range_the_given_number_of_days_back() {
        assert_eq!(range_total(today(), &sample(), 7, GameFilter::All, 7), 105.0);
        assert_eq!(range_total(today(), &sample(), 7, wuwa(), 7), 100.0);
    }

    #[test]
    fn gives_zero_with_no_days_or_no_data() {
        assert_eq!(range_total(today(), &sample(), 0, GameFilter::All, 0), 0.0);
        assert_eq!(range_total(today(), &DailyMap::new(), 30, GameFilter::All, 0), 0.0);
    }

    #[test]
    fn counts_the_current_run_through_today_and_the_longest_run() {
        let five: &[(&str, f64)] = &[("wuwa", 5.0)];
        let days = daily(&[(0, five), (1, &[("zzz", 5.0)]), (2, five), (10, five), (11, five), (12, five), (13, five)]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 3, longest: 4 });
    }

    #[test]
    fn keeps_a_run_going_from_yesterday_when_today_has_nothing_yet() {
        let days = daily(&[(1, &[("wuwa", 5.0)]), (2, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 2, longest: 2 });
    }

    #[test]
    fn ends_the_current_run_after_a_missed_day() {
        let days = daily(&[(2, &[("wuwa", 5.0)]), (3, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 0, longest: 2 });
    }

    #[test]
    fn counts_only_the_filtered_games_days() {
        let days = daily(&[(0, &[("wuwa", 5.0)]), (1, &[("zzz", 5.0)]), (2, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, wuwa()), Streaks { current: 1, longest: 1 });
        assert_eq!(compute_streaks(today(), &days, zzz()), Streaks { current: 1, longest: 1 });
    }

    #[test]
    fn ignores_days_with_zero_minutes_and_days_past_a_year_back() {
        let days = daily(&[(0, &[("wuwa", 0.0)]), (400, &[("wuwa", 5.0)]), (401, &[("wuwa", 5.0)])]);
        assert_eq!(compute_streaks(today(), &days, GameFilter::All), Streaks { current: 0, longest: 0 });
    }

    #[test]
    fn groups_items_by_their_local_day_keeping_first_seen_order() {
        let items = [
            ("a", at(2026, 3, 15, 23, 50)),
            ("b", at(2026, 3, 15, 0, 5)),
            ("c", at(2026, 3, 14, 18, 0)),
            ("d", at(2026, 3, 15, 12, 0)),
        ];
        let groups = group_by_day(items, |(_, at)| *at);
        let keys: Vec<&str> = groups.iter().map(|group| group.key.as_str()).collect();
        assert_eq!(keys, ["2026-03-15", "2026-03-14"]);
        let ids: Vec<Vec<&str>> = groups.iter().map(|group| group.items.iter().map(|(id, _)| *id).collect()).collect();
        assert_eq!(ids, [vec!["a", "b", "d"], vec!["c"]]);
    }

    #[test]
    fn dates_each_group_on_its_day() {
        let groups = group_by_day([at(2026, 1, 1, 0, 1)], |ms| *ms);
        assert_eq!(groups[0].key, "2026-01-01");
        assert_eq!(groups[0].date, NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
        assert_eq!(noon(groups[0].date), at(2026, 1, 1, 12, 0));
    }

    #[test]
    fn gives_no_groups_for_no_items() {
        assert!(group_by_day(Vec::<f64>::new(), |ms| *ms).is_empty());
    }
}
