// ------------ Overlay Panel Tests ------------
// Which setting changes read the config again, the screenshot rows JPEG adds, and the icon each track wears.

use super::*;

#[test]
fn overlay_settings_and_the_launch_action_read_the_config_again() {
    assert!(reloads_on("overlayEnabled") && reloads_on("overlayRecFps") && reloads_on("launchAction"));
    assert!(!reloads_on("closeAction") && !reloads_on("language"));
    let mut stores = Stores::default();
    stores.settings.values.insert("language".into(), "en".into());
    stores.settings.values.insert("overlayShotFormat".into(), "png".into());
    let watched = watched_settings(&stores);
    assert!(watched.iter().all(|(key, _)| reloads_on(key)));
    assert!(watched.contains(&("overlayShotFormat".to_string(), "png".to_string())));
    assert!(watched.windows(2).all(|pair| pair[0] <= pair[1]));
}

#[test]
fn the_quality_row_shows_only_for_jpeg() {
    let mut stores = Stores::default();
    stores.settings.values.insert("overlayShotFormat".into(), "png".into());
    assert!(shot_rows(&stores).iter().all(|row| row.id != "overlayShotQuality"));
    stores.settings.values.insert("overlayShotFormat".into(), "jpeg".into());
    assert!(shot_rows(&stores).iter().any(|row| row.id == "overlayShotQuality"));
    assert!(!overlay_rows("settings.groups.recording").is_empty());
}

#[test]
fn each_track_wears_its_icon() {
    assert_eq!(track_icon("mic"), MIC);
    assert_eq!(track_icon("discord"), MESSAGE_CIRCLE);
    assert_eq!(track_icon("game"), GAMEPAD_2);
    assert_eq!(track_icon("desktop"), VOLUME_2);
    assert_eq!(track_icon("other"), VOLUME_2);
    assert_eq!(capture_frame(true, true).border.map(|line| line.color), Some(white(1.0)));
}
