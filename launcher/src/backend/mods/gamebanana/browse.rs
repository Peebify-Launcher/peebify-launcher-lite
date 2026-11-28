// ------------ GameBanana Browsing ------------
// The mod feed, search and category lists with their paging and caching, one mod's page, and the preview pictures
// of mods already installed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, library::game_profiles, ok_with, resolve_profile, system::http};
use super::{flatten_record, get_json, is_bad_request, is_nsfw, nsfw_allowed, preview_media, preview_url, API};
use super::install::{file_family, is_clean_file, mod_multi};

// ------------ Browsing And Search ------------
// The mod feed, search and category lists, including the paging and caching that stop the page from jumping around.
const DEFAULT_PER_PAGE: u64 = 16;

const MAX_PER_PAGE: u64 = 50;

const RAW_PER_PAGE: u64 = 50;

const SEARCH_PER_PAGE: u64 = 15;

const SEARCH_MAX_FETCHES: u64 = 10;

const SEARCH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

const SEARCH_CACHE_ENTRIES: usize = 8;

const UPDATE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const THUMBNAIL_PARALLELISM: usize = 4;

pub(super) const UPDATE_PARALLELISM: usize = 6;

pub(super) const MULTI_CHUNK: usize = 50;

const THUMBNAIL_PROPERTIES: &str = "_idRow,_aPreviewMedia";

const MAX_RAW_FETCHES_PER_REQUEST: u64 = 8;

const FEED_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

const FEED_CACHE_ENTRIES: usize = 8;

const CATEGORY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

// Returns GameBanana's sort name for a page sort choice, newest first by default.
fn sort_alias(sort: &str) -> &'static str {
    match sort {
        "updated" => "Generic_LatestModified",
        "likes" => "Generic_MostLiked",
        "views" => "Generic_MostViewed",
        "downloads" => "Generic_MostDownloaded",
        _ => "Generic_Newest",
    }
}

// Returns the total record count from a GameBanana reply, if it has one.
fn record_count(json: &Value) -> Option<u64> {
    json.get("_aMetadata")
        .and_then(|m| m.get("_nRecordCount"))
        .and_then(Value::as_u64)
}

// Returns the records of a GameBanana reply, empty when it has none.
fn records(json: &Value) -> &[Value] {
    json.get("_aRecords")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

// Returns how many pages a GameBanana reply spans, at least one.
fn page_count(json: &Value, per_page: u64) -> u64 {
    let per_page = json
        .get("_aMetadata")
        .and_then(|m| m.get("_nPerpage"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(per_page);
    record_count(json)
        .map(|r| r.div_ceil(per_page).max(1))
        .unwrap_or(1)
}

struct FeedQuery {
    gb_id: u64,
    sort: String,
    query: String,
    category: Option<u64>,
}

impl FeedQuery {
    // Tells whether the query is a text search rather than a plain feed.
    fn searching(&self) -> bool {
        !self.query.is_empty()
    }

    // Returns the GameBanana search address for one page of results.
    fn search_url(&self, page: u64) -> String {
        format!(
            "{API}/Util/Search/Results?_sSearchString={}&_idGameRow={}&_sModelName=Mod&_nPage={page}",
            urlencode(&self.query),
            self.gb_id
        )
    }

    // Returns the mod index address for one page, with the sort and any category filter.
    fn url(&self, page: u64, per_page: u64) -> String {
        let mut u = format!(
            "{API}/Mod/Index?_nPage={page}&_nPerpage={per_page}\
             &_aFilters%5BGeneric_Game%5D={}&_sSort={}",
            self.gb_id,
            sort_alias(&self.sort)
        );
        if let Some(id) = self.category {
            u.push_str(&format!("&_aFilters%5BGeneric_Category%5D={id}"));
        }
        u
    }
}

#[derive(Clone)]
struct SearchWorkingSet {
    records: Arc<Vec<Value>>,
    total_matches: u64,
    truncated: bool,
    downloads: HashMap<u64, u64>,
}

static SEARCH_CACHE: http::TtlCache<SearchWorkingSet> =
    http::TtlCache::new(SEARCH_CACHE_TTL, SEARCH_CACHE_ENTRIES);

pub(super) static UPDATE_CACHE: http::TtlCache<Vec<Value>> =
    http::TtlCache::new(UPDATE_CACHE_TTL, 16);

#[derive(Clone)]
pub(super) struct FeedWorkingSet {
    pub(super) clean: Arc<Vec<Value>>,
    pub(super) raw_seen: u64,
    pub(super) next_page: u64,
    pub(super) total: Option<u64>,
    pub(super) exhausted: bool,
    pub(super) started: std::time::Instant,
}

static FEED_CACHE: http::TtlCache<FeedWorkingSet> =
    http::TtlCache::new(FEED_CACHE_TTL, FEED_CACHE_ENTRIES);

static CATEGORY_CACHE: http::TtlCache<Vec<Value>> = http::TtlCache::new(CATEGORY_CACHE_TTL, 16);

// Returns the root category id of a mod record, read from its category link.
fn root_category_id(record: &Value) -> Option<u64> {
    record
        .get("_aRootCategory")?
        .get("_sProfileUrl")?
        .as_str()?
        .rsplit('/')
        .next()?
        .parse()
        .ok()
}

// Returns a whole number field of a record, zero when missing.
pub(super) fn number(record: &Value, key: &str) -> u64 {
    record.get(key).and_then(Value::as_u64).unwrap_or(0)
}

// Returns the value search results are ordered by for the chosen sort.
fn search_rank(record: &Value, sort: &str, downloads: &HashMap<u64, u64>) -> u64 {
    match sort {
        "updated" => number(record, "_tsDateModified").max(number(record, "_tsDateUpdated")),
        "likes" => number(record, "_nLikeCount"),
        "views" => number(record, "_nViewCount"),
        "downloads" => record
            .get("_idRow")
            .and_then(Value::as_u64)
            .and_then(|id| downloads.get(&id).copied())
            .unwrap_or(0),
        _ => number(record, "_tsDateAdded"),
    }
}

// Fetches download counts for a set of mods, giving an empty map when they cannot be read.
async fn download_counts(ids: &[u64]) -> HashMap<u64, u64> {
    let records = match mod_multi(ids, "_idRow,_nDownloadCount").await {
        Ok(records) => records,
        Err(e) => {
            log::warn!("gamebanana: download counts unavailable: {e}");
            return HashMap::new();
        }
    };
    records
        .into_iter()
        .filter_map(|(id, record)| Some((id, record.get("_nDownloadCount")?.as_u64()?)))
        .collect()
}

// Fetches up to ten pages of search results without duplicates, telling whether more were left.
async fn search_working_set(q: &FeedQuery) -> Result<(Vec<Value>, u64, bool), String> {
    let first = get_json(&q.search_url(1)).await?;
    let total_matches = record_count(&first).unwrap_or(0);
    let available = total_matches.div_ceil(SEARCH_PER_PAGE).max(1);
    let pages = available.min(SEARCH_MAX_FETCHES);

    let mut records_out: Vec<Value> = records(&first).to_vec();
    if pages > 1 {
        let requests = (2..=pages).map(|p| {
            let url = q.search_url(p);
            async move { get_json(&url).await }
        });
        for result in futures::future::join_all(requests).await {
            match result {
                Ok(json) => records_out.extend(records(&json).iter().cloned()),
                Err(e) => log::warn!("gamebanana: a search page failed: {e}"),
            }
        }
    }

    let mut seen = HashSet::new();
    records_out.retain(|r| {
        r.get("_idRow")
            .and_then(Value::as_u64)
            .is_some_and(|id| seen.insert(id))
    });

    Ok((records_out, total_matches, available > pages))
}

// Answers a search from cached results, filtering, sorting and paging them for the page.
async fn search_feed(
    app: &App,
    q: &FeedQuery,
    page: u64,
    per_page: u64,
) -> Result<Value, String> {
    let key = format!("{}:{}", q.gb_id, q.query.to_lowercase());
    let mut working = match SEARCH_CACHE.get(&key) {
        Some(hit) => hit,
        None => match search_working_set(q).await {
            Ok((fetched, total_matches, truncated)) => {
                let working = SearchWorkingSet {
                    records: Arc::new(fetched),
                    total_matches,
                    truncated,
                    downloads: HashMap::new(),
                };
                SEARCH_CACHE.set(&key, working.clone());
                working
            }
            Err(e) => {
                log::warn!("gamebanana: search failed: {e}");
                return Ok(err_response(e));
            }
        },
    };

    if q.sort == "downloads" && working.downloads.is_empty() {
        let ids: Vec<u64> = working
            .records
            .iter()
            .filter_map(|r| r.get("_idRow").and_then(Value::as_u64))
            .collect();
        working.downloads = download_counts(&ids).await;
        SEARCH_CACHE.set(&key, working.clone());
    }
    let SearchWorkingSet {
        records: records_out,
        total_matches,
        truncated,
        downloads,
    } = working;

    let allow_nsfw = nsfw_allowed(app);
    let mut matches: Vec<&Value> = records_out
        .iter()
        .filter(|r| allow_nsfw || !is_nsfw(r))
        .filter(|r| match q.category {
            Some(id) => root_category_id(r) == Some(id),
            None => true,
        })
        .collect();

    if q.sort != "relevance" {
        matches.sort_by_key(|r| std::cmp::Reverse(search_rank(r, &q.sort, &downloads)));
    }

    let mods: Vec<Value> = matches
        .iter()
        .skip(((page - 1) * per_page) as usize)
        .take(per_page as usize)
        .map(|r| flatten_record(r))
        .collect();

    Ok(ok_with(json!({
        "mods": mods,
        "totalPages": (matches.len() as u64).div_ceil(per_page).max(1),
        "hasMore": (matches.len() as u64) > page * per_page,
        "matches": matches.len(),
        "totalMatches": total_matches,
        "truncated": truncated,
    })))
}

// Estimates how many pages the feed has once NSFW mods are taken out.
fn visible_page_count(total: Option<u64>, clean: u64, raw_seen: u64, per_page: u64) -> u64 {
    let Some(total) = total else { return 1 };
    if raw_seen == 0 {
        return total.div_ceil(per_page).max(1);
    }
    let ratio = clean as f64 / raw_seen as f64;
    ((total as f64 * ratio).round() as u64)
        .div_ceil(per_page)
        .max(1)
}

// Returns one page of a game's mod feed or search, hiding NSFW mods unless they are allowed.
pub(in crate::backend) async fn feed(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let Some(gb_id) = game_profiles::mod_gamebanana_id(profile) else {
        return Ok(err_response(format!(
            "{} has no GameBanana page.",
            game_profiles::display_name(profile)
        )));
    };

    let page = args.get(1).and_then(Value::as_u64).unwrap_or(1).max(1);
    let q = FeedQuery {
        gb_id,
        sort: arg_str(args, 2).unwrap_or("new").to_string(),
        query: arg_str(args, 3).unwrap_or("").trim().to_string(),
        category: args.get(4).and_then(Value::as_u64).filter(|c| *c > 0),
    };
    let per_page = args
        .get(5)
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(1, MAX_PER_PAGE);

    if q.searching() {
        return search_feed(app, &q, page, per_page).await;
    }

    if nsfw_allowed(app) {
        let json = match get_json(&q.url(page, per_page)).await {
            Ok(v) => v,
            Err(e) => {
                log::warn!("gamebanana: feed request failed: {e}");
                return Ok(err_response(e));
            }
        };
        let mods: Vec<Value> = records(&json).iter().map(flatten_record).collect();
        let total_pages = page_count(&json, per_page);
        return Ok(ok_with(json!({
            "mods": mods,
            "totalPages": total_pages,
            "hasMore": page < total_pages,
        })));
    }

    let key = format!("{}:{}:{}", q.gb_id, q.sort, q.category.unwrap_or(0));
    let cached = FEED_CACHE
        .get(&key)
        .filter(|w| w.started.elapsed() < FEED_CACHE_TTL);
    let mut working = match cached {
        Some(hit) => hit,
        None => {
            let first = match get_json(&q.url(1, RAW_PER_PAGE)).await {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("gamebanana: feed request failed: {e}");
                    return Ok(err_response(e));
                }
            };
            let batch = records(&first);
            let total = record_count(&first);
            FeedWorkingSet {
                clean: Arc::new(batch.iter().filter(|r| !is_nsfw(r)).map(flatten_record).collect()),
                raw_seen: batch.len() as u64,
                next_page: 2,
                total,
                exhausted: batch.is_empty() || raw_page_count(total).is_some_and(|pages| pages < 2),
                started: std::time::Instant::now(),
            }
        }
    };

    let wanted = page * per_page;
    let failure = extend_feed(&q, &mut working, wanted).await;
    FEED_CACHE.set(&key, working.clone());

    let clean_len = working.clean.len() as u64;
    let skip = (page - 1) * per_page;
    if let Some(e) = failure {
        if clean_len <= skip {
            return Ok(err_response(e));
        }
    }
    let (total_pages, has_more) = feed_paging(&working, page, per_page);
    let mods: Vec<Value> = working
        .clean
        .iter()
        .skip(skip as usize)
        .take(per_page as usize)
        .cloned()
        .collect();

    Ok(ok_with(json!({
        "mods": mods,
        "totalPages": total_pages,
        "hasMore": has_more,
    })))
}

// Returns how many raw feed pages there are for a total, if the total is known.
fn raw_page_count(total: Option<u64>) -> Option<u64> {
    total.map(|t| t.div_ceil(RAW_PER_PAGE))
}

// Returns the page count to show and whether more pages follow for the loaded feed.
pub(super) fn feed_paging(working: &FeedWorkingSet, page: u64, per_page: u64) -> (u64, bool) {
    let clean_len = working.clean.len() as u64;
    let loaded_pages = clean_len.div_ceil(per_page).max(1);
    if working.exhausted {
        return (loaded_pages, clean_len > page * per_page);
    }
    let estimate = visible_page_count(working.total, clean_len, working.raw_seen, per_page);
    (estimate.max(loaded_pages).max(page + 1), true)
}

// Fetches more raw feed pages until enough clean mods are loaded, giving the first failure.
async fn extend_feed(q: &FeedQuery, working: &mut FeedWorkingSet, wanted: u64) -> Option<String> {
    let budget_end = working.next_page + MAX_RAW_FETCHES_PER_REQUEST - 1;
    let mut failure = None;
    while (working.clean.len() as u64) < wanted
        && !working.exhausted
        && working.next_page <= budget_end
    {
        let ratio = if working.raw_seen > 0 {
            (working.clean.len() as f64 / working.raw_seen as f64).max(0.2)
        } else {
            1.0
        };
        let short = wanted - working.clean.len() as u64;
        let needed = ((short as f64) / (ratio * RAW_PER_PAGE as f64)).ceil() as u64;
        let mut last = (working.next_page + needed.max(1) - 1).min(budget_end);
        if let Some(pages) = raw_page_count(working.total) {
            last = last.min(pages);
        }
        if last < working.next_page {
            working.exhausted = true;
            break;
        }
        let requests = (working.next_page..=last).map(|p| {
            let url = q.url(p, RAW_PER_PAGE);
            async move { get_json(&url).await }
        });
        let results = futures::future::join_all(requests).await;
        let clean = Arc::make_mut(&mut working.clean);
        let mut seen: HashSet<u64> = clean
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_u64))
            .collect();
        for result in results {
            match result {
                Ok(json) => {
                    let batch = records(&json);
                    working.next_page += 1;
                    if batch.is_empty() {
                        working.exhausted = true;
                        break;
                    }
                    working.raw_seen += batch.len() as u64;
                    clean.extend(
                        batch
                            .iter()
                            .filter(|r| !is_nsfw(r))
                            .map(flatten_record)
                            .filter(|r| {
                                r.get("id")
                                    .and_then(Value::as_u64)
                                    .is_none_or(|id| seen.insert(id))
                            }),
                    );
                }
                Err(e) => {
                    log::warn!("gamebanana: a feed page failed: {e}");
                    failure = Some(e);
                    break;
                }
            }
        }
        if failure.is_some() {
            break;
        }
        if raw_page_count(working.total).is_some_and(|pages| working.next_page > pages) {
            working.exhausted = true;
        }
    }
    failure
}

// Returns a game's GameBanana mod categories, cached for an hour.
pub(in crate::backend) async fn categories(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let Some(gb_id) = game_profiles::mod_gamebanana_id(profile) else {
        return Ok(ok_with(json!({ "categories": [] })));
    };

    let cache_key = gb_id.to_string();
    if let Some(categories) = CATEGORY_CACHE.get(&cache_key) {
        return Ok(ok_with(json!({ "categories": categories })));
    }

    let json = match get_json(&format!("{API}/Game/{gb_id}/ProfilePage")).await {
        Ok(v) => v,
        Err(e) => return Ok(err_response(e)),
    };

    let categories: Vec<Value> = json
        .get("_aModRootCategories")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|c| {
                    Some(json!({
                        "id": c.get("_idRow")?.as_u64()?,
                        "name": c.get("_sName")?.as_str()?,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();

    CATEGORY_CACHE.set(&cache_key, categories.clone());
    Ok(ok_with(json!({ "categories": categories })))
}

// ------------ Mod Details ------------
// Fetches one mod's page: description, preview images and downloadable files.

// Returns one mod's details with its description, preview images and downloadable files.
pub(in crate::backend) async fn mod_profile(_app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(mod_id) = args.first().and_then(Value::as_u64) else {
        return Ok(err_response("No mod was specified."));
    };

    let profile_url = format!("{API}/Mod/{mod_id}/ProfilePage");
    let downloads_url = format!("{API}/Mod/{mod_id}/DownloadPage");
    let (profile, downloads) = tokio::join!(get_json(&profile_url), get_json(&downloads_url));
    let profile = match profile {
        Ok(v) => v,
        Err(e) => return Ok(err_response(e)),
    };
    let (files, files_error) = match downloads {
        Ok(d) => (flatten_files(&d), None),
        Err(e) => {
            log::warn!("gamebanana: file list for mod {mod_id} failed: {e}");
            (Vec::new(), Some(e))
        }
    };

    let mut reply = flatten_record(&profile);
    reply["id"] = json!(mod_id);
    reply["updatedAt"] = json!(profile.get("_tsDateModified").and_then(Value::as_u64));
    reply["tagline"] = json!(profile.get("_sDescription").and_then(Value::as_str));
    reply["description"] = json!(profile
        .get("_sText")
        .and_then(Value::as_str)
        .map(html_to_text)
        .unwrap_or_default());
    reply["images"] = json!(preview_images(&profile));
    reply["files"] = json!(files);
    reply["filesError"] = json!(files_error);
    Ok(ok_with(reply))
}

// Percent-encodes text for use in an address query.
fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push_str("%20"),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// Turns a mod's HTML description into plain text with line breaks, dropping scripts and styles.
pub(super) fn html_to_text(html: &str) -> String {
    const BLOCK_TAGS: [&str; 12] = [
        "br",
        "p",
        "div",
        "li",
        "tr",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "blockquote",
    ];
    const VOID_CONTENT_TAGS: [&str; 2] = ["script", "style"];

    let mut out = String::with_capacity(html.len());
    let mut chars = html.chars().peekable();
    let mut tag = String::new();
    let mut skipping: Option<&str> = None;

    while let Some(c) = chars.next() {
        if c != '<' {
            if skipping.is_none() {
                out.push(c);
            }
            continue;
        }
        tag.clear();
        for t in chars.by_ref() {
            if t == '>' {
                break;
            }
            tag.push(t);
        }
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();

        if let Some(open) = skipping {
            if closing && name == open {
                skipping = None;
            }
            continue;
        }
        if let Some(t) = VOID_CONTENT_TAGS.iter().find(|t| **t == name) {
            if !closing {
                skipping = Some(t);
            }
            continue;
        }
        let line_only = matches!(name.as_str(), "li" | "tr");
        if BLOCK_TAGS.contains(&name.as_str()) && !(closing && line_only) {
            out.push('\n');
        }
    }

    let decoded = decode_entities(&out);
    let mut lines: Vec<&str> = Vec::new();
    for line in decoded.lines().map(str::trim) {
        if line.is_empty() && lines.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

// Replaces HTML entities with their characters, leaving unknown ones as written.
fn decode_entities(text: &str) -> String {
    const NAMED: [(&str, char); 22] = [
        ("nbsp", ' '),
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("apos", '\''),
        ("rsquo", '\u{2019}'),
        ("lsquo", '\u{2018}'),
        ("rdquo", '\u{201D}'),
        ("ldquo", '\u{201C}'),
        ("hellip", '\u{2026}'),
        ("mdash", '\u{2014}'),
        ("ndash", '\u{2013}'),
        ("laquo", '\u{00AB}'),
        ("raquo", '\u{00BB}'),
        ("bull", '\u{2022}'),
        ("middot", '\u{00B7}'),
        ("copy", '\u{00A9}'),
        ("reg", '\u{00AE}'),
        ("trade", '\u{2122}'),
        ("deg", '\u{00B0}'),
        ("times", '\u{00D7}'),
    ];

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest[1..]
            .find(';')
            .filter(|end| *end <= 10)
            .and_then(|end| {
                let entity = &rest[1..=end];
                let c = if let Some(num) = entity.strip_prefix('#') {
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => num.parse::<u32>().ok(),
                    }?;
                    if code == 0xA0 {
                        ' '
                    } else {
                        char::from_u32(code).filter(|c| *c != '\0')?
                    }
                } else {
                    NAMED.iter().find(|(name, _)| *name == entity)?.1
                };
                Some((c, end + 2))
            });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// Returns full, thumbnail and large picture addresses for each preview image of a mod.
fn preview_images(record: &Value) -> Vec<Value> {
    preview_media(record)
        .iter()
        .filter_map(|img| {
            let base = img.get("_sBaseUrl")?.as_str()?.trim_end_matches('/');
            let full = ["_sFile", "_sFile530", "_sFile220"]
                .iter()
                .find_map(|k| img.get(*k).and_then(Value::as_str))?;
            let thumb = ["_sFile220", "_sFile100", "_sFile530", "_sFile"]
                .iter()
                .find_map(|k| img.get(*k).and_then(Value::as_str))?;
            let hero = ["_sFile530", "_sFile220", "_sFile"]
                .iter()
                .find_map(|k| img.get(*k).and_then(Value::as_str))?;
            Some(json!({
                "url": format!("{base}/{full}"),
                "thumbUrl": format!("{base}/{thumb}"),
                "heroUrl": format!("{base}/{hero}"),
            }))
        })
        .collect()
}

// Turns a mod's download page into the file list the page shows, marking which are installable.
fn flatten_files(download_page: &Value) -> Vec<Value> {
    download_page
        .get("_aFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|f| {
            let av = f
                .get("_sAvResult")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            json!({
                "id": f.get("_idRow").and_then(Value::as_u64),
                "fileName": f.get("_sFile").and_then(Value::as_str).unwrap_or(""),
                "sizeBytes": f.get("_nFilesize").and_then(Value::as_u64).unwrap_or(0),
                "version": f.get("_sVersion").and_then(Value::as_str),
                "description": f.get("_sDescription").and_then(Value::as_str),
                "avResult": av,
                "installable": is_clean_file(f),
                "dateAdded": f.get("_tsDateAdded").and_then(Value::as_u64),
                "family": file_family(f.get("_sFile").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect()
}

// ------------ Thumbnails ------------
// Fills in missing preview pictures for mods that are already installed.

// Looks up preview pictures for installed GameBanana mods that lack one and saves them.
pub(in crate::backend) async fn backfill_thumbnails(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_id = game_profiles::profile_id(profile).to_string();

    use futures::StreamExt;

    let missing = super::super::mods_missing_thumbnails(app, &game_id);
    if missing.is_empty() {
        return Ok(ok_with(json!({ "updated": 0 })));
    }
    let mut ids: Vec<u64> = missing.iter().map(|(_, id)| *id).collect();
    ids.sort_unstable();
    ids.dedup();

    let batches = ids.chunks(MULTI_CHUNK).map(|chunk| async move {
        (chunk, mod_multi(chunk, THUMBNAIL_PROPERTIES).await)
    });
    let mut records = HashMap::new();
    let mut answered: HashSet<u64> = HashSet::new();
    let mut refused: Vec<Vec<u64>> = Vec::new();
    for (chunk, result) in futures::future::join_all(batches).await {
        sort_thumbnail_batch(chunk, result, &mut records, &mut answered, &mut refused);
    }
    while !refused.is_empty() && http::is_online_cached() {
        let halves: Vec<Vec<u64>> = refused
            .drain(..)
            .flat_map(|mut left| {
                let right = left.split_off(left.len() / 2);
                [left, right]
            })
            .collect();
        let results: Vec<_> = futures::stream::iter(halves)
            .map(|half| async move {
                let result = mod_multi(&half, THUMBNAIL_PROPERTIES).await;
                (half, result)
            })
            .buffer_unordered(THUMBNAIL_PARALLELISM)
            .collect()
            .await;
        for (half, result) in results {
            sort_thumbnail_batch(&half, result, &mut records, &mut answered, &mut refused);
        }
    }

    let thumbnails = thumbnail_answers(missing, &records, &answered);
    let updated = thumbnails.iter().filter(|(_, url)| url.is_some()).count();

    if !thumbnails.is_empty() {
        let blocking_app = app.clone();
        let blocking_game = game_id.clone();
        host::spawn_blocking(move || {
            super::super::set_mod_thumbnails(&blocking_app, &blocking_game, &thumbnails);
        })
        .await
        .map_err(|e| e.to_string())?;
    }

    if updated > 0 {
        log::info!("gamebanana: backfilled {updated} mod thumbnail(s) for {game_id}");
    }
    Ok(ok_with(json!({ "updated": updated })))
}

// Sorts one thumbnail lookup result into found records, answered ids or batches to split and retry.
pub(super) fn sort_thumbnail_batch(
    ids: &[u64],
    result: Result<HashMap<u64, Value>, String>,
    records: &mut HashMap<u64, Value>,
    answered: &mut HashSet<u64>,
    refused: &mut Vec<Vec<u64>>,
) {
    match result {
        Ok(found) => {
            answered.extend(ids);
            records.extend(found);
        }
        Err(e) if is_bad_request(&e) && ids.len() > 1 => refused.push(ids.to_vec()),
        Err(e) if is_bad_request(&e) => answered.extend(ids),
        Err(_) => {}
    }
}

// Pairs each mod folder with its found preview, or none when GameBanana answered without one.
pub(super) fn thumbnail_answers(
    missing: Vec<(String, u64)>,
    records: &HashMap<u64, Value>,
    answered: &HashSet<u64>,
) -> Vec<(String, Option<String>)> {
    missing
        .into_iter()
        .filter_map(|(folder, mod_id)| match records.get(&mod_id).and_then(preview_url) {
            Some(url) => Some((folder, Some(url))),
            None if answered.contains(&mod_id) => Some((folder, None)),
            None => None,
        })
        .collect()
}
