// ------------ Path Budget Tests ------------
// The Windows path length budget against the path a game failed on, trailing separators and characters outside
// the BMP, and finding a game below or above the picked folder.

use std::path::Path;
use super::*;
use super::lookups::max_path_tail;
use super::paths::{fits_path_budget, is_volume_root, WHOLE_DRIVE, WINDOWS_MAX_PATH};

const RE1999_WORST_TAIL: &str = concat!(
    r"reverse1999_Data\StreamingAssets\PersistentRoot\_tmp1\60001\Windows\",
    r"b506cfbcc5e4cd49f865962da80b7300\",
    "hotupdate_847690_49bb686f5d6b59c49f47158e0c30c633_",
    "7256a44a1d7e5767113affb11ad09e8d.zip",
);

#[test]
fn the_budget_covers_the_path_the_game_actually_failed_on() {
    let profile = profile("re1999");
    let needed = RE1999_WORST_TAIL.len() + 1;
    assert!(
        needed <= max_path_tail(profile),
        "{} needs {needed} characters below its folder, but the budget is {}",
        display_name(profile),
        max_path_tail(profile),
    );
}

#[test]
fn the_folder_that_broke_the_game_is_refused() {
    let profile = profile("re1999");
    let too_deep = Path::new(
        r"C:\Users\Alice\AppData\Local\Programs\Peebify Launcher\games\Reverse 1999",
    );

    assert!(!fits_path_budget(too_deep, profile));
    let message = path_budget_error(too_deep, profile).expect("a reason");
    assert!(message.contains("Reverse: 1999"), "unhelpful: {message}");

    let full = too_deep.join(RE1999_WORST_TAIL);
    assert!(full.to_string_lossy().chars().count() > WINDOWS_MAX_PATH);
}

#[test]
fn a_short_folder_is_accepted_and_has_no_complaint() {
    let profile = profile("re1999");
    let fine = Path::new(r"C:\Users\Alice\Peebify Games\Reverse 1999");

    assert!(fits_path_budget(fine, profile));
    assert!(path_budget_error(fine, profile).is_none());
    assert!(
        fine.join(RE1999_WORST_TAIL)
            .to_string_lossy()
            .chars()
            .count()
            <= WINDOWS_MAX_PATH
    );
}

#[test]
fn a_trailing_separator_does_not_change_the_verdict() {
    let profile = profile("re1999");
    let limit = max_install_root_len(profile);
    let exact = "a".repeat(limit);

    assert!(fits_path_budget(Path::new(&exact), profile));
    assert!(fits_path_budget(Path::new(&format!("{exact}\\")), profile));
    assert!(!fits_path_budget(Path::new(&format!("{exact}a")), profile));
}

#[test]
fn characters_outside_the_bmp_count_as_two_path_units() {
    let profile = profile("re1999");
    let limit = max_install_root_len(profile);
    let ascii = "a".repeat(limit - 1);
    let with_emoji = format!("{ascii}\u{1F600}");

    assert_eq!(root_len(Path::new(&with_emoji)), limit + 1);
    assert!(!fits_path_budget(Path::new(&with_emoji), profile));
    assert!(path_budget_error(Path::new(&with_emoji), profile).is_some());
    assert!(fits_path_budget(Path::new(&format!("{ascii}\u{e9}")), profile));
}

#[cfg(windows)]
#[test]
fn a_drive_root_is_not_searched_below() {
    assert!(is_volume_root(Path::new(r"C:\")));
    assert!(is_volume_root(Path::new(r"D:\")));
    assert!(is_volume_root(Path::new(r"\\server\share\")));
    assert!(!is_volume_root(Path::new(r"C:\Games")));
    assert!(!is_volume_root(Path::new(r"D:\Games\Wuthering Waves")));

    assert_eq!(find_game_install_root(Path::new(r"C:\"), "no-such-game.exe", 4), None);
    let validation =
        validate_game_path_for_profile(r"C:\", profile("re1999"));
    assert!(!validation.is_valid);
    assert_eq!(validation.error.as_deref(), Some(WHOLE_DRIVE));
}

#[test]
fn a_game_below_the_picked_folder_is_still_found() {
    let root = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
    let game = root.join("Games").join("Game");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("game.exe"), b"x").unwrap();

    let found = find_game_install_root(&root, "game.exe", 4);
    let direct = find_game_install_root(&game, "game.exe", 4);
    let too_shallow = find_game_install_root(&root, "game.exe", 1);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(found, Some(game.clone()));
    assert_eq!(direct, Some(game));
    assert_eq!(too_shallow, None);
}
