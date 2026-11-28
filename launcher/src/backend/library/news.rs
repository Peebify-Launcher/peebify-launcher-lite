// ------------ Launcher News ------------
// Turns each game's news source into one common shape (notices, news and a slideshow) for the home screen. Most games
// have an adapter in a submodule; Hypergryph, DNA and Yostar keep theirs beside their downloaders, the rest use api.json.

use serde_json::{json, Value};

mod bd2;
mod gf2;
mod hoyoplay;
mod nexon_forum;
mod nte_site;
mod pgr;
mod r1999;
mod steam;

use bd2::get_bd2_news;
use gf2::get_gf2_news;
use pgr::get_pgr_news;
use r1999::get_bluepoch_news;
use steam::get_steam_news;

pub(crate) const MAX_ITEMS: usize = 12;
pub const MAX_SLIDES: usize = 5;

// Reads a whole number from a JSON number or numeric string, or nothing otherwise.
pub fn int_of(v: Option<&Value>) -> Option<i64> {
    match v {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

// Reads a whole number from a JSON number or numeric string, giving zero otherwise.
pub fn as_i64(v: Option<&Value>) -> i64 {
    int_of(v).unwrap_or(0)
}

// Reads a JSON string, giving an empty string when it is missing or not text.
pub fn as_str(v: Option<&Value>) -> &str {
    v.and_then(|x| x.as_str()).unwrap_or("")
}

// Turns a publisher's date into month-day form, leaving text it cannot read as it is.
pub(crate) fn short_date(date: &str) -> String {
    let trimmed = date.trim();
    let first = trimmed
        .split(|c: char| c.is_whitespace() || c == 'T')
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = first.split(['-', '/', '.']).collect();
    let (month, day) = match parts.as_slice() {
        [year, month, day] if year.len() == 4 => (*month, *day),
        [month, day] => (*month, *day),
        _ => return trimmed.to_string(),
    };
    match (month.parse::<u32>(), day.parse::<u32>()) {
        (Ok(m), Ok(d)) if (1..=12).contains(&m) && (1..=31).contains(&d) => {
            format!("{m:02}-{d:02}")
        }
        _ => trimmed.to_string(),
    }
}

const UTC_PLUS_8: i32 = 8 * 3600;

// Turns a publisher's date into the local month-day, reading zoneless times in the publisher's zone.
pub(crate) fn local_short_date(date: &str, source_offset_secs: i32) -> String {
    use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, TimeZone};
    let trimmed = date.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(trimmed) {
        return at.with_timezone(&Local).format("%m-%d").to_string();
    }
    let naive = [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ]
    .iter()
    .find_map(|format| NaiveDateTime::parse_from_str(trimmed, format).ok());
    let source = FixedOffset::east_opt(source_offset_secs);
    match (naive, source) {
        (Some(naive), Some(source)) => match source.from_local_datetime(&naive).single() {
            Some(at) => at.with_timezone(&Local).format("%m-%d").to_string(),
            None => short_date(trimmed),
        },
        _ => short_date(trimmed),
    }
}

// Builds one news list item from its title, link and date.
pub fn article(content: &str, jump_url: impl AsRef<str>, time: impl AsRef<str>) -> Value {
    json!({
        "content": content,
        "jumpUrl": jump_url.as_ref(),
        "time": time.as_ref(),
    })
}

// Builds one slideshow entry from its image and link.
pub(crate) fn slide(url: &str, jump_url: &str) -> Value {
    json!({ "url": url, "jumpUrl": jump_url })
}

// Drops repeated items by id and keeps at most the news list limit.
fn dedupe_take(items: Vec<&Value>, id_of: impl Fn(&Value) -> i64) -> Vec<&Value> {
    let mut seen: Vec<i64> = Vec::with_capacity(MAX_ITEMS);
    items
        .into_iter()
        .filter(|a| {
            let id = id_of(a);
            if seen.contains(&id) {
                return false;
            }
            seen.push(id);
            true
        })
        .take(MAX_ITEMS)
        .collect()
}

// Wraps notices, news and slides in the shape the home screen reads.
pub fn envelope(notice: Vec<Value>, news: Vec<Value>, slideshow: Vec<Value>) -> Value {
    json!({
        "guidance": {
            "notice": { "contents": notice },
            "news": { "contents": news },
        },
        "slideshow": slideshow,
    })
}

// Formats a Unix timestamp in seconds or milliseconds as the local month-day.
pub(crate) fn local_month_day(timestamp: i64) -> String {
    use chrono::TimeZone;
    let millis = if timestamp < 10_000_000_000 {
        timestamp.saturating_mul(1000)
    } else {
        timestamp
    };
    match chrono::Local.timestamp_millis_opt(millis) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            dt.format("%m-%d").to_string()
        }
        chrono::LocalResult::None => String::new(),
    }
}

pub(in crate::backend) use channels::get_news_data;

// ------------ News Command and Cache ------------
// Picks a game's news adapter, keeps results for ten minutes and falls back to the last good copy on failure.
// That copy is also kept on disk, so a fresh start can show the saved news at once while the real fetch runs.
mod channels {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;
    use serde_json::{json, Map, Value};

    use crate::backend::system::host::{self, App};
    use crate::backend::{arg_str, err_response, games::{hypergryph, yostar}, ok_with, resolve_profile, system::http};
    use super::super::game_profiles;
    use super::{hoyoplay, nexon_forum};

    const NEWS_CACHE_TTL: Duration = Duration::from_secs(60 * 10);
    const CONFIG_WAIT: Duration = Duration::from_secs(6);

    static NEWS_CACHE: http::TtlCache<Arc<Value>> =
        http::TtlCache::new(NEWS_CACHE_TTL, game_profiles::GAME_IDS.len());

    const SAVED_NEWS_NAME: &str = "news-cache.json";

    static SAVED: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

    // Returns where the last good news of every game is saved on disk.
    fn saved_path(app: &App) -> std::path::PathBuf {
        app.backend().user_data.join(SAVED_NEWS_NAME)
    }

    // Returns a game's last good news from disk, loading the saved file once on first use.
    async fn saved_news(app: &App, game_id: &str) -> Option<Value> {
        if SAVED.lock().is_none() {
            let path = saved_path(app);
            let read = host::spawn_blocking(move || {
                std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            SAVED.lock().get_or_insert(read);
        }
        SAVED.lock().as_ref()?.get(game_id).cloned()
    }

    // Saves a game's news as its last good copy in the background, skipping unchanged news.
    fn save_news(app: &App, game_id: &str, news: &Value) {
        let bytes = {
            let mut saved = SAVED.lock();
            let map = saved.get_or_insert_with(Map::new);
            if map.get(game_id) == Some(news) {
                return;
            }
            map.insert(game_id.to_string(), news.clone());
            serde_json::to_vec(map)
        };
        let Ok(bytes) = bytes else {
            return;
        };
        let path = saved_path(app);
        host::spawn_blocking(move || {
            if let Err(e) = crate::backend::system::fs_util::write_atomic(&path, &bytes) {
                log::debug!("news: could not save the copy on disk: {e}");
            }
        });
    }

    // Builds the successful reply carrying a game's news.
    fn news_response(game_id: &str, news: Value) -> Value {
        ok_with(json!({ "gameId": game_id, "data": news }))
    }

    // Describes how many notices, news items and slides the news holds, for the log.
    fn news_counts(news: &Value) -> String {
        let count = |pointer: &str| {
            news.pointer(pointer)
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        };
        format!(
            "notices={} news={} slides={}",
            count("/guidance/notice/contents"),
            count("/guidance/news/contents"),
            count("/slideshow")
        )
    }

    // Caches and returns freshly fetched news, or falls back to the stale copy when the fetch failed.
    fn serve_fetched(
        game_id: &str,
        source: &str,
        started: Instant,
        fetched: Result<Value, String>,
        stale: Option<Value>,
    ) -> Value {
        match fetched {
            Ok(news) => {
                log::info!(
                    "news: {game_id} via {source} ok {} in {} ms",
                    news_counts(&news),
                    started.elapsed().as_millis()
                );
                NEWS_CACHE.set(game_id, Arc::new(news.clone()));
                news_response(game_id, news)
            }
            Err(e) => stale_or_fail(game_id, source, stale, &e),
        }
    }

    // Returns the stale news after a failed fetch, or an error when there is nothing to show.
    fn stale_or_fail(game_id: &str, source: &str, stale: Option<Value>, error: &str) -> Value {
        match stale {
            Some(data) => {
                log::warn!("news: {game_id} via {source} failed ({error}); served stale");
                news_response(game_id, data)
            }
            None => {
                log::error!("news: {game_id} via {source} failed ({error}); nothing cached to serve");
                err_response("Failed to load news data")
            }
        }
    }

    // Fetches a HoYoverse game's news through HoYoPlay, failing when the profile has no HoYoPlay id.
    async fn fetch_hoyoplay_news(profile: &Value) -> Result<Value, String> {
        let Some(hoyo_game_id) = profile.get("hoyoGameId").and_then(Value::as_str) else {
            return Err("profile has no hoyoGameId".to_string());
        };
        let content = hoyoplay::get_game_content(hoyo_game_id).await?;
        Ok(hoyoplay::to_peebify_news(&content))
    }

    // Fetches news from the game's own adapter, or nothing when the game uses the Peebify feed.
    async fn fetch_adapter_news(profile: &Value) -> Option<(&'static str, Result<Value, String>)> {
        let install_mode = game_profiles::install_mode(profile);
        let news_source = profile.get("newsSource").and_then(|v| v.as_str());
        let pair = match (install_mode, news_source) {
            (Some("sophon"), _) => ("HoYoPlay", fetch_hoyoplay_news(profile).await),
            (Some("hypergryph"), _) => ("Hypergryph", hypergryph::get_news(profile).await),
            (Some("gf2"), _) => ("GF2", super::get_gf2_news().await),
            (Some("bluepoch"), _) => ("Bluepoch", super::get_bluepoch_news(profile).await),
            (Some("bd2"), _) => ("Brown Dust II", super::get_bd2_news(profile).await),
            (Some("dna"), _) => ("Duet Night Abyss", crate::backend::games::dna::get_news(profile).await),
            (Some("yostar"), _) => ("Yostar", yostar::get_news(profile).await),
            (_, Some("nexon")) => ("Nexon forum", nexon_forum::get_news(profile).await),
            (_, Some("pgr")) => ("PGR", super::get_pgr_news().await),
            (_, Some("steam")) => ("Steam", super::get_steam_news(profile).await),
            (Some("netease"), _) => ("NTE", super::nte_site::get_nte_news().await),
            _ => return None,
        };
        Some(pair)
    }

    // Saves news that fetched well as the last good copy and then serves the result.
    fn serve_and_save(
        app: &App,
        game_id: &str,
        source: &str,
        started: Instant,
        fetched: Result<Value, String>,
        stale: Option<Value>,
    ) -> Value {
        if let Ok(news) = &fetched {
            save_news(app, game_id, news);
        }
        serve_fetched(game_id, source, started, fetched, stale)
    }

    // Answers get-news-data from the cache, the game's adapter or the Peebify feed, with a saved-only mode.
    pub(crate) async fn get_news_data(app: &App, args: &[Value]) -> Result<Value, String> {
        let profile = match resolve_profile(app, arg_str(args, 0)) {
            Ok(profile) => profile,
            Err(refusal) => return Ok(refusal),
        };
        let game_id = game_profiles::profile_id(profile);

        let cached = NEWS_CACHE.get_aged(game_id);
        if let Some((data, true)) = &cached {
            return Ok(news_response(game_id, Value::clone(data)));
        }
        let stale = match cached.map(|(data, _)| Value::clone(&data)) {
            Some(data) => Some(data),
            None => saved_news(app, game_id).await,
        };

        let saved_only = args.get(1).and_then(|o| o.get("saved")).and_then(Value::as_bool) == Some(true);
        if saved_only {
            return Ok(ok_with(json!({ "gameId": game_id, "data": stale })));
        }
        let started = Instant::now();

        if let Some((source, fetched)) = fetch_adapter_news(profile).await {
            return Ok(serve_and_save(app, game_id, source, started, fetched, stale));
        }

        if !crate::backend::system::api_config::peebify_content_on(app) {
            return Ok(news_response(
                game_id,
                stale.unwrap_or_else(|| super::envelope(Vec::new(), Vec::new(), Vec::new())),
            ));
        }

        let api_config = app.backend().api_config.clone();
        if !api_config.is_loaded() {
            match tokio::time::timeout(CONFIG_WAIT, api_config.initialize()).await {
                Ok(Err(e)) => log::warn!("news: API config still empty after lazy init attempt: {e}"),
                Err(_) => log::warn!("news: API config not ready after {} s", CONFIG_WAIT.as_secs()),
                Ok(Ok(())) => {}
            }
        }

        let fetched = match api_config.news_url_for_client(Some(game_id)) {
            Some(url) => http::get_json(&url).await,
            None => Err("the API config is not loaded".to_string()),
        };
        Ok(serve_and_save(app, game_id, "api.json", started, fetched, stale))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn news_counts_reads_the_envelope() {
            let payload = super::super::envelope(
                vec![json!({}), json!({})],
                vec![json!({})],
                Vec::new(),
            );
            assert_eq!(news_counts(&payload), "notices=2 news=1 slides=0");
            assert_eq!(news_counts(&json!({})), "notices=0 news=0 slides=0");
        }

        #[test]
        fn failure_serves_stale_without_touching_the_cache() {
            let key = "news-test-stale";
            let stale = json!({ "slideshow": [1] });
            let served = serve_fetched(
                key,
                "test",
                Instant::now(),
                Err("offline".to_string()),
                Some(stale.clone()),
            );
            assert_eq!(served["success"], json!(true));
            assert_eq!(served["gameId"], json!(key));
            assert_eq!(served["data"], stale);
            assert!(NEWS_CACHE.get_aged(key).is_none());
        }

        #[test]
        fn failure_without_stale_is_an_error_and_is_not_cached() {
            let key = "news-test-empty";
            let served = serve_fetched(key, "test", Instant::now(), Err("offline".to_string()), None);
            assert_eq!(served["success"], json!(false));
            assert!(NEWS_CACHE.get_aged(key).is_none());
        }

        #[test]
        fn success_is_cached_under_the_requested_game() {
            let key = "news-test-ok";
            let payload = super::super::envelope(Vec::new(), Vec::new(), Vec::new());
            let served = serve_fetched(key, "test", Instant::now(), Ok(payload.clone()), None);
            assert_eq!(served["gameId"], json!(key));
            assert_eq!(NEWS_CACHE.get(key), Some(Arc::new(payload)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn local(rfc3339: &str) -> String {
        chrono::DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%m-%d")
            .to_string()
    }

    #[test]
    fn publisher_times_are_read_in_their_own_zone() {
        assert_eq!(
            local_short_date("2026-09-26 10:00:00", UTC_PLUS_8),
            local("2026-09-26T10:00:00+08:00")
        );
        assert_eq!(
            local_short_date("2026-01-01T00:30:00", UTC_PLUS_8),
            local("2026-01-01T00:30:00+08:00")
        );
        assert_eq!(
            local_short_date("2026-09-18T05:00:19.129Z", UTC_PLUS_8),
            local("2026-09-18T05:00:19.129Z"),
            "an explicit zone wins over the publisher's"
        );
        assert_eq!(local_short_date("2026-09-18", UTC_PLUS_8), "09-18");
        assert_eq!(local_short_date("09/18", UTC_PLUS_8), "09-18");
        assert_eq!(local_short_date("", UTC_PLUS_8), "");
    }

    #[test]
    fn short_date_normalises_every_publisher_format() {
        assert_eq!(short_date("2026-09-18 10:00:00"), "09-18");
        assert_eq!(short_date("2026-09-18T05:00:19.129Z"), "09-18");
        assert_eq!(short_date("2026/9/8"), "09-08");
        assert_eq!(short_date("09/18"), "09-18");
        assert_eq!(short_date("2026.09.18"), "09-18");
        assert_eq!(short_date(""), "");
        assert_eq!(short_date("Sep 18, 2026"), "Sep 18, 2026");
        assert_eq!(short_date("2026-13-01"), "2026-13-01");
    }

    #[test]
    fn the_envelope_carries_only_guidance_and_slides() {
        let out = envelope(Vec::new(), Vec::new(), Vec::new());
        assert!(out.get("social_media_list").is_none());
        assert!(out["guidance"]["notice"]["contents"].is_array());
        assert!(out["slideshow"].is_array());
    }
}
