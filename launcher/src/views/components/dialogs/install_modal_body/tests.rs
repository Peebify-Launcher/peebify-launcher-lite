// ------------ Install Dialog Tests ------------
// The folder rules, the path's depth, which preview errors are shown, and the packs sent when every one is chosen.
// Also the lines under the options, the details line's look, and a warm snapshot planting the dialog's final look.

use super::*;
use crate::views::lib::ipc_games::InstallPreviewPart;

#[test]
fn only_a_short_plain_sentence_is_shown_as_the_reason() {
    assert_eq!(preview_reason(Some("The server is busy.")), "The server is busy.");
    assert_eq!(preview_reason(Some("Try again later!")), "Try again later!");
    let fallback = t("install.details.unreachable");
    assert_eq!(preview_reason(None), fallback);
    assert_eq!(preview_reason(Some("No full stop")), fallback);
    assert_eq!(preview_reason(Some("HTTP 503 from the server.")), fallback);
    assert_eq!(preview_reason(Some("Request error.")), fallback);
    assert_eq!(preview_reason(Some("{\"code\":1}.")), fallback);
    assert_eq!(preview_reason(Some(&format!("{}.", "x".repeat(100)))), fallback);
}

#[test]
fn every_pack_chosen_sends_no_list() {
    let pack = |tag: &str, selected: bool| ContentPack { tag: tag.to_string(), selected, ..ContentPack::default() };
    assert_eq!(chosen_tags(&[pack("en", true), pack("ja", true)]), None);
    assert_eq!(chosen_tags(&[pack("en", true), pack("ja", false)]), Some(vec!["en".to_string()]));
    assert_eq!(chosen_tags(&[pack("en", false)]), Some(Vec::new()));
    let named = ContentPack { language: Some("English".to_string()), bytes: 2e9, ..pack("en", true) };
    assert_eq!(pack_meta(&named), format!("en \u{b7} {}", fmt_bytes(2e9)));
    assert_eq!(pack_meta(&pack("en", true)), fmt_bytes(0.0));
}

#[test]
fn the_lines_under_the_options_follow_the_state() {
    let failed = State { preview_failed: true, preview_error: Some("Busy.".to_string()), ..State::default() };
    assert_eq!(
        details_text(&failed),
        Some(tv("install.details.unavailable", &[("reason", Arg::Text("Busy.".into()))]))
    );
    assert_eq!(details_text(&State::default()), None);
    let preview = InstallPreview { install_bytes: Some(50.0), ..Default::default() };
    let short = State { preview: Some(preview), free: 10.0, total: 100.0, ..State::default() };
    assert!(short_text(&short).is_some() && !short.pending());
    assert_eq!(short_text(&State { free: 100.0, ..State::default() }), None);
    let deep = State { path: "C:\\Games\\Somewhere".to_string(), max_root_length: 8.0, ..State::default() };
    assert!(deep_text(GameId::Wuwa, &deep).is_some());
    assert_eq!(deep_text(GameId::Wuwa, &State::default()), None);
}

fn including(labels: &[&str]) -> InstallPreview {
    let part = |label: &&str| InstallPreviewPart { label: label.to_string(), ..InstallPreviewPart::default() };
    InstallPreview { install_bytes: Some(5e10), parts: labels.iter().map(part).collect(), ..Default::default() }
}

fn voices(selected: bool) -> Vec<ContentPack> {
    let pack = |tag: &str, language: &str| ContentPack {
        tag: tag.to_string(),
        language: Some(language.to_string()),
        bytes: 4e9,
        selected,
        ..ContentPack::default()
    };
    vec![pack("ko", "Korean"), pack("ja", "Japanese"), pack("en", "English"), pack("zh", "Chinese")]
}

#[test]
fn the_details_line_keeps_one_line_whatever_packs_are_picked() {
    let none = State { preview: Some(including(&["game files", "launcher runtime"])), ..State::default() };
    let every = ["game files", "Korean voice", "Japanese voice", "English voice", "Chinese voice", "launcher runtime"];
    let all = State { preview: Some(including(&every)), packs: Some(voices(true)), ..State::default() };
    let failed = State { preview_failed: true, preview_error: Some("Busy.".to_string()), ..State::default() };
    let looks = [&none, &all, &failed, &State::default()].map(details_look);
    assert!(matches!(&looks[1], DetailsLook::Line { text, failed: false } if text.contains("Chinese voice")));
    assert!(matches!(looks[2], DetailsLook::Line { failed: true, .. }));
    assert_eq!(looks[3], DetailsLook::Pending);
}

#[test]
fn a_warm_snapshot_plants_the_final_look_and_a_cold_one_waits_in_place() {
    let snap = InstallSnapshot {
        path: "D:\\Games\\Neverness to Everness".to_string(),
        max_root_length: 80.0,
        free: 2e11,
        total: 1e12,
        preview: Some(including(&["game files", "launcher runtime"])),
        packs: Some(voices(false)),
        ..InstallSnapshot::default()
    };
    let warm = State::seeded(Some(snap), true);
    assert!(!warm.loading && !warm.pending() && !warm.deep());
    assert!(matches!(packs_look(GameId::Nte, &warm), PacksLook::List(rows) if rows.len() == 4));
    assert!(matches!(details_look(&warm), DetailsLook::Line { failed: false, .. }));
    assert_eq!(side_props(GameId::Nte, &warm).pending, false);
    let cold = State::seeded(None, true);
    assert!(cold.loading && cold.pending());
    assert_eq!(details_look(&cold), DetailsLook::Pending);
    assert!(!State::seeded(None, false).loading);
}
