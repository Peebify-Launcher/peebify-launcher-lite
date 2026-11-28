// ------------ Steam News ------------
// Reads a Steam app's events, the feed behind Steam's News Hub, for games whose news only lives on Steam.
// Posts open on their own hub page, capsule images become slides and maintenance-style titles are notices.

use serde_json::Value;

use crate::backend::system::http;
use super::{article, as_i64, as_str, dedupe_take, envelope, local_month_day, slide, MAX_SLIDES};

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
    let app_id = super::super::game_profiles::required_str(profile, "steamAppId")?;
    let url = format!(
        "{STEAM_EVENTS_API}?clan_accountid=0&appid={app_id}&offset=0&count={FETCH_COUNT}&l=english"
    );
    let feed = http::get_json(&url).await?;
    if as_i64(feed.get("success")) != 1 {
        return Err(format!("Steam events for app {app_id} answered without success"));
    }
    Ok(steam_to_peebify_news(&feed, app_id))
}

#[cfg(test)]
mod steam_tests {
    use super::*;
    use serde_json::json;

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
