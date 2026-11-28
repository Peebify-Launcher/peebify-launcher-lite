// ------------ Overlay Capture Library Tests ------------
// This session's captures of the game against all of them, the page that holds the viewed capture and the capture
// shown after a delete.

use super::*;
use crate::views::lib::ipc_overlay::MediaKind;

fn item(path: &str, game: Option<&str>, taken_at: f64) -> MediaItem {
    let (path, name, game_id) = (path.to_string(), path.to_string(), game.map(str::to_string));
    let (kind, favourite, duration_ms) = (MediaKind::Screenshot, false, None);
    MediaItem { path, kind, game_id, name, size_bytes: 1000.0, taken_at, thumb_path: None, favourite, duration_ms }
}

fn paths(items: &[MediaItem]) -> Vec<&str> {
    items.iter().map(|item| item.path.as_str()).collect()
}

#[test]
fn this_session_is_the_games_captures_since_it_started_and_all_is_everything() {
    let library = vec![
        item("new.png", Some("wuwa"), 5_000.0),
        item("other.png", Some("zzz"), 4_000.0),
        item("start.png", Some("wuwa"), 1_000.0),
        item("old.png", Some("wuwa"), 999.0),
        item("loose.png", None, 6_000.0),
    ];
    assert_eq!(paths(&in_scope(&library, Scope::Session, GameId::Wuwa, Some(1_000.0))), ["new.png", "start.png"]);
    assert_eq!(paths(&in_scope(&library, Scope::Session, GameId::Wuwa, None)), ["new.png", "start.png", "old.png"]);
    assert_eq!(in_scope(&library, Scope::All, GameId::Wuwa, Some(1_000.0)), library);
    assert!(in_scope(&library, Scope::Session, GameId::Genshin, None).is_empty());
    assert_eq!(SCOPES.map(|(scope, value, _)| (scope, value)), [(Scope::Session, "session"), (Scope::All, "all")]);
}

#[test]
fn viewing_past_the_page_shows_enough_pages_to_hold_it() {
    let many: Vec<MediaItem> = (0..200).map(|at| item(&format!("{at}.png"), None, 0.0)).collect();
    assert_eq!(limit_for(&many, "10.png", PAGE), PAGE);
    assert_eq!(limit_for(&many, "60.png", PAGE), 120);
    assert_eq!(limit_for(&many, "119.png", PAGE), 120);
    assert_eq!(limit_for(&many, "120.png", PAGE), 180);
    assert_eq!(limit_for(&many, "gone.png", PAGE), PAGE);
    assert_eq!(limit_for(&many, "5.png", 180), 180);
}

#[test]
fn a_delete_shows_the_next_capture_then_the_one_before_then_any_other() {
    let order = vec![item("a", None, 0.0), item("b", None, 0.0), item("c", None, 0.0)];
    assert_eq!(after_delete(&order, "a").as_deref(), Some("b"));
    assert_eq!(after_delete(&order, "c").as_deref(), Some("b"));
    assert_eq!(after_delete(&order, "gone").as_deref(), Some("a"));
    assert_eq!(after_delete(&order[..1], "a"), None);
    assert_eq!(after_delete(&[], "a"), None);
}
