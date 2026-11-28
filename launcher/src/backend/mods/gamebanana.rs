// ------------ GameBanana Mods ------------
// Talks to the GameBanana API so the Mods page can browse, search, preview, download and update mods for a game.
// Search and feed results are cached for a few minutes, and anything marked NSFW is hidden unless the setting allows it.

use serde_json::{json, Value};

use crate::backend::system::host::App;
use crate::backend::system::http;

mod browse;
mod install;
pub(in crate::backend) use install::{any_in_flight, cancel_install, check_updates, update_mod};
pub(in crate::backend) use browse::{backfill_thumbnails, categories, feed, mod_profile};
pub(crate) use install::install;

const API: &str = "https://gamebanana.com/apiv11";

const CLEAN_AV_RESULT: &str = "clean";

const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

// Tells whether a GameBanana reply status is worth retrying: rate limits and server errors.
fn retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

// Tells whether a request error is GameBanana refusing the request as bad.
fn is_bad_request(error: &str) -> bool {
    error == "GameBanana returned HTTP 400"
}

// Fetches a GameBanana API address as JSON, retrying busy or failing servers a few times.
async fn get_json(url: &str) -> Result<Value, String> {
    http::with_retry(
        || async {
            let response = http::client()
                .get(url)
                .header("Accept", "application/json")
                .timeout(API_TIMEOUT)
                .send()
                .await
                .map_err(|e| format!("Request error: {e}"))?;
            let status = response.status().as_u16();
            if status != 200 {
                let error = format!("GameBanana returned HTTP {status}");
                return if retryable_status(status) {
                    Err(error)
                } else {
                    Ok(Err(error))
                };
            }
            let body = http::read_capped(response, url).await?;
            if body.iter().all(u8::is_ascii_whitespace) {
                return Err("GameBanana sent back an empty response".to_string());
            }
            serde_json::from_slice(&body)
                .map(Ok)
                .map_err(|e| format!("Invalid JSON from GameBanana: {e}"))
        },
        3,
        400,
        "GameBanana request",
    )
    .await?
}

// Tells whether the setting to show NSFW mods is on.
fn nsfw_allowed(app: &App) -> bool {
    app.backend()
        .config
        .get("behavior.showNsfwMods")
        == Value::Bool(true)
}

// Tells whether GameBanana marks a mod record with content ratings.
fn is_nsfw(record: &Value) -> bool {
    record
        .get("_bHasContentRatings")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

// Returns a record's preview media list in either of the layouts GameBanana uses.
fn preview_media(record: &Value) -> &[Value] {
    let Some(media) = record.get("_aPreviewMedia") else {
        return &[];
    };
    media
        .as_array()
        .or_else(|| media.get("_aImages").and_then(Value::as_array))
        .map(Vec::as_slice)
        .unwrap_or_default()
}

// Returns the address of a record's first preview picture at the largest listed size.
fn preview_url(record: &Value) -> Option<String> {
    let first = preview_media(record).first()?;
    let base = first.get("_sBaseUrl").and_then(Value::as_str)?;
    let file = ["_sFile530", "_sFile220", "_sFile100", "_sFile"]
        .iter()
        .find_map(|key| first.get(*key).and_then(Value::as_str))?;
    Some(format!("{}/{}", base.trim_end_matches('/'), file))
}

// Turns a GameBanana mod record into the fields the Mods page shows on a card.
fn flatten_record(record: &Value) -> Value {
    json!({
        "id": record.get("_idRow").and_then(Value::as_u64),
        "name": record.get("_sName").and_then(Value::as_str).unwrap_or(""),
        "profileUrl": record.get("_sProfileUrl").and_then(Value::as_str),
        "version": record.get("_sVersion").and_then(Value::as_str),
        "updatedAt": record.get("_tsDateUpdated").and_then(Value::as_u64),
        "likes": record.get("_nLikeCount").and_then(Value::as_u64).unwrap_or(0),
        "views": record.get("_nViewCount").and_then(Value::as_u64).unwrap_or(0),
        "category": record
            .get("_aSubCategory")
            .or_else(|| record.get("_aRootCategory"))
            .and_then(|c| c.get("_sName"))
            .and_then(Value::as_str),
        "submitter": record
            .get("_aSubmitter")
            .and_then(|s| s.get("_sName"))
            .and_then(Value::as_str),
        "thumbnailUrl": preview_url(record),
    })
}

// ------------ GameBanana Tests ------------
// Covers feed paging, in flight installs, update picking and download limits.
#[cfg(test)]
mod tests {
    use super::install::InFlight;

    #[test]
    fn in_flight_refuses_duplicate_until_released() {
        let first = InFlight::claim("test-a", 9_000_001, 7, None).expect("first claim");
        assert!(InFlight::claim("test-a", 9_000_001, 7, None).is_none());
        let other = InFlight::claim("test-a", 9_000_001, 8, None).expect("different file");
        drop(first);
        assert!(InFlight::claim("test-a", 9_000_001, 7, None).is_some());
        drop(other);
    }

    #[test]
    fn progress_is_finished_on_an_early_return_but_not_once_handed_on() {
        use super::install::ProgressGuard;
        use std::cell::Cell;

        let finished = Cell::new(0);
        let prepare = || -> Result<(), String> {
            let _progress = ProgressGuard::new(|| finished.set(finished.get() + 1));
            std::fs::create_dir_all("\0").map_err(|e| format!("Could not prepare a download: {e}"))?;
            Ok(())
        };
        assert!(prepare().is_err());
        assert_eq!(finished.get(), 1);

        ProgressGuard::new(|| finished.set(finished.get() + 1)).disarm();
        assert_eq!(finished.get(), 1);
    }

    #[test]
    fn cancel_stops_only_its_own_download() {
        use super::install::cancel_fetches;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let restore_flag = Arc::new(AtomicBool::new(false));
        let restore =
            InFlight::claim("test-b", 9_000_002, 1, Some(restore_flag.clone())).expect("restore");
        let first = InFlight::claim("test-b", 9_000_002, 2, None).expect("first");
        let second = InFlight::claim("test-b", 9_000_002, 3, None).expect("second");
        let elsewhere = InFlight::claim("test-c", 9_000_002, 4, None).expect("other game");

        assert_eq!(cancel_fetches("test-b", Some((9_000_002, 2))), 1);
        assert!(first.cancel.load(Ordering::SeqCst));
        assert!(!second.cancel.load(Ordering::SeqCst));

        let third = InFlight::claim("test-b", 9_000_002, 5, None).expect("third");
        assert!(!third.cancel.load(Ordering::SeqCst));
        assert!(first.cancel.load(Ordering::SeqCst));

        assert_eq!(cancel_fetches("test-b", None), 3);
        assert!(second.cancel.load(Ordering::SeqCst));
        assert!(!restore_flag.load(Ordering::SeqCst));
        assert!(!elsewhere.cancel.load(Ordering::SeqCst));

        restore_flag.store(true, Ordering::SeqCst);
        assert!(restore.cancel.load(Ordering::SeqCst));
        drop((restore, first, second, third, elsewhere));
    }

    #[test]
    fn downloads_stop_past_the_announced_size_or_the_hard_cap() {
        use super::install::{download_refusal, MAX_ARCHIVE_BYTES, OVERSIZED_DOWNLOAD, TOO_LARGE_DOWNLOAD};
        assert_eq!(download_refusal(0, 1_000), None);
        assert_eq!(download_refusal(1_000, 1_000), None);
        assert_eq!(download_refusal(1_001, 1_000), Some(OVERSIZED_DOWNLOAD));
        assert_eq!(download_refusal(0, 0), None);
        assert_eq!(download_refusal(MAX_ARCHIVE_BYTES, 0), None);
        assert_eq!(download_refusal(MAX_ARCHIVE_BYTES + 1, 0), Some(TOO_LARGE_DOWNLOAD));
        assert_eq!(download_refusal(0, MAX_ARCHIVE_BYTES + 1), Some(TOO_LARGE_DOWNLOAD));
    }

    #[test]
    fn archive_names_keep_their_extension_and_avoid_devices() {
        use super::install::archive_file_name;
        assert_eq!(archive_file_name("nul.zip"), "nul_.zip");
        assert_eq!(archive_file_name("Keqing Summer.7z"), "Keqing Summer.7z");
        assert_eq!(archive_file_name("a:b.rar"), "a_b.rar");
        assert_eq!(archive_file_name(""), "mod");
        assert_eq!(archive_file_name(".zip"), ".zip");
        assert!(!archive_file_name("../x.zip").contains(['/', '\\']));
    }

    #[test]
    fn descriptions_decode_entities_and_keep_paragraphs() {
        use super::browse::html_to_text;
        assert_eq!(
            html_to_text("<p>Don&#039;t &ldquo;touch&rdquo; &amp;lt;this&gt;&hellip;</p><p>Second&#x21;</p>"),
            "Don't \u{201C}touch\u{201D} &lt;this>\u{2026}\n\nSecond!"
        );
        assert_eq!(html_to_text("a<br>b<br><br><br>c"), "a\nb\n\nc");
        assert_eq!(html_to_text("<ul><li>one</li><li>two</li></ul>"), "one\ntwo");
        assert_eq!(html_to_text("R&D &unknown; & &#0; 5 &lt 6"), "R&D &unknown; & &#0; 5 &lt 6");
        assert_eq!(html_to_text("<script>x</script>&nbsp;hi&#160;there"), "hi there");
    }

    fn file(id: u64, name: &str, added: u64) -> serde_json::Value {
        serde_json::json!({
            "_idRow": id,
            "_sFile": name,
            "_tsDateAdded": added,
            "_sAvResult": "clean",
        })
    }

    fn target_id(listing: &serde_json::Value, installed: u64) -> Option<u64> {
        super::install::update_target(listing, installed)
            .and_then(|f| f.get("_idRow"))
            .and_then(serde_json::Value::as_u64)
    }

    #[test]
    fn file_family_ignores_versions_and_extension() {
        assert_eq!(super::install::file_family("Variant_A_v1.2.zip"), "variant a");
        assert_eq!(super::install::file_family("variant a V1.3.7z"), "variant a");
        assert_ne!(super::install::file_family("Variant_A.zip"), super::install::file_family("Variant_B.zip"));
    }

    #[test]
    fn sibling_variant_is_not_an_update() {
        let listing = serde_json::json!({
            "_aFiles": [file(1, "Variant A.zip", 100), file(2, "Variant B.zip", 105)],
        });
        assert_eq!(target_id(&listing, 1), None);
    }

    #[test]
    fn newer_upload_of_the_same_file_is_an_update() {
        let listing = serde_json::json!({
            "_aFiles": [
                file(1, "Variant A v1.zip", 100),
                file(2, "Variant B v1.zip", 105),
                file(3, "Variant A v2.zip", 200),
            ],
        });
        assert_eq!(target_id(&listing, 1), Some(3));
        assert_eq!(target_id(&listing, 3), None);
    }

    #[test]
    fn replaced_file_falls_back_to_newest_clean() {
        let listing = serde_json::json!({
            "_aFiles": [file(4, "Anything.zip", 300), file(5, "Other.zip", 250)],
        });
        assert_eq!(target_id(&listing, 1), Some(4));
    }

    fn working(clean: usize, total: Option<u64>, raw_seen: u64, exhausted: bool) -> super::browse::FeedWorkingSet {
        super::browse::FeedWorkingSet {
            clean: std::sync::Arc::new(vec![serde_json::Value::Null; clean]),
            raw_seen,
            next_page: 9,
            total,
            exhausted,
            started: std::time::Instant::now(),
        }
    }

    #[test]
    fn exhausted_feed_reports_only_reachable_pages() {
        let (pages, more) = super::browse::feed_paging(&working(340, Some(5000), 400, true), 22, 16);
        assert_eq!(pages, 22);
        assert!(!more);
        let (_, more) = super::browse::feed_paging(&working(340, Some(5000), 400, true), 21, 16);
        assert!(more);
    }

    #[test]
    fn open_feed_always_offers_a_next_page() {
        let (pages, more) = super::browse::feed_paging(&working(340, Some(5000), 400, false), 21, 16);
        assert!(more);
        assert!(pages > 21);
    }

    #[test]
    fn only_definitive_thumbnail_answers_are_recorded() {
        use super::browse::{sort_thumbnail_batch, thumbnail_answers};
        use std::collections::{HashMap, HashSet};

        let preview = serde_json::json!({
            "_idRow": 1,
            "_aPreviewMedia": { "_aImages": [{ "_sBaseUrl": "https://img/", "_sFile530": "a.jpg" }] },
        });
        let bare = serde_json::json!({ "_idRow": 2, "_aPreviewMedia": [] });
        let mut records = HashMap::new();
        let mut answered = HashSet::new();
        let mut refused = Vec::new();

        let found = HashMap::from([(1, preview), (2, bare)]);
        sort_thumbnail_batch(&[1, 2, 3], Ok(found), &mut records, &mut answered, &mut refused);
        let bad = || Err("GameBanana returned HTTP 400".to_string());
        sort_thumbnail_batch(&[4, 5], bad(), &mut records, &mut answered, &mut refused);
        sort_thumbnail_batch(&[4], bad(), &mut records, &mut answered, &mut refused);
        let down = Err("GameBanana returned HTTP 503".to_string());
        sort_thumbnail_batch(&[6], down, &mut records, &mut answered, &mut refused);
        assert_eq!(refused, vec![vec![4, 5]]);

        let missing = (1..=6).map(|id| (format!("m{id}"), id)).collect();
        let answers = thumbnail_answers(missing, &records, &answered);
        assert_eq!(
            answers,
            vec![
                ("m1".to_string(), Some("https://img/a.jpg".to_string())),
                ("m2".to_string(), None),
                ("m3".to_string(), None),
                ("m4".to_string(), None),
            ]
        );
    }
}
