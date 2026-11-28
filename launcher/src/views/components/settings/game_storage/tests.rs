// ------------ Game Storage Tests ------------
// The totals and bar widths with and without the drive's size, the description lines, the unrecognised files row and
// which games a preload measures.

use super::*;
use crate::views::lib::ipc_games::{MediaStorage, ModsStorage, ShadersStorage};

fn storage() -> Storage {
    Storage {
        game_path: "D:/Games/Wuthering Waves".into(),
        game_bytes: 60.0,
        mods: Some(ModsStorage { bytes: 10.0, installed: 3.0, enabled: 2.0 }),
        shaders: Some(ShadersStorage { bytes: 5.0, cache_bytes: 5.0, windows_bytes: 0.0 }),
        media: MediaStorage { bytes: 20.0, screenshots: 2.0, clips: 0.0 },
        drive: "D:".into(),
        free: Some(300.0),
        total: Some(500.0),
        unknown_files: None,
        unknown_bytes: None,
    }
}

#[test]
fn shows_unrecognised_files_only_when_some_were_counted() {
    assert_eq!(unknown_files(None), None);
    assert_eq!(unknown_files(Some(&storage())), None);
    let none = Storage { unknown_files: Some(0.0), unknown_bytes: Some(0.0), ..storage() };
    assert_eq!(unknown_files(Some(&none)), None);
    let some = Storage { unknown_files: Some(12.0), unknown_bytes: Some(2048.0), ..storage() };
    assert_eq!(unknown_files(Some(&some)), Some((12.0, 2048.0)));
    let look = unknown_look((12.0, 2048.0));
    assert_eq!(look.title, t("settings.storage.unknown"));
    assert_eq!(look.size, Some(format!("12 files · {}", fmt_bytes(2048.0))));
    assert_eq!(unknown_look((1.0, 10.0)).size, Some(format!("1 file · {}", fmt_bytes(10.0))));
    assert_eq!(look.button, open_label());
}

#[test]
fn the_bar_spans_the_drive_when_its_size_is_known() {
    let totals = Totals::of(Some(&storage()));
    assert_eq!((totals.total, totals.shaders, totals.used), (100.0, 10.0, 200.0));
    assert!(totals.disk_known);
    assert_eq!(totals.used_width, 40.0);
    assert_eq!(totals.share(Part::Game), 30.0);
    let alone = Storage { free: None, ..storage() };
    let totals = Totals::of(Some(&alone));
    assert!(!totals.disk_known);
    assert_eq!((totals.used, totals.used_width, totals.share(Part::Media)), (100.0, 100.0, 20.0));
    assert_eq!(Totals::of(None), Totals::default());
    let empty = Storage {
        game_bytes: 0.0,
        mods: None,
        shaders: None,
        media: MediaStorage::default(),
        free: None,
        ..storage()
    };
    assert_eq!(Totals::of(Some(&empty)).used_width, 0.0);
}

#[test]
fn the_lines_say_what_each_part_holds() {
    let full = storage();
    assert_eq!(media_text(None), " ");
    assert_eq!(media_text(Some(&full)), tv("settings.storage.screenshots", &[("count", Arg::Number(2.0))]));
    let none = Storage { media: MediaStorage::default(), ..storage() };
    assert_eq!(media_text(Some(&none)), t("settings.storage.noMedia"));
    let both = Storage { media: MediaStorage { bytes: 1.0, screenshots: 1.0, clips: 4.0 }, ..storage() };
    assert!(media_text(Some(&both)).contains(" · "));
    assert_eq!(
        mods_text(Some(&full), "Wuthering Waves"),
        tv("settings.storage.modCount", &[("count", Arg::Number(3.0))])
    );
    let unsupported = Storage { mods: None, ..storage() };
    assert!(mods_text(Some(&unsupported), "Wuthering Waves").contains("Wuthering Waves"));
    let totals = Totals::of(Some(&full));
    assert!(shaders_text(Some(&full), &totals).contains(&fmt_bytes(5.0)));
    let cold = Storage { shaders: Some(ShadersStorage::default()), ..storage() };
    assert_eq!(shaders_text(Some(&cold), &Totals::of(Some(&cold))), t("settings.storage.noShaders"));
    let none = Storage { shaders: None, ..storage() };
    assert_eq!(shaders_text(Some(&none), &totals), " ");
    assert!(breakdown(&Totals::of(Some(&storage())), 300.0).contains(&fmt_bytes(300.0)));
    let unknown = Totals::of(Some(&Storage { total: None, ..storage() }));
    assert!(breakdown(&unknown, 300.0).contains('?'));
}

#[test]
fn a_preload_measures_only_installed_games_without_a_job_or_an_answer() {
    assert!(needs_scan(false, false, true));
    assert!(!needs_scan(true, false, true));
    assert!(!needs_scan(false, true, true));
    assert!(!needs_scan(false, false, false));
    assert!(GameStorage::reads().meets(Changed::QUEUE) && GameStorage::reads().meets(Changed::SESSION));
    assert!(GameStorage::reads().meets(Changed::LANGUAGE));
}
