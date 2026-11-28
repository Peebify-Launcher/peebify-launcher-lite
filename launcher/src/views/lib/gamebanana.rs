// ------------ GameBanana Client ------------
// Talks to the backend to browse GameBanana: the mod feed, categories, mod pages, update checks, and installing a mod
// from a link.

use serde::Deserialize;
use serde_json::{json, Value};

use super::i18n::t;
use super::ipc::{parse, vocab};
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;

// ------------ Feed and Pages ------------
// A page of the feed with its paging, the categories, a mod's own page, and what a failed feed tells the user.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaMod {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub updated_at: Option<f64>,
    pub likes: f64,
    pub views: f64,
    pub category: Option<String>,
    pub submitter: Option<String>,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaFile {
    pub id: i64,
    pub file_name: String,
    pub size_bytes: f64,
    pub version: Option<String>,
    pub description: Option<String>,
    pub av_result: String,
    pub installable: bool,
    pub date_added: Option<f64>,
    pub family: Option<String>,
}

vocab!(GameBananaSort {
    Relevance = "relevance",
    #[default]
    New = "new",
    Updated = "updated",
    Likes = "likes",
    Views = "views",
    Downloads = "downloads",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct GameBananaCategory {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaImage {
    pub url: String,
    pub thumb_url: String,
    pub hero_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaProfile {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub likes: f64,
    pub views: f64,
    pub updated_at: Option<f64>,
    pub submitter: Option<String>,
    pub category: Option<String>,
    pub tagline: Option<String>,
    pub description: String,
    pub images: Vec<GameBananaImage>,
    pub files: Vec<GameBananaFile>,
    pub files_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedPage {
    pub mods: Vec<GameBananaMod>,
    pub total_pages: f64,
    pub has_more: bool,
    pub matches: f64,
    pub total_matches: f64,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedQuery {
    pub page: u32,
    pub sort: GameBananaSort,
    pub query: String,
    pub category: Option<i64>,
    pub per_page: u32,
}

// Builds the backend arguments for a feed page, sending category zero when none is picked.
pub fn feed_args(game: GameId, q: &FeedQuery) -> Vec<Value> {
    vec![
        json!(game.as_str()),
        json!(q.page),
        json!(q.sort.as_str()),
        json!(q.query),
        json!(q.category.unwrap_or(0)),
        json!(q.per_page),
    ]
}

// Reads a feed page and its paging from the reply, or returns the backend's error.
pub fn feed_page(reply: &Reply, page: u32) -> Result<FeedPage, String> {
    if !reply.ok() {
        return Err(reply.error().unwrap_or_default());
    }
    let number = |name: &str| reply.get::<f64>(name);
    let total_pages = number("totalPages").unwrap_or(1.0);
    Ok(FeedPage {
        mods: reply.value().get("mods").map(parse).unwrap_or_default(),
        total_pages,
        has_more: reply.get::<bool>("hasMore").unwrap_or(f64::from(page) < total_pages),
        matches: number("matches").unwrap_or(0.0),
        total_matches: number("totalMatches").unwrap_or(0.0),
        truncated: reply.get::<bool>("truncated") == Some(true),
    })
}

// Asks the backend for one page of a game's GameBanana mod feed.
pub fn game_banana_feed(
    cx: &mut Cx<'_>,
    game: GameId,
    q: FeedQuery,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<FeedPage, String>) + 'static,
) {
    let (args, page) = (feed_args(game, &q), q.page);
    rpc::call(cx, "gamebanana-feed", args, move |cx, screens, reply| then(cx, screens, feed_page(&reply, page)));
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedError {
    pub title: String,
    pub text: String,
}

// Tells whether an error names an HTTP 429 or 5xx status, meaning GameBanana is busy.
fn http_busy(error: &str) -> bool {
    error.match_indices("HTTP ").any(|(at, _)| {
        let code = &error.as_bytes()[at + 5..];
        code.starts_with(b"429") || (code.len() >= 3 && code[0] == b'5' && code[1..3].iter().all(u8::is_ascii_digit))
    })
}

// Returns the title and text a failed feed shows, for unreachable, busy or other errors.
pub fn feed_error_text(error: &str) -> FeedError {
    let lower = error.to_lowercase();
    let unreachable = lower.starts_with("request error") || lower.contains("timed out");
    if error.is_empty() || unreachable || lower.contains("error sending request") {
        return FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
    }
    if http_busy(error) || error.contains("Invalid JSON") || error.contains("empty response") {
        return FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
    }
    FeedError { title: t("ipc.gamebanana.loadFailed"), text: error.to_string() }
}

// Reads the category list from a reply, or an empty list when the call failed.
pub fn categories(reply: Option<&Reply>) -> Vec<GameBananaCategory> {
    let listed = reply.filter(|reply| reply.ok()).and_then(|reply| reply.value().get("categories"));
    listed.map(parse).unwrap_or_default()
}

// Asks the backend for a game's GameBanana mod categories.
pub fn game_banana_categories(
    cx: &mut Cx<'_>,
    game: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<GameBananaCategory>) + 'static,
) {
    rpc::read(cx, "gamebanana-categories", vec![json!(game.as_str())], move |cx, screens, reply| {
        then(cx, screens, categories(reply.as_ref()));
    });
}

// Asks the backend for a mod's GameBanana page, giving nothing when it failed.
pub fn game_banana_mod_profile(
    cx: &mut Cx<'_>,
    mod_id: i64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameBananaProfile>) + 'static,
) {
    let label = Some("actions.failed.loadMod");
    rpc::action(cx, label, "gamebanana-mod-profile", vec![json!(mod_id)], move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| parse(reply.value())));
    });
}

// ------------ Updates ------------
// Filling in missing thumbnails, which installed mods have a newer file, and updating one.

// Returns how many thumbnails the backfill filled in, zero when the reply says nothing.
pub fn backfilled(reply: Option<&Reply>) -> f64 {
    reply.and_then(|reply| reply.get::<f64>("updated")).unwrap_or(0.0)
}

// Asks the backend to fill in missing thumbnails for a game's installed mods.
pub fn backfill_mod_thumbnails(
    cx: &mut Cx<'_>,
    game: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, f64) + 'static,
) {
    rpc::read(cx, "gamebanana-backfill-thumbnails", vec![json!(game)], move |cx, screens, reply| {
        then(cx, screens, backfilled(reply.as_ref()));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModUpdate {
    pub mod_id: String,
    pub name: String,
    pub file_id: i64,
    pub version: Option<String>,
}

// Reads which installed mods have a newer file, or nothing when the check failed.
pub fn mod_updates(reply: Option<&Reply>) -> Option<Vec<ModUpdate>> {
    let reply = reply.filter(|reply| !reply.failed())?;
    Some(reply.value().get("updates").map(parse).unwrap_or_default())
}

// Asks the backend which of a game's installed mods have updates, forcing a fresh check if asked.
pub fn check_mod_updates(
    cx: &mut Cx<'_>,
    game: &str,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModUpdate>>) + 'static,
) {
    rpc::read(cx, "check-mod-updates", vec![json!(game), json!(force)], move |cx, screens, reply| {
        then(cx, screens, mod_updates(reply.as_ref()));
    });
}

// Builds the backend arguments for updating one installed mod.
pub fn update_args(game: GameId, mod_id: &str, file_id: Option<i64>) -> Vec<Value> {
    vec![json!(game.as_str()), json!(mod_id), json!(file_id)]
}

// Updates an installed mod from GameBanana and gives back its folder name when it worked.
pub fn update_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    mod_id: &str,
    file_id: Option<i64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = update_args(game, mod_id, file_id);
    rpc::action(cx, Some("actions.failed.updateMod"), "update-gamebanana-mod", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get::<String>("folderName")));
    });
}

// ------------ Installing ------------
// What an install is called, putting a mod in from GameBanana, and stopping a download.

// Returns what an install is called, adding the file's name when the mod has several files.
pub fn install_label(mod_name: &str, file_count: usize, file_name: &str) -> String {
    if file_count < 2 {
        return mod_name.to_string();
    }
    let base = match file_name.rfind('.') {
        Some(dot) if dot + 1 < file_name.len() => &file_name[..dot],
        _ => file_name,
    };
    let base = base.trim();
    if base.is_empty() {
        mod_name.to_string()
    } else {
        format!("{mod_name} ({base})")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModInstall {
    Installed { installed: Vec<String>, already_installed: bool },
    Cancelled,
    Failed(String),
}

// Reads whether a mod install finished, was cancelled or failed, with its reason.
pub fn mod_install(reply: &Reply) -> ModInstall {
    if reply.ok() {
        let installed = reply.get::<Vec<String>>("installed").unwrap_or_default();
        return ModInstall::Installed {
            installed,
            already_installed: reply.get::<bool>("alreadyInstalled") == Some(true),
        };
    }
    if reply.cancelled() {
        return ModInstall::Cancelled;
    }
    ModInstall::Failed(reply.error_or("ipc.gamebanana.installUnfinished"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallRequest {
    pub mod_id: i64,
    pub file_id: i64,
    pub mod_name: String,
    pub thumbnail_url: Option<String>,
}

// Builds the backend arguments for installing a mod file from GameBanana.
pub fn install_args(game: GameId, request: &InstallRequest) -> Vec<Value> {
    vec![
        json!(game.as_str()),
        json!(request.mod_id),
        json!(request.file_id),
        json!(request.mod_name),
        json!(request.thumbnail_url),
    ]
}

// Installs a mod file from GameBanana for a game and reports how it went.
pub fn install_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    request: &InstallRequest,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModInstall) + 'static,
) {
    let args = install_args(game, request);
    rpc::call(cx, "install-gamebanana-mod", args, move |cx, screens, reply| then(cx, screens, mod_install(&reply)));
}

// Stops a game's GameBanana mod download that is under way.
pub fn cancel_game_banana_install(cx: &mut Cx<'_>, game: GameId) {
    let label = Some("actions.failed.cancelModDownload");
    rpc::action(cx, label, "cancel-gamebanana-install", vec![json!(game.as_str())], |_, _, _| {});
}

// ------------ Tests ------------
// How the GameBanana calls read the backend's replies: complete ones, ones missing optional fields, and broken ones.

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected() -> Reply {
        Reply::new(json!({ "success": false, "error": "Backend gone." }))
    }

    fn hat() -> GameBananaMod {
        GameBananaMod {
            id: 7,
            name: "Hat".to_string(),
            profile_url: Some("https://gamebanana.com/mods/7".to_string()),
            version: Some("1.2".to_string()),
            updated_at: Some(1_700_000_000.0),
            likes: 3.0,
            views: 40.0,
            category: Some("Skins".to_string()),
            submitter: Some("Ana".to_string()),
            thumbnail_url: None,
        }
    }

    fn query(page: u32, sort: GameBananaSort, text: &str, category: Option<i64>) -> FeedQuery {
        FeedQuery { page, sort, query: text.to_string(), category, per_page: 20 }
    }

    #[test]
    fn reads_a_complete_page() {
        let reply = Reply::new(json!({
            "success": true,
            "mods": [{ "id": 7, "name": "Hat", "profileUrl": "https://gamebanana.com/mods/7", "version": "1.2",
                "updatedAt": 1_700_000_000, "likes": 3, "views": 40, "category": "Skins", "submitter": "Ana", "thumbnailUrl": null }],
            "totalPages": 4, "hasMore": false, "matches": 12, "totalMatches": 90, "truncated": true,
        }));
        let page = FeedPage {
            mods: vec![hat()],
            total_pages: 4.0,
            has_more: false,
            matches: 12.0,
            total_matches: 90.0,
            truncated: true,
        };
        assert_eq!(feed_page(&reply, 2), Ok(page));
        let args = feed_args(GameId::Wuwa, &query(2, GameBananaSort::Likes, "hat", Some(5)));
        assert_eq!(args, vec![json!("wuwa"), json!(2), json!("likes"), json!("hat"), json!(5), json!(20)]);
    }

    #[test]
    fn fills_in_what_a_page_leaves_out() {
        let page = feed_page(&Reply::new(json!({ "success": true, "totalPages": 3 })), 1).unwrap();
        assert_eq!(page, FeedPage { total_pages: 3.0, has_more: true, ..FeedPage::default() });
        assert_eq!(feed_args(GameId::Wuwa, &query(1, GameBananaSort::New, "", None))[4], json!(0));
        let bare = feed_page(&Reply::new(json!({ "success": true })), 1).unwrap();
        assert_eq!((bare.total_pages, bare.has_more), (1.0, false));
    }

    #[test]
    fn gives_the_error_for_a_failed_empty_broken_or_rejected_reply() {
        let error = |reply: Value| feed_page(&Reply::new(reply), 1);
        assert_eq!(error(json!({ "success": false, "error": "HTTP 503" })), Err("HTTP 503".to_string()));
        assert_eq!(error(json!({ "success": false })), Err(String::new()));
        assert_eq!(error(Value::Null), Err(String::new()));
        assert_eq!(error(json!("not json")), Err(String::new()));
        assert_eq!(feed_page(&rejected(), 1), Err("Backend gone.".to_string()));
    }

    #[test]
    fn says_gamebanana_cant_be_reached_for_no_error_or_a_network_error() {
        let unreachable =
            FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
        assert_eq!(feed_error_text(""), unreachable);
        assert_eq!(feed_error_text("Request error: dns"), unreachable);
        assert_eq!(feed_error_text("operation timed out"), unreachable);
    }

    #[test]
    fn says_gamebanana_is_busy_for_rate_limits_server_errors_and_bad_bodies() {
        let busy = FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
        assert_eq!(feed_error_text("HTTP 429"), busy);
        assert_eq!(feed_error_text("HTTP 502"), busy);
        assert_eq!(feed_error_text("Invalid JSON at 3"), busy);
    }

    #[test]
    fn shows_any_other_error_as_it_is() {
        let shown = FeedError { title: t("ipc.gamebanana.loadFailed"), text: "HTTP 404".to_string() };
        assert_eq!(feed_error_text("HTTP 404"), shown);
        assert_eq!(feed_error_text("HTTP 5x").text, "HTTP 5x");
    }

    #[test]
    fn lists_categories_or_none_when_the_reply_is_missing_them_or_failed() {
        let skins = GameBananaCategory { id: 1, name: "Skins".to_string() };
        let listed = Reply::new(json!({ "success": true, "categories": [{ "id": 1, "name": "Skins" }] }));
        assert_eq!(categories(Some(&listed)), vec![skins]);
        assert!(categories(Some(&Reply::new(json!({ "success": true })))).is_empty());
        assert!(categories(None).is_empty());
    }

    #[test]
    fn reads_the_mod_updates_none_when_left_out_and_no_answer_when_the_check_failed() {
        let update = ModUpdate {
            mod_id: "7".to_string(),
            name: "Hat".to_string(),
            file_id: 70,
            version: Some("1.3".to_string()),
        };
        let listed = Reply::new(
            json!({ "success": true, "updates": [{ "modId": "7", "name": "Hat", "fileId": 70, "version": "1.3" }] }),
        );
        assert_eq!(mod_updates(Some(&listed)), Some(vec![update]));
        assert_eq!(mod_updates(Some(&Reply::new(json!({ "success": true })))), Some(Vec::new()));
        assert_eq!(mod_updates(Some(&Reply::new(json!({ "success": false, "error": "HTTP 500" })))), None);
        assert_eq!(mod_updates(None), None);
    }

    #[test]
    fn counts_the_thumbnails_filled_in_zero_when_the_reply_has_no_count() {
        assert_eq!(backfilled(Some(&Reply::new(json!({ "updated": 4 })))), 4.0);
        assert_eq!(backfilled(Some(&Reply::new(json!({})))), 0.0);
        assert_eq!(backfilled(None), 0.0);
    }

    #[test]
    fn keeps_a_mod_page_with_its_files() {
        let page: GameBananaProfile = parse(&json!({ "success": true, "id": 7, "name": "Hat", "files": [] }));
        assert_eq!((page.id, page.name.as_str(), page.files.len()), (7, "Hat", 0));
    }

    #[test]
    fn reads_what_an_install_put_in() {
        let full = Reply::new(json!({ "success": true, "installed": ["Hat"], "alreadyInstalled": true }));
        let expected = ModInstall::Installed { installed: vec!["Hat".to_string()], already_installed: true };
        assert_eq!(mod_install(&full), expected);
        let bare = ModInstall::Installed { installed: Vec::new(), already_installed: false };
        assert_eq!(mod_install(&Reply::new(json!({ "success": true }))), bare);
        let request = InstallRequest { mod_id: 7, file_id: 70, mod_name: "Hat".to_string(), thumbnail_url: None };
        assert_eq!(
            install_args(GameId::Wuwa, &request),
            vec![json!("wuwa"), json!(7), json!(70), json!("Hat"), Value::Null]
        );
    }

    #[test]
    fn gives_no_error_for_a_cancelled_install_and_an_error_for_any_other_failure() {
        let install = |reply: Value| mod_install(&Reply::new(reply));
        let unfinished = ModInstall::Failed(t("ipc.gamebanana.installUnfinished"));
        assert_eq!(install(json!({ "success": false, "cancelled": true })), ModInstall::Cancelled);
        assert_eq!(
            install(json!({ "success": false, "error": "Archive damaged." })),
            ModInstall::Failed("Archive damaged.".to_string())
        );
        assert_eq!(install(json!({ "success": false })), unfinished);
        assert_eq!(install(Value::Null), unfinished);
        assert_eq!(mod_install(&rejected()), ModInstall::Failed("Backend gone.".to_string()));
    }

    #[test]
    fn sends_the_update_with_its_file_or_none() {
        assert_eq!(update_args(GameId::Wuwa, "7", Some(70)), vec![json!("wuwa"), json!("7"), json!(70)]);
        assert_eq!(update_args(GameId::Wuwa, "7", None), vec![json!("wuwa"), json!("7"), Value::Null]);
    }

    #[test]
    fn names_an_install_by_its_file_only_when_the_mod_has_more_than_one() {
        assert_eq!(install_label("Hat", 1, "hat.zip"), "Hat");
        assert_eq!(install_label("Hat", 2, "Red Hat.7z"), "Hat (Red Hat)");
        assert_eq!(install_label("Hat", 2, ".zip"), "Hat");
    }
}
