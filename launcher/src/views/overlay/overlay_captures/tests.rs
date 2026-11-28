// ------------ Overlay Captures Tests ------------
// The comma lists, the record row's words and the elapsed clock, each as the web worked them out.

use super::*;

fn owned(list: &[&str]) -> Vec<String> {
    list.iter().map(|item| item.to_string()).collect()
}

#[test]
fn comma_lists_drop_blanks_and_spaces() {
    assert_eq!(csv(" desktop, mic ,,game "), owned(&["desktop", "mic", "game"]));
    assert!(csv("").is_empty() && csv(" , ").is_empty());
    let mut stores = Stores::default();
    assert_eq!(selected_tracks(&stores), owned(&["desktop", "mic"]));
    stores.settings.values.insert("overlayAudioTracks".into(), "game".into());
    assert_eq!(selected_tracks(&stores), owned(&["game"]));
}

#[test]
fn the_record_row_says_where_the_recording_stands() {
    assert_eq!(record_words(Some(Pending::Starting), true, "1:00"), t("overlay.captures.starting"));
    assert_eq!(record_words(Some(Pending::Stopping), true, "1:00"), t("overlay.captures.saving"));
    assert_eq!(record_words(None, false, "1:00"), t("overlay.captures.startRecording"));
    assert_eq!(record_words(None, true, "1:05"), "Stop recording · 1:05");
    assert_eq!(
        [elapsed(0.0, 9_000.0), elapsed(1_000.0, 66_400.0), elapsed(5_000.0, 1_000.0)],
        ["0:00", "1:05", "0:00"]
    );
}
