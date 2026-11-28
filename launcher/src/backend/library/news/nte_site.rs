// ------------ Neverness to Everness News ------------
// Neverness to Everness posts news on a plain HTML site, so this scrapes the list pages and article banners and
// builds the slideshow from the newest articles.

use std::sync::OnceLock;
use std::time::Duration;

use regex_lite::Regex;
use serde_json::{json, Value};

use crate::backend::system::http;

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
        if items.len() >= super::MAX_ITEMS {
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
        super::article(&item.title, &item.url, super::short_date(&item.date))
    };

    Ok(super::envelope(
        notice_items
            .iter()
            .take(super::MAX_ITEMS)
            .map(as_guidance_item)
            .collect(),
        news_items
            .iter()
            .take(super::MAX_ITEMS)
            .map(as_guidance_item)
            .collect(),
        banner_slides,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
