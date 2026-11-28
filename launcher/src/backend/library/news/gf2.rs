// ------------ Girls' Frontline 2 News ------------
// Reads the Sunborn website API for GF2: article buckets for notices and news, plus the rotating banner slides.

use serde_json::{json, Value};

use crate::backend::system::http;
use super::{article, as_i64, as_str, dedupe_take, envelope, short_date, slide, MAX_SLIDES};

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
