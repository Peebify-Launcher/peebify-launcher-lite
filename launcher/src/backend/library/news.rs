// ------------ Launcher News ------------
// Turns each game's news source into one common shape (notices, news and a slideshow) for the home screen. Most games
// have an adapter below; Hypergryph, DNA and Yostar keep theirs beside their downloaders, the rest use api.json.

use std::sync::OnceLock;
use std::time::Duration;

pub(in crate::backend) use channels::get_news_data;
use regex_lite::Regex;
use serde_json::{json, Value};

use crate::backend::games::{bluepoch, sophon};
use crate::backend::library::game_profiles;
use crate::backend::library::game_profiles::profile_str;
use crate::backend::system::http;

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

// ------------ News Command and Cache ------------
// Picks a game's news adapter, keeps results for ten minutes and falls back to the last good copy on failure.
// That copy is also kept on disk, so a fresh start can show the saved news at once while the real fetch runs.
mod channels {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;
    use serde_json::{json, Map, Value};

    use crate::backend::system::host::{self, App};
    use crate::backend::{arg_str, err_response, games::{hypergryph, silverpalace, yostar}, ok_with, resolve_profile, system::http};
    use super::super::game_profiles;

    const NEWS_CACHE_TTL: Duration = Duration::from_secs(60 * 10);
    const CONFIG_WAIT: Duration = Duration::from_secs(6);

    static NEWS_CACHE: http::TtlCache<Arc<Value>> =
        http::TtlCache::new(NEWS_CACHE_TTL, game_profiles::GAME_IDS.len());

    const SAVED_NEWS_NAME: &str = "news-cache.json";

    static SAVING: Mutex<()> = Mutex::new(());

    // Returns where the last good news of every game is saved on disk.
    fn saved_path(app: &App) -> std::path::PathBuf {
        app.backend().user_data.join(SAVED_NEWS_NAME)
    }

    // Reads every game's saved news from the file, or an empty map when it is missing or damaged.
    fn read_saved(path: &std::path::Path) -> Map<String, Value> {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
            .unwrap_or_default()
    }

    // Returns a game's last good news from disk, keeping none of the file in memory.
    async fn saved_news(app: &App, game_id: &str) -> Option<Value> {
        let (path, game_id) = (saved_path(app), game_id.to_string());
        host::spawn_blocking(move || read_saved(&path).remove(&game_id)).await.ok().flatten()
    }

    // Saves a game's news as its last good copy in the background, skipping unchanged news.
    fn save_news(app: &App, game_id: &str, news: &Value) {
        let (path, game_id, news) = (saved_path(app), game_id.to_string(), news.clone());
        host::spawn_blocking(move || {
            let _one_writer = SAVING.lock();
            let mut map = read_saved(&path);
            if map.get(&game_id) == Some(&news) {
                return;
            }
            map.insert(game_id, news);
            let written = serde_json::to_vec(&map)
                .map_err(|e| e.to_string())
                .and_then(|bytes| crate::backend::system::fs_util::write_atomic(&path, &bytes));
            if let Err(e) = written {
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

    // Fetches a HoYoverse game's news through its region's HoYoPlay, failing when the profile has no HoYoPlay id.
    async fn fetch_hoyoplay_news(profile: &Value) -> Result<Value, String> {
        let content = super::get_game_content(profile).await?;
        Ok(super::to_peebify_news(&content))
    }

    // Fetches news from the game's own adapter, or its base game's when it says so, or nothing for the Peebify feed.
    async fn fetch_adapter_news(profile: &Value) -> Option<(&'static str, Result<Value, String>)> {
        let profile = match profile.get("newsFromBase") == Some(&Value::Bool(true)) {
            true => game_profiles::profile(game_profiles::base_id(profile)),
            false => profile,
        };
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
            (Some("silverpalace"), _) => ("Silver Palace", silverpalace::get_news(profile).await),
            (_, Some("nexon")) => ("Nexon forum", super::get_news(profile).await),
            (_, Some("pgr")) => ("PGR", super::get_pgr_news().await),
            (_, Some("steam")) => ("Steam", super::get_steam_news(profile).await),
            (Some("netease"), _) => ("NTE", super::get_nte_news().await),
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

        if !crate::backend::system::remote_config::peebify_content_on(app) {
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

        let fetched = match api_config.news_url_for_client(Some(game_profiles::base_id(profile))) {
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

// ------------ Brown Dust II News ------------
// Reads the Brown Dust II site feeds. Notices and maintenance go in the notice list, the rest is news.

const BD2_PAGE_SIZE: usize = 40;
const BD2_EVENT_PAGE_SIZE: usize = 12;
const BD2_NOTICE_CATEGORIES: [&str; 2] = ["notice", "inspection"];

// Builds a news item linking to the site's own viewer, or nothing when the post has no subject.
fn bd2_article(item: &Value, site: &str, locale: &str) -> Option<Value> {
    let subject = as_str(item.get("subject")).trim();
    if subject.is_empty() {
        return None;
    }
    let jump = format!(
        "{}/{locale}/news/view?id={}",
        site.trim_end_matches('/'),
        as_str(item.get("id"))
    );
    Some(article(
        subject,
        jump,
        local_short_date(as_str(item.get("publishedAt")), 0),
    ))
}

// Collects either the notice and maintenance posts or all the others, without repeats.
fn bd2_collect(items: &[Value], notice: bool, site: &str, locale: &str) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::with_capacity(MAX_ITEMS);
    items
        .iter()
        .filter(|item| {
            BD2_NOTICE_CATEGORIES.contains(&as_str(item.get("category"))) == notice
        })
        .filter(|item| {
            let id = as_str(item.get("id")).to_string();
            if id.is_empty() || seen.contains(&id) {
                return false;
            }
            seen.push(id);
            true
        })
        .filter_map(|item| bd2_article(item, site, locale))
        .take(MAX_ITEMS)
        .collect()
}

// Builds slides from the media feed by priority, linking each to its YouTube video when it has one.
fn bd2_collect_slideshow(media: &Value) -> Vec<Value> {
    let empty = Vec::new();
    let mut items: Vec<&Value> = media.as_array().unwrap_or(&empty).iter().collect();
    items.sort_by_key(|entry| -as_i64(entry.get("priority")));
    items
        .into_iter()
        .filter_map(|entry| {
            let url = as_str(entry.get("posterUrl"));
            if url.is_empty() {
                return None;
            }
            let video = as_str(entry.get("videoId"));
            let jump = if video.is_empty() {
                String::new()
            } else {
                format!("https://www.youtube.com/watch?v={video}")
            };
            Some(slide(url, &jump))
        })
        .take(MAX_SLIDES)
        .collect()
}

// Fetches the Brown Dust II notices, events and media and shapes them for the home screen.
pub async fn get_bd2_news(profile: &Value) -> Result<Value, String> {
    let api = profile_str(profile, "bdNewsApiUrl").trim_end_matches('/').to_string();
    let site = profile_str(profile, "bdNewsUrl").to_string();
    let locale = profile_str(profile, "bdNewsLocale").to_string();

    let page_url = format!("{api}/notices?locale={locale}&page=0&limit={BD2_PAGE_SIZE}");
    let events_url = format!(
        "{api}/notices?locale={locale}&page=0&limit={BD2_EVENT_PAGE_SIZE}&category=event"
    );
    let media_url = format!("{api}/media?locale={locale}");
    let (page, events, media) = tokio::join!(
        http::get_json(&page_url),
        http::get_json(&events_url),
        http::get_json(&media_url)
    );
    let page = page?;

    let empty = Vec::new();
    let mut items: Vec<Value> = page
        .get("items")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .clone();

    match events {
        Ok(events) => {
            if let Some(list) = events.get("items").and_then(Value::as_array) {
                items.extend(list.iter().cloned());
            }
        }
        Err(e) => log::warn!(
            "Brown Dust II events feed failed ({e}), the news bucket falls back to the general list."
        ),
    }

    items.sort_by(|a, b| as_str(b.get("publishedAt")).cmp(as_str(a.get("publishedAt"))));

    let media = media.unwrap_or_else(|e| {
        log::warn!("Brown Dust II media feed failed ({e}), news will render without slides.");
        Value::Null
    });

    Ok(envelope(
        bd2_collect(&items, true, &site, &locale),
        bd2_collect(&items, false, &site, &locale),
        bd2_collect_slideshow(&media),
    ))
}

// ------------ Girls' Frontline 2 News ------------
// Reads the Sunborn website API for GF2: article buckets for notices and news, plus the rotating banner slides.

const API_BASE: &str = "https://gf2-web-us-api.sunborngame.com/website";
const GF2_ARTICLE_URL: &str = "https://gf2exilium.sunborngame.com/NewsInfo";

// Collects the titled articles of the given buckets, newest first and without repeats.
fn gf2_collect_articles(top: &Value, buckets: &[&str]) -> Vec<Value> {
    let empty = Vec::new();
    let mut items: Vec<&Value> = buckets
        .iter()
        .flat_map(|bucket| {
            top.get(bucket)
                .and_then(|v| v.as_array())
                .unwrap_or(&empty)
                .iter()
        })
        .filter(|a| !as_str(a.get("Title")).is_empty())
        .collect();

    items.sort_by(|a, b| as_str(b.get("Date")).cmp(as_str(a.get("Date"))));

    dedupe_take(items, |a| as_i64(a.get("Id")))
        .into_iter()
        .map(|a| {
            let id = as_i64(a.get("Id"));
            let type_id = as_i64(a.get("Type"));
            article(
                as_str(a.get("Title")),
                format!("{GF2_ARTICLE_URL}?id={id}&typeId={type_id}"),
                short_date(as_str(a.get("Date"))),
            )
        })
        .collect()
}

// Returns a banner's launcher image, falling back to its site picture.
fn gf2_banner_url(slide: &Value) -> &str {
    let launcher = as_str(slide.get("LauncherUrl"));
    if launcher.is_empty() {
        as_str(slide.get("PicUrl"))
    } else {
        launcher
    }
}

// Builds slides from the banner rotation in its sort order, skipping banners without an image.
fn gf2_collect_slideshow(rotation: &Value) -> Vec<Value> {
    let empty = Vec::new();
    let mut slides: Vec<&Value> = rotation
        .get("list")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty)
        .iter()
        .filter(|s| !gf2_banner_url(s).is_empty())
        .collect();

    slides.sort_by_key(|s| std::cmp::Reverse(as_i64(s.get("Sort"))));

    slides
        .into_iter()
        .take(MAX_SLIDES)
        .map(|s| slide(gf2_banner_url(s), as_str(s.get("JumpUrl"))))
        .collect()
}

// Shapes the GF2 article lists and banner rotation for the home screen.
fn gf2_to_peebify_news(top: &Value, rotation: &Value) -> Value {
    envelope(
        gf2_collect_articles(top, &["notice"]),
        gf2_collect_articles(top, &["newest", "news", "strategy"]),
        gf2_collect_slideshow(rotation),
    )
}

// Fetches GF2's top news and banner rotation, showing news without slides when the banners fail.
pub async fn get_gf2_news() -> Result<Value, String> {
    let top_url = format!("{API_BASE}/top_news_list");
    let rotation_url = format!("{API_BASE}/rotation");
    let (top, rotation) = tokio::join!(http::get_json(&top_url), http::get_json(&rotation_url));
    let top = top?;
    let rotation = rotation.unwrap_or_else(|e| {
        log::warn!("GF2 banner rotation failed ({e}), news will render without slides.");
        json!({})
    });
    Ok(gf2_to_peebify_news(
        top.get("data").unwrap_or(&Value::Null),
        rotation.get("data").unwrap_or(&Value::Null),
    ))
}

// ------------ HoYoPlay News ------------
// The Hoyoverse launcher's web API of each game's region gives each Hoyoverse game's news and banners.

// Fetches a HoYoverse game's posts and banners from its region's HoYoPlay content API.
pub async fn get_game_content(profile: &Value) -> Result<Value, String> {
    let game_id = game_profiles::endpoint(profile, "hoyoGameId").ok_or("profile has no hoyoGameId")?;
    http::get_json(&sophon::build_url(profile, "getGameContent", &[("game_id", &game_id)])?).await
}

// Splits HoYoPlay posts into announcements and news and turns banners into slides.
pub fn to_peebify_news(content_response: &Value) -> Value {
    let content = &content_response["data"]["content"];
    let empty: Vec<Value> = Vec::new();
    let posts = content["posts"].as_array().unwrap_or(&empty);
    let banners = content["banners"].as_array().unwrap_or(&empty);

    let as_item = |p: &Value| {
        article(
            p.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            p.get("link").and_then(|v| v.as_str()).unwrap_or(""),
            short_date(p.get("date").and_then(|v| v.as_str()).unwrap_or("")),
        )
    };

    let titled = |p: &&Value| !p["title"].as_str().unwrap_or("").trim().is_empty();
    let notice: Vec<Value> = posts
        .iter()
        .filter(|p| p["type"].as_str() == Some("POST_TYPE_ANNOUNCE"))
        .filter(titled)
        .take(MAX_ITEMS)
        .map(as_item)
        .collect();
    let news: Vec<Value> = posts
        .iter()
        .filter(|p| p["type"].as_str() != Some("POST_TYPE_ANNOUNCE"))
        .filter(titled)
        .take(MAX_ITEMS)
        .map(as_item)
        .collect();
    let slideshow: Vec<Value> = banners
        .iter()
        .filter_map(|b| {
            let url = b["image"]["url"].as_str().unwrap_or("");
            (!url.is_empty())
                .then(|| slide(url, b["image"]["link"].as_str().unwrap_or("")))
        })
        .take(MAX_SLIDES)
        .collect();

    envelope(notice, news, slideshow)
}

// ------------ Nexon Forum News ------------
// Reads a game's Nexon community forum (Blue Archive) through the small JSON API behind its web page.
// One call lists a board's threads, another describes the community and carries its banner carousel.

// Reads the profile's list of forum board ids, keeping only numeric ids without repeats.
fn profile_boards(profile: &Value, key: &str) -> Vec<String> {
    let mut boards: Vec<String> = Vec::new();
    for entry in profile.get(key).and_then(Value::as_array).into_iter().flatten() {
        let id = match entry {
            Value::String(text) => text.trim().to_string(),
            Value::Number(number) => number.to_string(),
            _ => continue,
        };
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) && !boards.contains(&id) {
            boards.push(id);
        }
    }
    boards
}

// Tells whether the text is safe to put in a forum address as it is.
fn is_plain_token(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

// Returns the forum page address of one thread.
fn thread_url(base: &str, alias: &str, board: &str, thread: &str) -> String {
    format!("{base}/{alias}/board_view?board={board}&thread={thread}")
}

// Returns the API address that lists the first page of a board's threads.
fn threads_url(base: &str, alias: &str, board: &str) -> String {
    format!(
        "{base}/api/v1/board/{board}/threads?alias={alias}&pageNo=1&blockStartKey=&blockStartNo=&paginationType=PAGING\
         &pageSize={MAX_ITEMS}&blockSize=5&hideType=WEB&headlineId=&searchKeywordType=THREAD_TITLE_AND_CONTENT&keywords="
    )
}

// Returns the API address that describes the community for a country.
fn community_url(base: &str, alias: &str, country: &str) -> String {
    format!("{base}/api/v1/community/{alias}?alias={alias}&countryCode={country}")
}

// Returns the forum's error message when the reply carries an error code, else nothing.
fn error_of(body: &Value) -> Option<String> {
    let code = body.get("errorCode").and_then(Value::as_i64)?;
    let message = body.get("error").and_then(Value::as_str).unwrap_or("no message");
    Some(format!("Nexon forum answered error {code}: {message}"))
}

// Returns the threads that are published, not hidden or deleted, and have a title.
fn visible_threads(body: &Value) -> Vec<&Value> {
    body.get("threads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|thread| {
            let hidden = thread.get("isDelete").and_then(Value::as_bool).unwrap_or(false)
                || thread.get("isWebHide").and_then(Value::as_bool).unwrap_or(false);
            let live = thread.get("release").and_then(Value::as_str).map_or(true, |r| r == "ON");
            !hidden && live && !as_str(thread.get("title")).trim().is_empty()
        })
        .collect()
}

// Turns a board's visible threads into news items, each with its date and thread id.
fn rows_from(body: &Value, base: &str, alias: &str, board: &str) -> Vec<(i64, i64, Value)> {
    visible_threads(body)
        .into_iter()
        .map(|thread| {
            let id = as_str(thread.get("threadId"));
            let at = as_i64(thread.get("createDate"));
            (
                at,
                as_i64(thread.get("threadId")),
                article(
                    as_str(thread.get("title")).trim(),
                    thread_url(base, alias, board, id),
                    local_month_day(at),
                ),
            )
        })
        .collect()
}

// Merges rows from several boards newest first, dropping repeated threads and capping the list.
fn merge_rows(mut rows: Vec<(i64, i64, Value)>) -> Vec<Value> {
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen: Vec<i64> = Vec::new();
    let mut merged = Vec::new();
    for (_, id, row) in rows {
        if id != 0 && seen.contains(&id) {
            continue;
        }
        seen.push(id);
        merged.push(row);
        if merged.len() == MAX_ITEMS {
            break;
        }
    }
    merged
}

// Builds slides from the community's banners, linking each to its target or the forum home.
fn slides_from(community: &Value, base: &str, alias: &str) -> Vec<Value> {
    let banners = community
        .pointer("/communityHome/webPlace/pcBanners")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let home = format!("{base}/{alias}");
    let mut seen: Vec<&str> = Vec::new();
    let mut slides = Vec::new();
    for banner in banners {
        let image = as_str(banner.get("webImageUrl")).trim();
        if !image.starts_with("https://") || seen.contains(&image) {
            continue;
        }
        let target = as_str(banner.get("linkValue")).trim();
        let jump = if target.starts_with("https://") {
            target.to_string()
        } else if !target.is_empty() && target.chars().all(|c| c.is_ascii_digit()) {
            format!("{home}/board_view?thread={target}")
        } else {
            home.clone()
        };
        seen.push(image);
        slides.push(slide(image, &jump));
        if slides.len() == MAX_SLIDES {
            break;
        }
    }
    slides
}

// Fetches a forum API reply, turning an error code in the body into an error.
async fn get_body(url: &str) -> Result<Value, String> {
    let body = http::get_json(url).await?;
    match error_of(&body) {
        Some(error) => Err(error),
        None => Ok(body),
    }
}

// Fetches one board's threads as dated news rows.
async fn board_rows(base: &str, alias: &str, board: &str) -> Result<Vec<(i64, i64, Value)>, String> {
    let body = get_body(&threads_url(base, alias, board)).await?;
    Ok(rows_from(&body, base, alias, board))
}

// Fetches several boards at once and merges them, giving an error only when every board failed.
async fn boards_rows(base: &str, alias: &str, boards: &[String]) -> (Vec<Value>, Option<String>) {
    let requests = boards.iter().map(|board| board_rows(base, alias, board));
    let mut rows = Vec::new();
    let mut loaded = false;
    let mut last_error = None;
    for result in futures::future::join_all(requests).await {
        match result {
            Ok(found) => {
                loaded = true;
                rows.extend(found);
            }
            Err(e) => last_error = Some(e),
        }
    }
    let error = if loaded { None } else { last_error };
    (merge_rows(rows), error)
}

// Fetches the forum's notices, news and banners, failing only when all of them came back empty.
pub async fn get_news(profile: &Value) -> Result<Value, String> {
    let base = profile_str(profile, "nexonForumUrl").trim_end_matches('/');
    let alias = profile_str(profile, "nexonForumAlias");
    let country = match profile_str(profile, "nexonCountryCode") {
        "" => "US",
        country => country,
    };
    if !base.starts_with("https://") || !is_plain_token(alias) || !is_plain_token(country) {
        return Err("profile is missing a valid Nexon forum address".to_string());
    }
    let notice_boards = profile_boards(profile, "nexonNoticeBoards");
    let news_boards = profile_boards(profile, "nexonNewsBoards");

    let community_address = community_url(base, alias, country);
    let ((notices, notice_error), (news, news_error), community) = futures::join!(
        boards_rows(base, alias, &notice_boards),
        boards_rows(base, alias, &news_boards),
        get_body(&community_address),
    );

    let slides = match &community {
        Ok(body) => slides_from(body, base, alias),
        Err(e) => {
            log::warn!("news: Nexon forum banners failed ({e}); showing none");
            Vec::new()
        }
    };
    if notices.is_empty() && news.is_empty() && slides.is_empty() {
        return Err(notice_error
            .or(news_error)
            .or(community.err())
            .unwrap_or_else(|| "the Nexon forum returned no posts".to_string()));
    }
    Ok(envelope(notices, news, slides))
}

// ------------ Neverness to Everness News ------------
// Neverness to Everness posts news on a plain HTML site, so this scrapes the list pages and article banners and
// builds the slideshow from the newest articles.

const NTE_ORIGIN: &str = "https://nte.perfectworld.com";
const SLIDESHOW_ARTICLE_COUNT: usize = 5;
const LIST_PAGES_PER_SECTION: usize = 3;
const BANNER_CACHE_TTL: Duration = Duration::from_secs(60 * 60 * 12);

static BANNER_CACHE: http::TtlCache<Option<String>> = http::TtlCache::new(BANNER_CACHE_TTL, 64);

const NEWS_SECTION: &str = "gamenews";
const NOTICES_SECTION: &str = "gamebroad";

// Returns the address of one list page of a news section, page zero being its index.
fn list_page_url(section: &str, page: usize) -> String {
    let file = if page == 0 {
        "index.html".to_string()
    } else {
        format!("index{page}.html")
    };
    format!("{NTE_ORIGIN}/en/article/news/{section}/{file}")
}

// Returns the pattern that finds named and numeric HTML entities.
fn entity_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"&(#[xX][0-9a-fA-F]+|#[0-9]+|[a-zA-Z][a-zA-Z0-9]*);").expect("static regex")
    })
}

// Returns the pattern that finds HTML tags.
fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<[^>]*>").expect("static regex"))
}

// Returns the pattern that reads one list entry's link, title and date.
fn list_item_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"<a\s[^>]*?href="([^"]+)"[^>]*>\s*<div class="listItem">[\s\S]*?<h2 class="title">([\s\S]*?)</h2>[\s\S]*?<p class="date">([\s\S]*?)</p>"#,
        )
        .expect("static regex")
    })
}

// Returns the pattern that finds an article's body.
fn article_content_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"<div class="articleContent">([\s\S]*?)</div>\s*<div class="rel articleBottom""#,
        )
        .expect("static regex")
    })
}

// Returns the pattern that finds an image's source address.
fn img_src_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"<img[^>]+src="([^"]+)""#).expect("static regex"))
}

// Decodes numeric and common named HTML entities, leaving unknown ones as they are.
fn decode_html_entities(text: &str) -> String {
    entity_re()
        .replace_all(text, |caps: &regex_lite::Captures<'_>| {
            let body = &caps[1];
            if let Some(numeric) = body.strip_prefix('#') {
                let code = if let Some(hex) = numeric
                    .strip_prefix('x')
                    .or_else(|| numeric.strip_prefix('X'))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    numeric.parse::<u32>().ok()
                };
                return match code.and_then(char::from_u32) {
                    Some(c) => c.to_string(),
                    None => caps[0].to_string(),
                };
            }
            match body {
                "amp" => "&".to_string(),
                "lt" => "<".to_string(),
                "gt" => ">".to_string(),
                "quot" => "\"".to_string(),
                "apos" => "'".to_string(),
                "nbsp" => " ".to_string(),
                "lsquo" => "\u{2018}".to_string(),
                "rsquo" => "\u{2019}".to_string(),
                "ldquo" => "\u{201C}".to_string(),
                "rdquo" => "\u{201D}".to_string(),
                "ndash" => "\u{2013}".to_string(),
                "mdash" => "\u{2014}".to_string(),
                "hellip" => "\u{2026}".to_string(),
                _ => caps[0].to_string(),
            }
        })
        .into_owned()
}

// Removes every HTML tag from the text.
fn strip_tags(html: &str) -> String {
    tag_re().replace_all(html, "").into_owned()
}

// Turns an HTML fragment into trimmed plain text.
fn clean_text(raw: &str) -> String {
    decode_html_entities(&strip_tags(raw)).trim().to_string()
}

struct ListItem {
    url: String,
    title: String,
    date: String,
}

// Reads the articles of a list page, with links made absolute.
fn parse_news_list_page(html: &str, page_url: &str) -> Vec<ListItem> {
    let base = url::Url::parse(page_url).ok();
    list_item_re()
        .captures_iter(html)
        .filter_map(|caps| {
            let href = &caps[1];
            let url = base.as_ref()?.join(href).ok()?.to_string();
            Some(ListItem {
                url,
                title: clean_text(&caps[2]),
                date: clean_text(&caps[3]),
            })
        })
        .collect()
}

// Returns the absolute address of the first image in an article's body, if any.
fn parse_article_banner_image(html: &str, article_url: &str) -> Option<String> {
    let content = article_content_re().captures(html)?;
    let img = img_src_re().captures(content.get(1)?.as_str())?;
    url::Url::parse(article_url)
        .ok()?
        .join(&img[1])
        .ok()
        .map(|u| u.to_string())
}

// Fetches one list page and reads its articles, naming the page in any error.
async fn fetch_news_list(url: String) -> Result<Vec<ListItem>, String> {
    let html = http::get_text(&url)
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    Ok(parse_news_list_page(&html, &url))
}

// Fetches a section's first list pages until it has enough articles, with the failures and request count.
async fn fetch_news_section(section: &str) -> (Vec<ListItem>, Vec<String>, usize) {
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    let mut failures = Vec::new();
    let mut requests = 0;
    for page in 0..LIST_PAGES_PER_SECTION {
        if items.len() >= MAX_ITEMS {
            break;
        }
        requests += 1;
        match fetch_news_list(list_page_url(section, page)).await {
            Ok(page) if page.is_empty() => break,
            Ok(page) => items.extend(page.into_iter().filter(|item| seen.insert(item.url.clone()))),
            Err(e) => failures.push(e),
        }
    }
    (items, failures, requests)
}

// Fails only when every list page failed, and logs a warning when just some did.
fn check_list_failures(failures: &[String], requests: usize) -> Result<(), String> {
    let Some(first) = failures.first() else {
        return Ok(());
    };
    if failures.len() >= requests {
        return Err(format!(
            "all {requests} NTE list pages failed, first error: {first}"
        ));
    }
    log::warn!(
        "NTE news: {} of {requests} list pages failed, first error: {first}",
        failures.len()
    );
    Ok(())
}

// Returns an article's banner as a slide, caching the image found for twelve hours.
async fn fetch_article_banner(item_url: String) -> Option<Value> {
    if let Some(cached) = BANNER_CACHE.get(&item_url) {
        let image = cached?;
        return Some(json!({ "url": image, "jumpUrl": item_url }));
    }
    let image = match http::get_text(&item_url).await {
        Ok(html) => parse_article_banner_image(&html, &item_url),
        Err(e) => {
            log::warn!("NTE news: failed to fetch article {item_url}: {e}");
            return None;
        }
    };
    BANNER_CACHE.set(&item_url, image.clone());
    Some(json!({ "url": image?, "jumpUrl": item_url }))
}

// Scrapes the NTE notices and news and builds slides from the newest articles' banners.
pub async fn get_nte_news() -> Result<Value, String> {
    let (
        (news_items, news_failures, news_requests),
        (notice_items, notice_failures, notice_requests),
    ) = tokio::join!(
        fetch_news_section(NEWS_SECTION),
        fetch_news_section(NOTICES_SECTION),
    );
    let failures: Vec<String> = news_failures.into_iter().chain(notice_failures).collect();
    check_list_failures(&failures, news_requests + notice_requests)?;
    if news_items.is_empty() && notice_items.is_empty() {
        return Err("NTE news: no articles parsed from any list page".to_string());
    }

    let banner_futures = news_items
        .iter()
        .take(SLIDESHOW_ARTICLE_COUNT)
        .map(|item| fetch_article_banner(item.url.clone()));
    let banner_slides: Vec<Value> = futures::future::join_all(banner_futures)
        .await
        .into_iter()
        .flatten()
        .collect();

    let as_guidance_item = |item: &ListItem| {
        article(&item.title, &item.url, short_date(&item.date))
    };

    Ok(envelope(
        notice_items
            .iter()
            .take(MAX_ITEMS)
            .map(as_guidance_item)
            .collect(),
        news_items
            .iter()
            .take(MAX_ITEMS)
            .map(as_guidance_item)
            .collect(),
        banner_slides,
    ))
}

// ------------ Punishing: Gray Raven News ------------
// Reads Kuro's public news JSON for PGR and splits it into notices, news and banner slides.

const JSON_BASE: &str = "https://media-cdn-zspms.kurogame.net/pnswebsite/website2.0/json/G167";
const PGR_ARTICLE_URL: &str = "https://pgr.kurogame.net/news";

const TYPE_NEWS: i64 = 47;
const TYPE_NOTICE: i64 = 48;
const TYPE_EVENT: i64 = 49;

const PICTURE_TYPE_NEWS_BANNER: i64 = 8;

// Collects the articles of the wanted types, newest first and without repeats.
fn pgr_collect_articles(main: &Value, wanted: &[i64]) -> Vec<Value> {
    let empty = Vec::new();
    let mut items: Vec<&Value> = main
        .get("article")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty)
        .iter()
        .filter(|a| wanted.contains(&as_i64(a.get("articleType"))))
        .collect();

    items.sort_by(|a, b| as_str(b.get("createTime")).cmp(as_str(a.get("createTime"))));

    dedupe_take(items, |a| as_i64(a.get("articleId")))
        .into_iter()
        .map(|a| {
            let id = as_i64(a.get("articleId"));
            article(
                as_str(a.get("articleTitle")),
                format!("{PGR_ARTICLE_URL}/{id}"),
                local_short_date(as_str(a.get("createTime")), UTC_PLUS_8),
            )
        })
        .collect()
}

// Builds slides from the news banner pictures in their sort order.
fn pgr_collect_slideshow(main: &Value) -> Vec<Value> {
    let empty = Vec::new();
    let mut pictures: Vec<&Value> = main
        .get("picture")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty)
        .iter()
        .filter(|p| as_i64(p.get("pictureType")) == PICTURE_TYPE_NEWS_BANNER)
        .filter(|p| !as_str(p.get("imgUrl")).is_empty())
        .collect();

    pictures.sort_by_key(|p| std::cmp::Reverse(as_i64(p.get("sortingMark"))));

    pictures
        .into_iter()
        .take(MAX_SLIDES)
        .map(|p| slide(as_str(p.get("imgUrl")), as_str(p.get("clickUrl"))))
        .collect()
}

// Splits PGR's menu feed into notices, news and events, and banner slides.
fn pgr_to_peebify_news(main: &Value) -> Value {
    envelope(
        pgr_collect_articles(main, &[TYPE_NOTICE]),
        pgr_collect_articles(main, &[TYPE_NEWS, TYPE_EVENT]),
        pgr_collect_slideshow(main),
    )
}

// Fetches PGR's public menu feed and shapes it for the home screen.
pub async fn get_pgr_news() -> Result<Value, String> {
    let main = http::get_json(&format!("{JSON_BASE}/MainMenu.json")).await?;
    Ok(pgr_to_peebify_news(&main))
}

// ------------ Reverse: 1999 News ------------
// Reads the Bluepoch site for Reverse: 1999. Notices, events and broadcasts come from numbered collections.

const COLLECTION_NOTICE: i64 = 6;
const COLLECTION_EVENT: i64 = 7;
const COLLECTION_BROADCAST: i64 = 8;

const PAGE_SIZE: i64 = 20;
const DEFAULT_SITE: &str = "https://re1999.bluepoch.com/";

// Returns the game's news site address, falling back to the Reverse: 1999 site.
fn bp_site_url(profile: &Value) -> &str {
    profile
        .get("bpNewsUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SITE)
}

// Collects the titled posts of the wanted collections, pinned first and then newest first.
fn bp_collect(page: &[Value], site: &str, wanted: &[i64]) -> Vec<Value> {
    let mut items: Vec<&Value> = page
        .iter()
        .filter(|a| wanted.contains(&as_i64(a.get("collectionId"))))
        .filter(|a| !as_str(a.get("title")).trim().is_empty())
        .collect();

    items.sort_by(|a, b| {
        let pinned = |v: &Value| v.get("isTop").and_then(Value::as_bool).unwrap_or(false);
        pinned(b)
            .cmp(&pinned(a))
            .then_with(|| as_str(b.get("onlineTime")).cmp(as_str(a.get("onlineTime"))))
    });

    dedupe_take(items, |a| as_i64(a.get("id")))
        .into_iter()
        .map(|a| {
            article(
                as_str(a.get("title")).trim(),
                bp_article_url(a).unwrap_or(site),
                local_short_date(as_str(a.get("onlineTime")), UTC_PLUS_8),
            )
        })
        .collect()
}

// Returns a post's own web link, if it has one.
fn bp_article_url(item: &Value) -> Option<&str> {
    ["jumpUrl", "linkUrl", "link"]
        .iter()
        .map(|key| as_str(item.get(*key)).trim())
        .find(|url| url.starts_with("https://") || url.starts_with("http://"))
}

// Builds slides from the launcher banner images.
fn bp_collect_slideshow(banner: &Value) -> Vec<Value> {
    let empty = Vec::new();
    banner
        .get("images")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .filter_map(|image| {
            let url = as_str(image.get("imageUrl"));
            (!url.is_empty()).then(|| slide(url, as_str(image.get("imageLink"))))
        })
        .take(MAX_SLIDES)
        .collect()
}

// Fetches the Bluepoch posts and banners, showing news without slides when the banners fail.
pub async fn get_bluepoch_news(profile: &Value) -> Result<Value, String> {
    let game_id = bluepoch::api_config(profile)?.game_id;
    let site = bp_site_url(profile);

    let (query, banner) = tokio::join!(
        bluepoch::activity_post(
            profile,
            "/activity/official/websites/information/query",
            json!({ "current": 1, "pageSize": PAGE_SIZE, "gameId": game_id }),
        ),
        bluepoch::activity_post(
            profile,
            "/activity/pc/launcher/banner",
            json!({ "gameId": game_id }),
        )
    );
    let query = query?;
    let banner = banner.unwrap_or_else(|e| {
        log::warn!("Bluepoch banners failed ({e}), news will render without slides.");
        Value::Null
    });

    let empty = Vec::new();
    let page = query
        .get("pageData")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    Ok(envelope(
        bp_collect(page, site, &[COLLECTION_NOTICE]),
        bp_collect(page, site, &[COLLECTION_EVENT, COLLECTION_BROADCAST]),
        bp_collect_slideshow(&banner),
    ))
}

// ------------ Steam News ------------
// Reads a Steam app's events, the feed behind Steam's News Hub, for games whose news only lives on Steam.
// Posts open on their own hub page, capsule images become slides and maintenance-style titles are notices.

const STEAM_EVENTS_API: &str = "https://store.steampowered.com/events/ajaxgetpartnereventspageable/";
const STEAM_ARTICLE_URL: &str = "https://store.steampowered.com/news/app";
const STEAM_CLAN_IMAGES: &str = "https://clan.akamai.steamstatic.com/images";

const FETCH_COUNT: usize = 40;

const NOTICE_KEYWORDS: [&str; 6] = [
    "maintenance",
    "notice",
    "compensation",
    "downtime",
    "hotfix",
    "server",
];

// Tells whether a post title reads like a maintenance or server notice.
fn is_notice(title: &str) -> bool {
    let title = title.to_lowercase();
    NOTICE_KEYWORDS.iter().any(|kw| title.contains(kw))
}

// Returns the News Hub page address of one event.
fn steam_event_url(event: &Value, app_id: &str) -> String {
    format!("{STEAM_ARTICLE_URL}/{app_id}/view/{}", as_str(event.get("gid")))
}

// Collects either the notice posts or the news posts, without repeats.
fn steam_collect_articles(events: &[&Value], app_id: &str, notice: bool) -> Vec<Value> {
    let matching: Vec<&Value> = events
        .iter()
        .copied()
        .filter(|event| is_notice(as_str(event.get("event_name"))) == notice)
        .collect();

    dedupe_take(matching, |event| as_i64(event.get("gid")))
        .into_iter()
        .map(|event| {
            article(
                as_str(event.get("event_name")).trim(),
                steam_event_url(event, app_id),
                local_month_day(as_i64(event.get("rtime32_start_time"))),
            )
        })
        .collect()
}

// Returns the address of an event's capsule image, or nothing when it has none.
fn steam_capsule_url(event: &Value) -> Option<String> {
    let clan = as_str(event.get("clan_steamid")).parse::<u64>().ok()? & 0xFFFF_FFFF;
    let data: Value = serde_json::from_str(as_str(event.get("jsondata"))).ok()?;
    let file = data
        .get("localized_capsule_image")?
        .as_array()?
        .iter()
        .map(|image| as_str(Some(image)))
        .find(|image| !image.is_empty())?;
    let plain = file
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    plain.then(|| format!("{STEAM_CLAN_IMAGES}/{clan}/{file}"))
}

// Builds slides from the events' capsule images, skipping repeated images.
fn steam_collect_slideshow(events: &[&Value], app_id: &str) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::with_capacity(MAX_SLIDES);
    let mut slides = Vec::with_capacity(MAX_SLIDES);
    for event in events {
        let Some(url) = steam_capsule_url(event) else {
            continue;
        };
        if seen.contains(&url) {
            continue;
        }
        slides.push(slide(&url, &steam_event_url(event, app_id)));
        seen.push(url);
        if slides.len() == MAX_SLIDES {
            break;
        }
    }
    slides
}

// Shapes the visible, titled events newest first into notices, news and slides.
fn steam_to_peebify_news(feed: &Value, app_id: &str) -> Value {
    let empty = Vec::new();
    let mut events: Vec<&Value> = feed
        .get("events")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .filter(|event| as_i64(event.get("hidden")) == 0)
        .filter(|event| !as_str(event.get("event_name")).trim().is_empty())
        .collect();

    events.sort_by_key(|event| std::cmp::Reverse(as_i64(event.get("rtime32_start_time"))));

    envelope(
        steam_collect_articles(&events, app_id, true),
        steam_collect_articles(&events, app_id, false),
        steam_collect_slideshow(&events, app_id),
    )
}

// Fetches the game's Steam events and shapes them for the home screen.
pub async fn get_steam_news(profile: &Value) -> Result<Value, String> {
    let app_id = super::game_profiles::required_str(profile, "steamAppId")?;
    let url = format!(
        "{STEAM_EVENTS_API}?clan_accountid=0&appid={app_id}&offset=0&count={FETCH_COUNT}&l=english"
    );
    let feed = http::get_json(&url).await?;
    if as_i64(feed.get("success")) != 1 {
        return Err(format!("Steam events for app {app_id} answered without success"));
    }
    Ok(steam_to_peebify_news(&feed, app_id))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // ------------ Launcher News Tests ------------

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

    // ------------ Brown Dust II News Tests ------------

    fn page() -> Vec<Value> {
        vec![
            json!({
                "id": "01M2SD0PKYQ3MMA8MQ5DNWSJYH",
                "subject": "Collaboration PV Sharing Event — Results",
                "category": "event",
                "publishedAt": "2026-09-18T05:00:19.129Z"
            }),
            json!({
                "id": "01M2EVM39RAHH6Q42CNWF707ZE",
                "subject": "Notice of Live Update on September 16 (UTC)",
                "category": "inspection",
                "publishedAt": "2026-09-14T08:00:15.132Z"
            }),
            json!({
                "id": "01M2PGNJ0P386ZPVS1FW1AX4MC",
                "subject": "Wallpaper | Chained Soldier 2",
                "category": "notice",
                "publishedAt": "2026-09-17T07:00:26.019Z"
            }),
            json!({
                "id": "01M2PGNJ0P386ZPVS1FW1AX4MC",
                "subject": "Wallpaper | Chained Soldier 2",
                "category": "notice",
                "publishedAt": "2026-09-17T07:00:26.019Z"
            }),
            json!({
                "id": "01KZZE44B93AJK5483HAH9JCCF",
                "subject": "   ",
                "category": "shop",
                "publishedAt": "2026-09-12T01:00:00.000Z"
            }),
        ]
    }

    #[test]
    fn maintenance_rides_with_notices_and_everything_else_is_news() {
        let items = page();
        let notices = bd2_collect(&items, true, "https://www.browndust2.com", "en-us");
        let news = bd2_collect(&items, false, "https://www.browndust2.com", "en-us");

        assert_eq!(notices.len(), 2, "notice + inspection, deduped");
        assert_eq!(
            notices[0]["content"],
            "Notice of Live Update on September 16 (UTC)"
        );
        assert_eq!(notices[1]["content"], "Wallpaper | Chained Soldier 2");

        assert_eq!(news.len(), 1, "the blank-subject shop post is dropped");
        assert_eq!(news[0]["content"], "Collaboration PV Sharing Event — Results");
    }

    #[test]
    fn an_article_links_to_the_sites_own_viewer_and_shows_a_short_date() {
        let items = page();
        let news = bd2_collect(&items, false, "https://www.browndust2.com/", "en-us");
        assert_eq!(
            news[0]["jumpUrl"],
            "https://www.browndust2.com/en-us/news/view?id=01M2SD0PKYQ3MMA8MQ5DNWSJYH"
        );
        assert_eq!(
            news[0]["time"],
            local("2026-09-18T05:00:19.129Z"),
            "the ISO timestamp becomes the viewer's own date"
        );
    }

    #[test]
    fn slides_are_ordered_by_priority_and_point_at_the_video() {
        let media = json!([
            { "posterUrl": "https://x/a.png", "videoId": "aaa", "priority": 10 },
            { "posterUrl": "https://x/c.png", "videoId": "ccc", "priority": 30 },
            { "posterUrl": "", "videoId": "ddd", "priority": 40 },
            { "posterUrl": "https://x/b.png", "priority": 20 }
        ]);
        let slides = bd2_collect_slideshow(&media);
        assert_eq!(slides.len(), 3, "a poster-less entry is skipped");
        assert_eq!(slides[0]["url"], "https://x/c.png");
        assert_eq!(slides[0]["jumpUrl"], "https://www.youtube.com/watch?v=ccc");
        assert_eq!(slides[1]["url"], "https://x/b.png");
        assert_eq!(slides[1]["jumpUrl"], "", "no videoId means no link");
        assert_eq!(slides[2]["url"], "https://x/a.png");
    }

    #[test]
    fn an_empty_media_feed_is_not_an_error() {
        assert!(bd2_collect_slideshow(&Value::Null).is_empty());
        assert!(bd2_collect_slideshow(&json!([])).is_empty());
    }

    // ------------ HoYoPlay News Tests ------------

    #[test]
    fn news_drops_blank_posts_and_imageless_banners_and_is_capped() {
        let mut posts: Vec<Value> = (0..20)
            .map(|i| json!({ "type": "POST_TYPE_INFO", "title": format!("news {i}"), "link": "https://j", "date": "09/18" }))
            .collect();
        posts.push(json!({ "type": "POST_TYPE_ANNOUNCE", "title": "  ", "link": "https://j", "date": "09/18" }));
        posts.push(json!({ "type": "POST_TYPE_ANNOUNCE", "title": "Maintenance", "link": "https://j", "date": "09/18" }));
        let banners: Vec<Value> = (0..8)
            .map(|i| {
                let url = if i == 0 { String::new() } else { format!("https://img/{i}") };
                json!({ "image": { "url": url, "link": "https://b" } })
            })
            .collect();
        let out = to_peebify_news(&json!({ "data": { "content": { "posts": posts, "banners": banners } } }));
        let notices = out["guidance"]["notice"]["contents"].as_array().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["content"], "Maintenance");
        assert_eq!(
            out["guidance"]["news"]["contents"].as_array().unwrap().len(),
            super::MAX_ITEMS
        );
        let slides = out["slideshow"].as_array().unwrap();
        assert_eq!(slides.len(), super::MAX_SLIDES);
        assert_eq!(slides[0]["url"], "https://img/1");
        assert_eq!(slides[0]["jumpUrl"], "https://b");
    }

    // ------------ Nexon Forum News Tests ------------

    const BASE: &str = "https://forum.nexon.com";
    const ALIAS: &str = "bluearchive-en";

    #[test]
    fn threads_become_articles_that_open_on_the_forum() {
        let body = json!({ "threads": [
            { "threadId": "3554410", "title": " Toy Pre-Orders ", "createDate": 1790668800, "release": "ON", "isSticky": true },
            { "threadId": "3550470", "title": "Developer's Letter", "createDate": 1790132400, "release": "ON" },
            { "threadId": "1", "title": "Deleted", "createDate": 1, "isDelete": true },
            { "threadId": "2", "title": "Hidden on web", "createDate": 2, "isWebHide": true },
            { "threadId": "3", "title": "Draft", "createDate": 3, "release": "OFF" },
            { "threadId": "4", "title": "   ", "createDate": 4 },
        ]});
        let rows = rows_from(&body, BASE, ALIAS, "3028");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].2["content"], "Toy Pre-Orders");
        assert_eq!(
            rows[0].2["jumpUrl"],
            "https://forum.nexon.com/bluearchive-en/board_view?board=3028&thread=3554410"
        );
    }

    #[test]
    fn boards_merge_newest_first_without_repeats_and_are_capped() {
        let mut rows = vec![
            (100, 1, article("Old", "https://x/1", "")),
            (300, 3, article("New", "https://x/3", "")),
            (200, 2, article("Mid", "https://x/2", "")),
            (300, 3, article("New again", "https://x/3", "")),
        ];
        let merged = merge_rows(rows.clone());
        let titles: Vec<&str> = merged.iter().filter_map(|a| a["content"].as_str()).collect();
        assert_eq!(titles, vec!["New", "Mid", "Old"]);
        for n in 10..40 {
            rows.push((n, n, article("Filler", "https://x/f", "")));
        }
        assert_eq!(merge_rows(rows).len(), MAX_ITEMS);
    }

    #[test]
    fn forum_banners_become_slides_with_safe_links() {
        let community = json!({ "communityHome": { "webPlace": { "pcBanners": [
            { "webImageUrl": "https://cdn.example/a.png", "linkType": "WEB_LINK", "linkValue": "https://forum.nexon.com/bluearchive-en/board_view?board=3218&thread=1" },
            { "webImageUrl": "https://cdn.example/a.png", "linkValue": "https://forum.nexon.com/other" },
            { "webImageUrl": "https://cdn.example/b.png", "linkValue": "3550498" },
            { "webImageUrl": "https://cdn.example/c.png", "linkValue": "javascript:alert(1)" },
            { "webImageUrl": "http://cdn.example/insecure.png", "linkValue": "3" },
            { "webImageUrl": "", "linkValue": "4" },
        ]}}});
        let slides = slides_from(&community, BASE, ALIAS);
        assert_eq!(slides.len(), 3);
        assert_eq!(slides[0]["jumpUrl"], "https://forum.nexon.com/bluearchive-en/board_view?board=3218&thread=1");
        assert_eq!(slides[1]["jumpUrl"], "https://forum.nexon.com/bluearchive-en/board_view?thread=3550498");
        assert_eq!(slides[2]["jumpUrl"], "https://forum.nexon.com/bluearchive-en");
    }

    #[test]
    fn board_ids_must_be_plain_numbers() {
        let profile = json!({ "nexonNoticeBoards": ["3028", 3219, "3028", "../x", "", true] });
        assert_eq!(profile_boards(&profile, "nexonNoticeBoards"), vec!["3028".to_string(), "3219".to_string()]);
        assert!(profile_boards(&json!({}), "nexonNoticeBoards").is_empty());
    }

    #[test]
    fn an_error_body_is_an_error_not_empty_news() {
        let failed = json!({ "errorCode": 4, "error": "invalid parameter" });
        assert!(error_of(&failed).unwrap().contains("invalid parameter"));
        assert!(error_of(&json!({ "threads": [] })).is_none());
    }

    // ------------ Neverness to Everness News Tests ------------

    #[test]
    fn list_failures_error_only_when_every_page_failed() {
        assert!(check_list_failures(&[], 6).is_ok());
        let some = ["a".to_string(), "b".to_string()];
        assert!(check_list_failures(&some, 6).is_ok());
        let all: Vec<String> = (0..6).map(|i| i.to_string()).collect();
        let err = check_list_failures(&all, 6).unwrap_err();
        assert!(err.contains("all 6 NTE list pages failed"));
    }

    #[test]
    fn titles_decode_named_decimal_and_hex_entities() {
        assert_eq!(
            decode_html_entities("It&rsquo;s &ldquo;here&rdquo; &mdash; 1&ndash;2&hellip;"),
            "It\u{2019}s \u{201C}here\u{201D} \u{2014} 1\u{2013}2\u{2026}"
        );
        assert_eq!(decode_html_entities("&#39;&#x27;&#X27;"), "'''");
        assert_eq!(decode_html_entities("Tom &amp; Jerry &lt;3"), "Tom & Jerry <3");
        assert_eq!(decode_html_entities("&#12a; &bogus;"), "&#12a; &bogus;");
    }

    // ------------ Reverse: 1999 News Tests ------------

    #[test]
    fn a_bluepoch_article_uses_its_own_link_when_the_feed_has_one() {
        let page = vec![
            json!({ "id": 1, "collectionId": 7, "title": "Event A", "onlineTime": "2026-09-18 10:00:00", "jumpUrl": "https://re1999.bluepoch.com/news/1" }),
            json!({ "id": 2, "collectionId": 8, "title": "Event B", "onlineTime": "2026-09-17 10:00:00" }),
        ];
        let news = bp_collect(&page, DEFAULT_SITE, &[COLLECTION_EVENT, COLLECTION_BROADCAST]);
        assert_eq!(news.len(), 2);
        assert_eq!(news[0]["jumpUrl"], "https://re1999.bluepoch.com/news/1");
        assert_eq!(news[1]["jumpUrl"], DEFAULT_SITE);
        assert_eq!(news[0]["time"], local("2026-09-18T10:00:00+08:00"));
    }

    // ------------ Steam News Tests ------------

    const CLAN: &str = "103582791468217258";

    fn event(gid: &str, name: &str, at: i64, capsule: Option<&str>) -> Value {
        let images = capsule.map_or_else(Vec::new, |file| vec![json!(file)]);
        json!({
            "gid": gid,
            "clan_steamid": CLAN,
            "event_name": name,
            "rtime32_start_time": at,
            "hidden": 0,
            "jsondata": json!({ "localized_capsule_image": images }).to_string(),
        })
    }

    #[test]
    fn posts_split_into_notices_and_news_that_open_on_their_own_hub_page() {
        let mut hidden = event("15", "Hidden draft", 1_761_700_000, None);
        hidden["hidden"] = json!(1);
        let feed = json!({ "success": 1, "events": [
            event("704408827984878090", "October 27th Update Complete", 1_761_552_000, None),
            event("760703279879422723", "[IMPORTANT] Upcoming Maintenance", 1_761_465_600, None),
            event("704409462168879435", "[EVENT] Website Event Live!", 1_761_638_400, None),
            event("14", "  ", 1_761_638_400, None),
            hidden,
        ]});
        let news = steam_to_peebify_news(&feed, "1335200");
        let notices = news["guidance"]["notice"]["contents"].as_array().unwrap();
        let posts = news["guidance"]["news"]["contents"].as_array().unwrap();

        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0]["jumpUrl"],
            "https://store.steampowered.com/news/app/1335200/view/760703279879422723"
        );
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0]["content"], "[EVENT] Website Event Live!");
        assert_eq!(
            posts[1]["jumpUrl"],
            "https://store.steampowered.com/news/app/1335200/view/704408827984878090"
        );
    }

    #[test]
    fn capsule_images_become_slides_newest_first_without_repeats() {
        let feed = json!({ "success": 1, "events": [
            event("1", "Older patch", 100, Some("aaa.jpg")),
            event("2", "Newest", 300, Some("logo.png")),
            event("3", "No image", 250, None),
            event("4", "Same logo", 200, Some("logo.png")),
            event("5", "Odd file", 150, Some("../x.png")),
        ]});
        let slides = steam_to_peebify_news(&feed, "1335200")["slideshow"].clone();
        let slides = slides.as_array().unwrap();

        assert_eq!(slides.len(), 2);
        assert_eq!(slides[0]["url"], "https://clan.akamai.steamstatic.com/images/38695850/logo.png");
        assert_eq!(slides[0]["jumpUrl"], "https://store.steampowered.com/news/app/1335200/view/2");
        assert_eq!(slides[1]["url"], "https://clan.akamai.steamstatic.com/images/38695850/aaa.jpg");
    }
}
