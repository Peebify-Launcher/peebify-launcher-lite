// ------------ Reverse: 1999 News ------------
// Reads the Bluepoch site for Reverse: 1999. Notices, events and broadcasts come from numbered collections.

use serde_json::{json, Value};

use crate::backend::games::bluepoch;
use super::{article, as_i64, as_str, dedupe_take, envelope, local_short_date, slide, MAX_SLIDES, UTC_PLUS_8};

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

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::local;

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
}
