// ------------ Overlay Settings Tests ------------
// The helper's lines for each state with the keys it names, each shortcut button's name and its looks, and when a
// row offers its default back.

use super::*;

fn status(state: &str, unregistered: &[&str], invalid: &[&str], error: Option<&str>) -> OverlayStatus {
    OverlayStatus {
        state: Some(state.to_string()),
        unregistered: unregistered.iter().map(|key| key.to_string()).collect(),
        invalid: invalid.iter().map(|key| key.to_string()).collect(),
        error: error.map(str::to_string),
        ..OverlayStatus::default()
    }
}

#[test]
fn the_helper_box_says_its_state_and_the_keys_it_could_not_take() {
    assert_eq!(helper_lines(None), (Vec::new(), None));
    assert_eq!(helper_lines(Some(&status("running", &[], &[], Some("")))), (Vec::new(), None));
    let (lines, _) = helper_lines(Some(&status("failed", &[], &[], None)));
    assert_eq!(lines, vec![t("overlay.settings.helperFailed")]);
    let unknown = OverlayStatus { state: None, ..OverlayStatus::default() };
    assert_eq!(helper_lines(Some(&unknown)).0, vec![t("overlay.settings.helperIdle")]);
    let (lines, error) = helper_lines(Some(&status("running", &["Alt+P", "Alt+S"], &["Alt+Nope"], Some("Lost."))));
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("Alt + P, Alt + S") && lines[0].contains("holds them"));
    assert!(lines[1].contains("Alt + Nope") && lines[1].contains("as a shortcut"));
    assert_eq!(error.as_deref(), Some("Lost."));
}

#[test]
fn a_shortcut_button_names_its_shortcut_and_what_pressing_does() {
    assert_eq!(shortcut_name("Screenshot", "Alt+S", false), "Screenshot: Alt + S. Press to change");
    assert_eq!(shortcut_name("Screenshot", "", false), "Screenshot: not set. Press to change");
    assert!(shortcut_name("Screenshot", "Alt+S", true).starts_with("Screenshot: press the new shortcut"));
    let (rest, hover, ink) = shortcut_frame(true, true);
    assert_eq!((rest.shadows, hover.fill, ink), (vec![RING], plate(white(0.16), None, 6.0).fill, white(1.0)));
    let (rest, _, ink) = shortcut_frame(false, true);
    assert_eq!((rest.fill, ink), (plate(tinted(RED, 0.15), None, 6.0).fill, DANGER_SOFT));
    let (rest, hover, ink) = shortcut_frame(false, false);
    assert_eq!(
        (rest.fill, hover.fill, ink.a),
        (plate(white(0.08), None, 6.0).fill, plate(white(0.14), None, 6.0).fill, 0.75)
    );
}

#[test]
fn a_row_offers_its_default_back_only_when_it_differs() {
    assert_eq!(fallback("Alt+P", Some("Alt+P"), false), None);
    assert_eq!(fallback("Alt+O", Some("Alt+P"), false).as_deref(), Some("Alt+P"));
    assert_eq!(fallback("F10", Some(""), true), None);
    assert_eq!(fallback("", Some("F10"), true).as_deref(), Some("F10"));
    assert_eq!(fallback("F9", None, true), None);
    let mut stores = Stores::default();
    stores.settings.values.insert("overlayShotFormat".into(), "png".into());
    stores.settings.values.insert("language".into(), "en".into());
    let kept = watched(&stores);
    assert!(kept.contains(&("overlayShotFormat".to_string(), "png".to_string())));
    assert!(kept.iter().all(|(key, _)| key.starts_with("overlay")) && kept.windows(2).all(|pair| pair[0] <= pair[1]));
}
