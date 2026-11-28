// ------------ Brown Dust II News ------------
// Reads the Brown Dust II site feeds. Notices and maintenance go in the notice list, the rest is news.

use serde_json::Value;

use crate::backend::system::http;
use super::super::game_profiles::profile_str;
use super::{article, as_i64, as_str, envelope, local_short_date, slide, MAX_ITEMS, MAX_SLIDES};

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

#[cfg(test)]
mod bd2_tests {
    use super::*;
    use super::super::tests::local;
    use serde_json::json;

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
}
