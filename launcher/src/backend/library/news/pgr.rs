// ------------ Punishing: Gray Raven News ------------
// Reads Kuro's public news JSON for PGR and splits it into notices, news and banner slides.

use serde_json::Value;

use crate::backend::system::http;
use super::{article, as_i64, as_str, dedupe_take, envelope, local_short_date, slide, MAX_SLIDES, UTC_PLUS_8};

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
