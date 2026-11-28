// ------------ Builds And Branches ------------
// Asks the Hoyoverse API which build of a game is current, and which categories (game
// files, each voice language) it is made of, along with the credentials to fetch them.

use parking_lot::Mutex;
use serde_json::Value;

use crate::backend::system::http;
use super::{
    BRANCHES_CACHE, BRANCHES_CACHE_KEY, BUILD_URL, CATEGORY_GAME, CONTROL_MAX_RETRIES, CONTROL_RETRY_BASE_MS,
    HYP_API_URL, HYP_LANG, HYP_LAUNCHER_ID,
};

#[derive(Debug, Clone)]
pub struct Category {
    pub matching_field: String,
    pub manifest_id: String,
    pub manifest_url: String,
    pub chunk_prefix: String,
    pub chunk_compressed: bool,
    pub manifest_compressed: bool,
    pub total_bytes: u64,
    pub compressed_bytes: u64,
    pub file_count: u64,
}

#[derive(Debug, Clone)]
pub struct Build {
    pub tag: String,
    pub categories: Vec<Category>,
    pub unusable: Vec<String>,
}

impl Build {
    // Returns the category with the given matching field, or None.
    pub fn category(&self, matching_field: &str) -> Option<&Category> {
        self.categories
            .iter()
            .find(|c| c.matching_field == matching_field)
    }
}

// Tells whether a matching field names a voice language, with or without the mini prefix.
pub fn is_language_field(field: &str) -> bool {
    let f = field.strip_prefix("mini-").unwrap_or(field);
    matches!(f.as_bytes(), [a, b, b'-', c, d] if [a, b, c, d].iter().all(|x| x.is_ascii_lowercase()))
}

// Returns the game files first, then other non-voice categories, then the chosen voice pack.
pub fn install_categories<'a>(build: &'a Build, audio_language: &str) -> Vec<&'a Category> {
    let mut out: Vec<&Category> = build
        .categories
        .iter()
        .filter(|c| !is_language_field(&c.matching_field) && !c.matching_field.starts_with("mini-"))
        .collect();
    out.sort_by_key(|c| c.matching_field != CATEGORY_GAME);
    if let Some(audio) = build.category(audio_language) {
        out.push(audio);
    }
    out
}

// Returns the categories to install, failing when a needed one has no readable file list.
pub fn selected_categories<'a>(build: &'a Build, audio_language: &str) -> Result<Vec<&'a Category>, String> {
    let selected = |field: &str| field.is_empty() || field == audio_language || !(is_language_field(field) || field.starts_with("mini-"));
    match build.unusable.iter().find(|field| selected(field)) {
        Some(field) => Err(format!(
            "sophon: build {} lists the {} but its file list cannot be read, so nothing is installed from a partial list.",
            build.tag,
            if field.is_empty() { "a category".to_string() } else { category_label(field) }
        )),
        None => Ok(install_categories(build, audio_language)),
    }
}

// Returns a readable label for a category, such as game files or a language's audio.
pub fn category_label(matching_field: &str) -> String {
    match matching_field {
        CATEGORY_GAME => "game files".to_string(),
        "asb" => "asset bundles".to_string(),
        f if f.chars().all(|c| c.is_ascii_digit()) => "extra content".to_string(),
        f if is_language_field(f) => format!("{} audio", f.strip_prefix("mini-").unwrap_or(f)),
        f => f.to_string(),
    }
}

// Joins a URL prefix, name and suffix with a single slash.
pub(super) fn join_url(prefix: &str, name: &str, suffix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    format!("{prefix}/{name}{suffix}")
}

// Reads a number or numeric string as an integer, or zero.
pub(super) fn num(v: &Value) -> u64 {
    crate::backend::downloads::manifest::json_u64(Some(v)).unwrap_or(0)
}

// Reads a getBuild reply into its tag and categories, noting the ones without a usable download.
pub fn parse_build(body: &Value) -> Result<Build, String> {
    let data = body.get("data").ok_or_else(|| {
        format!(
            "sophon getBuild failed: {}",
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("no data")
        )
    })?;

    let listed = data
        .get("manifests")
        .and_then(|v| v.as_array())
        .ok_or("sophon getBuild returned no manifests")?;
    let read = |m: &Value| {
        let manifest = m.get("manifest")?;
        let id = manifest.get("id")?.as_str()?.to_string();
        let md = m.get("manifest_download")?;
        let cd = m.get("chunk_download")?;
        let stats = m.get("stats");
        Some(Category {
            matching_field: m.get("matching_field")?.as_str()?.to_string(),
            manifest_url: join_url(
                md.get("url_prefix")?.as_str()?,
                &id,
                md.get("url_suffix").and_then(|v| v.as_str()).unwrap_or(""),
            ),
            manifest_id: id,
            chunk_prefix: cd.get("url_prefix")?.as_str()?.to_string(),
            chunk_compressed: cd.get("compression").map(num).unwrap_or(0) != 0,
            manifest_compressed: md.get("compression").map(num).unwrap_or(0) != 0,
            total_bytes: stats
                .and_then(|s| s.get("uncompressed_size"))
                .map(num)
                .unwrap_or(0),
            compressed_bytes: stats
                .and_then(|s| s.get("compressed_size"))
                .map(num)
                .unwrap_or(0),
            file_count: stats
                .and_then(|s| s.get("file_count"))
                .map(num)
                .unwrap_or(0),
        })
    };
    let (mut categories, mut unusable) = (Vec::new(), Vec::new());
    for m in listed {
        match read(m) {
            Some(category) => categories.push(category),
            None => {
                let field = m.get("matching_field").and_then(Value::as_str).unwrap_or_default().to_string();
                log::warn!("sophon getBuild lists a manifest it gives no usable download for ({}).", if field.is_empty() { "unnamed" } else { &field });
                unusable.push(field);
            }
        }
    }

    if categories.is_empty() {
        return Err("sophon getBuild returned no usable manifests".into());
    }

    Ok(Build {
        tag: data
            .get("tag")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        categories,
        unusable,
    })
}

pub const BRANCH_MAIN: &str = "main";
pub(super) const BRANCH_PRE_DOWNLOAD: &str = "pre_download";

static PRE_DOWNLOAD_LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, PartialEq)]
pub struct BranchAuth {
    pub package_id: String,
    pub password: String,
    pub tag: String,
    pub branch: String,
    pub diff_tags: Vec<String>,
}

// Finds the game's branch entry by game id, else by biz.
fn find_branch_entry<'a>(
    body: &'a Value,
    biz: &str,
    game_id: Option<&str>,
) -> Result<Option<&'a Value>, String> {
    let branches = body
        .get("data")
        .and_then(|d| d.get("game_branches"))
        .and_then(|v| v.as_array())
        .ok_or("sophon getGameBranches returned no branches")?;

    Ok(game_id
        .and_then(|id| {
            branches
                .iter()
                .find(|b| b.pointer("/game/id").and_then(|v| v.as_str()) == Some(id))
        })
        .or_else(|| {
            branches
                .iter()
                .find(|b| b.pointer("/game/biz").and_then(|v| v.as_str()) == Some(biz))
        }))
}

// Reads the package id, password, tag, branch name and diff tags of one branch.
pub fn parse_branch(
    body: &Value,
    biz: &str,
    game_id: Option<&str>,
    key: &str,
) -> Result<BranchAuth, String> {
    let entry = find_branch_entry(body, biz, game_id)?
        .and_then(|b| b.get(key))
        .filter(|v| v.is_object())
        .ok_or_else(|| format!("sophon: no {key} branch for biz {biz}"))?;

    let field = |k: &str| {
        entry
            .get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    Ok(BranchAuth {
        package_id: field("package_id")
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no package_id"))?,
        password: field("password")
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no password"))?,
        tag: field("tag").unwrap_or_default(),
        branch: field("branch")
            .or_else(|| (key == BRANCH_MAIN).then(|| BRANCH_MAIN.to_string()))
            .ok_or_else(|| format!("sophon: {key} branch for {biz} has no branch name"))?,
        diff_tags: entry
            .get("diff_tags")
            .and_then(|v| v.as_array())
            .map(|tags| tags.iter().filter_map(|t| t.as_str()).filter(|t| !t.is_empty()).map(str::to_string).collect())
            .unwrap_or_default(),
    })
}

// Returns the game's pre-download branch entry, or None when none is open.
fn pre_download_entry<'a>(body: &'a Value, biz: &str, game_id: Option<&str>) -> Option<&'a Value> {
    find_branch_entry(body, biz, game_id)
        .ok()
        .flatten()
        .and_then(|b| b.get(BRANCH_PRE_DOWNLOAD))
        .filter(|v| v.is_object())
}

// Returns a dedupe key and log line for an open pre-download, or None when there is none.
pub(super) fn pre_download_log_key(body: &Value, biz: &str, game_id: Option<&str>) -> Option<(String, String)> {
    let entry = pre_download_entry(body, biz, game_id)?;
    Some(match parse_branch(body, biz, game_id, BRANCH_PRE_DOWNLOAD) {
        Ok(auth) => {
            let tag = if auth.tag.is_empty() {
                "an untagged build".to_string()
            } else {
                auth.tag
            };
            (
                format!("{biz}:{}:{tag}", auth.branch),
                format!("sophon: {biz} pre-download is open for {tag} on branch {}", auth.branch),
            )
        }
        Err(e) => {
            let fields: Vec<&str> = entry
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            (
                format!("{biz}:unreadable"),
                format!(
                    "sophon: {biz} pre-download entry could not be read ({e}); fields: {}",
                    fields.join(", ")
                ),
            )
        }
    })
}

// Logs an open pre-download once per build for the session.
fn note_pre_download(body: &Value, biz: &str, game_id: Option<&str>) {
    let Some((key, message)) = pre_download_log_key(body, biz, game_id) else {
        return;
    };
    let mut logged = PRE_DOWNLOAD_LOGGED.lock();
    if logged.contains(&key) {
        return;
    }
    logged.push(key);
    drop(logged);
    log::info!("{message}");
}

// Builds a HoYoPlay API URL with the launcher id, language and extra parameters.
pub(in crate::backend) fn build_url(endpoint: &str, params: &[(&str, &str)]) -> String {
    let mut url = url::Url::parse(&format!("{HYP_API_URL}/{endpoint}"))
        .expect("HYP_API_URL + endpoint is always a valid URL");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("launcher_id", HYP_LAUNCHER_ID);
        query.append_pair("language", HYP_LANG);
        for (k, v) in params {
            query.append_pair(k, v);
        }
    }
    url.to_string()
}

// Fetches the game branches with retries, reusing a two-minute cached copy when allowed.
async fn fetch_branches(allow_cached: bool) -> Result<Value, String> {
    if allow_cached {
        if let Some(body) = BRANCHES_CACHE.get(BRANCHES_CACHE_KEY) {
            return Ok(body);
        }
    }
    let url = build_url("getGameBranches", &[]);
    let body = http::with_retry(
        || http::get_json(&url),
        CONTROL_MAX_RETRIES,
        CONTROL_RETRY_BASE_MS,
        "sophon getGameBranches",
    )
    .await?;
    BRANCHES_CACHE.set(BRANCHES_CACHE_KEY, body.clone());
    Ok(body)
}

// Returns the main branch credentials for the profile's game, noting any open pre-download.
async fn branch_auth_for_profile(profile: &Value, allow_cached: bool) -> Result<BranchAuth, String> {
    let biz = profile
        .get("hoyoBiz")
        .and_then(|v| v.as_str())
        .ok_or("no hoyoBiz for sophon profile")?;
    let game_id = profile.get("hoyoGameId").and_then(|v| v.as_str());
    let body = fetch_branches(allow_cached).await?;
    note_pre_download(&body, biz, game_id);
    parse_branch(&body, biz, game_id, BRANCH_MAIN)
}

// Returns the main branch credentials from a fresh branch list.
pub async fn fetch_branch_auth_for_profile(profile: &Value) -> Result<BranchAuth, String> {
    branch_auth_for_profile(profile, false).await
}

// Returns the main branch credentials, reusing a recent branch list.
pub async fn cached_branch_auth_for_profile(profile: &Value) -> Result<BranchAuth, String> {
    branch_auth_for_profile(profile, true).await
}

// Adds the branch, package id, password and optional tag to an endpoint URL.
pub(super) fn build_query(endpoint: &str, auth: &BranchAuth, tag: Option<&str>) -> String {
    let mut url = url::Url::parse(endpoint).expect("Sophon endpoints are valid URLs");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("branch", &auth.branch);
        query.append_pair("package_id", &auth.package_id);
        query.append_pair("password", &auth.password);
        if let Some(tag) = tag {
            query.append_pair("tag", tag);
        }
    }
    url.to_string()
}

// Fetches the current build of the branch.
pub async fn fetch_build(auth: &BranchAuth) -> Result<Build, String> {
    fetch_build_at(auth, None).await
}

// Fetches the branch's build at a tag, or the current one, with retries.
pub(super) async fn fetch_build_at(auth: &BranchAuth, tag: Option<&str>) -> Result<Build, String> {
    let url = build_query(BUILD_URL, auth, tag);
    let body = http::with_retry(
        || http::get_json(&url),
        CONTROL_MAX_RETRIES,
        CONTROL_RETRY_BASE_MS,
        "sophon getBuild",
    )
    .await?;
    parse_build(&body)
}

pub(super) const MAX_MANIFEST_BYTES: u64 = 1 << 30;
