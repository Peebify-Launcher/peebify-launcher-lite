// ------------ Capture Viewer Tests ------------
// The neighbours and the capture shown after a delete, the ones warmed ahead, the picture's fitted size and box, the
// frame a poster gives it, the line under the game's name and the filmstrip's window.

use super::filmstrip::{fits, window};
use super::*;

fn item(path: &str) -> MediaItem {
    MediaItem {
        path: path.to_string(),
        kind: MediaKind::Screenshot,
        game_id: Some("wuwa".to_string()),
        name: path.to_string(),
        size_bytes: 0.0,
        taken_at: 0.0,
        thumb_path: None,
        favourite: false,
        duration_ms: None,
    }
}

#[test]
fn neighbours_wrap_and_a_delete_shows_the_next_or_the_one_before() {
    let items: Vec<MediaItem> = ["a", "b", "c"].iter().map(|path| item(path)).collect();
    let first = place_of(&items, "a").unwrap();
    assert_eq!((first.index, first.prev.as_str(), first.next.as_str()), (0, "c", "b"));
    assert_eq!(first.after_delete.as_deref(), Some("b"));
    let last = place_of(&items, "c").unwrap();
    assert_eq!((last.next.as_str(), last.after_delete.as_deref()), ("a", Some("b")));
    let gone = place_of(&items, "zzz").unwrap();
    assert_eq!(gone.index, 0);
    let alone = place_of(&items[..1], "a").unwrap();
    assert_eq!((alone.prev.as_str(), alone.next.as_str(), alone.after_delete), ("a", "a", None));
    assert!(place_of(&[], "a").is_none());
}

#[test]
fn the_picture_shrinks_into_its_room_but_never_grows() {
    assert_eq!(fit((1920, 1080), (960.0, 1000.0)), (960.0, 540.0));
    assert_eq!(fit((1080, 1920), (960.0, 960.0)), (540.0, 960.0));
    assert_eq!(fit((640, 360), (960.0, 960.0)), (640.0, 360.0));
    assert_eq!(fit((640, 360), (0.0, 0.0)), (0.0, 0.0));
    assert_eq!(fit((0, 0), (10.0, 10.0)), (1.0, 1.0));
}

#[test]
fn the_line_leaves_out_what_is_unknown_and_gives_clips_their_length() {
    assert_eq!(details("Today 21:04", None, None, 0.0), "Today 21:04");
    let shot = details("Today 21:04", Some((2560, 1440)), None, 4_100_000.0);
    assert_eq!(shot, format!("Today 21:04 · 2560 × 1440 · {}", fmt_bytes(4_100_000.0)));
    let clip = details("Today 19:40", Some((1920, 1080)), Some(42_000.0), 0.0);
    assert_eq!(clip, "Today 19:40 · 1920 × 1080 · 0:42");
}

#[test]
fn the_filmstrip_holds_what_fits_with_the_shown_one_in_the_middle_where_it_can_be() {
    assert_eq!((fits(0.0), fits(300.0), fits(1280.0)), (1, 2, 9));
    assert_eq!(window(248, 0, 9), 0..9);
    assert_eq!(window(248, 20, 9), 16..25);
    assert_eq!(window(248, 247, 9), 239..248);
    assert_eq!(window(3, 1, 9), 0..3);
    assert_eq!(window(10, 5, 4), 3..7);
}

#[test]
fn the_neighbours_ahead_are_warmed_first_then_the_one_behind() {
    assert_eq!(warm_order(10, 4, true), [5, 3, 6]);
    assert_eq!(warm_order(10, 4, false), [3, 5, 2]);
    assert_eq!(warm_order(10, 0, false), [9, 1, 8]);
    assert_eq!(warm_order(10, 9, true), [0, 8, 1]);
    assert_eq!(warm_order(3, 0, true), [1, 2]);
    assert_eq!(warm_order(2, 1, true), [0]);
    assert!(warm_order(1, 0, true).is_empty() && warm_order(0, 0, true).is_empty());
}

#[test]
fn a_poster_shapes_the_frame_until_the_picture_is_known_and_the_box_is_the_rooms() {
    let room = (960.0, 960.0);
    assert_eq!(frame_size(None, Some((320, 180)), room), (960.0, 540.0));
    assert_eq!(frame_size(Some((640, 360)), Some((320, 180)), room), (640.0, 360.0));
    assert_eq!(frame_size(None, None, room), room);
    assert_eq!(picture_box(Some((640, 360)), room), (640.0, 360.0));
    assert_eq!(picture_box(Some((1920, 1080)), room), room);
    assert_eq!(picture_box(None, room), room);
}
