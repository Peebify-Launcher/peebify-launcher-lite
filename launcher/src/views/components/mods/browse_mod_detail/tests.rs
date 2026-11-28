// ------------ Mod Detail Tests ------------
// The page built from the list's card, the byline, when the stats show, a file's meta line, the older copy and
// other file rules, each file's button and the files section for each answer.

use crate::views::lib::gamebanana::GameBananaMod;
use super::*;
use super::file_rows::{button_props, FilesKind};

fn file(id: i64, family: Option<&str>, added: Option<f64>) -> GameBananaFile {
    GameBananaFile {
        id,
        file_name: format!("f{id}.zip"),
        family: family.map(str::to_string),
        date_added: added,
        installable: true,
        ..GameBananaFile::default()
    }
}

fn copy(file_id: i64) -> InstalledCopy {
    InstalledCopy { mod_id: format!("m{file_id}"), file_id: Some(file_id) }
}

#[test]
fn the_page_starts_from_the_card_and_its_thumbnail() {
    let from = GameBananaMod {
        id: 7,
        name: "Hat".to_string(),
        likes: 3.0,
        submitter: Some("Ana".to_string()),
        ..GameBananaMod::default()
    };
    let seed =
        Seed { id: 7, name: "Hat".to_string(), thumbnail: Some("https://t/1.jpg".to_string()), from: Some(from) };
    let profile = seeded_profile(seed);
    assert_eq!((profile.id, profile.likes, profile.submitter.as_deref()), (7, 3.0, Some("Ana")));
    assert_eq!(profile.images.len(), 1);
    assert_eq!((profile.images[0].url.as_str(), profile.images[0].hero_url.as_ref()), ("https://t/1.jpg", None));
    let bare = seeded_profile(Seed { id: 8, name: "Cap".to_string(), thumbnail: None, from: None });
    assert!(bare.images.is_empty() && bare.files.is_empty() && bare.files_error.is_none());
    assert!(DetailState::seeded(Seed { id: 8, name: String::new(), thumbnail: None, from: None }).loading);
}

#[test]
fn the_byline_joins_what_is_known_and_the_stats_wait_for_an_answer() {
    let mut profile = GameBananaProfile {
        submitter: Some("Ana".to_string()),
        category: Some("Skins".to_string()),
        version: Some("1.2".to_string()),
        ..GameBananaProfile::default()
    };
    assert_eq!(subline(&profile, 0.0), "Ana · Skins · v1.2");
    profile.category = None;
    profile.version = Some(String::new());
    assert_eq!(subline(&profile, 0.0), "Ana");
    assert!(!stats_known(&profile, true));
    assert!(stats_known(&profile, false));
    profile.files_error = Some("No answer".to_string());
    assert!(!stats_known(&profile, false));
    profile.views = 2.0;
    assert!(stats_known(&profile, true));
}

#[test]
fn a_files_line_shows_its_version_and_skips_an_unknown_size() {
    let mut shown = file(1, None, None);
    assert_eq!(file_meta(&shown), "");
    shown.version = Some("2".to_string());
    assert_eq!(file_meta(&shown), "v2");
}

#[test]
fn an_older_copy_is_an_earlier_file_of_the_same_family() {
    let files =
        vec![file(1, Some("main"), Some(10.0)), file(2, Some("main"), Some(20.0)), file(3, Some("alt"), Some(5.0))];
    let copies = vec![copy(1)];
    assert_eq!(older_copy(&files, &copies, &files[1]), Some(copies[0].clone()));
    assert_eq!(older_copy(&files, &copies, &files[0]), None);
    assert_eq!(older_copy(&files, &copies, &files[2]), None);
    assert_eq!(older_copy(&files, &[copy(2)], &files[0]), None);
    assert_eq!(older_copy(&files, &copies, &file(4, None, Some(30.0))), None);
    assert!(!other_file_installed(&files, &copies));
    assert!(other_file_installed(&files, &[copy(9)]));
    assert!(!other_file_installed(&files, &[InstalledCopy { mod_id: "m".to_string(), file_id: None }]));
}

#[test]
fn each_file_gets_the_button_its_install_state_asks_for() {
    let base = Situation {
        installed: false,
        mine: false,
        started: false,
        cancelling: false,
        update: false,
        installable: true,
        busy: false,
    };
    assert_eq!(control_for(&base), ControlKind::Install { update: false, disabled: false });
    assert_eq!(control_for(&Situation { installed: true, mine: true, ..base }), ControlKind::Installed);
    let mine = Situation { mine: true, busy: true, ..base };
    assert_eq!(control_for(&mine), ControlKind::Cancel { cancelling: false });
    assert_eq!(control_for(&Situation { started: true, ..mine }), ControlKind::Installing);
    let flagged = Situation { installable: false, update: true, ..base };
    assert_eq!(control_for(&flagged), ControlKind::Install { update: true, disabled: true });
    assert_eq!(control_for(&Situation { busy: true, ..base }), ControlKind::Install { update: false, disabled: true });
    let cancel = button_props(&ControlKind::Cancel { cancelling: true }).map(|props| (props.label, props.disabled));
    assert_eq!(cancel, Some((t("common.cancelling"), true)));
    assert_eq!(button_props(&ControlKind::Installed), None);
}

#[test]
fn the_files_section_follows_the_answer() {
    let mut profile = GameBananaProfile::default();
    assert_eq!(files_kind(&profile, true), FilesKind::Waiting);
    assert_eq!(files_kind(&profile, false), FilesKind::Empty);
    profile.files_error = Some("No answer".to_string());
    assert_eq!(files_kind(&profile, false), FilesKind::Failed);
    profile.files.push(file(1, None, None));
    assert_eq!(files_kind(&profile, true), FilesKind::List);
}
