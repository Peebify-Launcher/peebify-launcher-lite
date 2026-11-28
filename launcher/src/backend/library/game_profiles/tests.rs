// ------------ Game Profiles Tests ------------
// Every profile's install mode, shaders entry and launcher, the default install folders offered and adopted, and the
// games folder the installer spares.

use std::path::{Path, PathBuf};
use super::*;
use super::paths::fits_path_budget;

#[test]
fn every_profile_names_a_known_install_mode() {
    for id in GAME_IDS {
        assert_ne!(InstallMode::of(profile(id)), InstallMode::Unknown, "{id}");
    }
    assert_eq!(InstallMode::of(&json!({})), InstallMode::Default);
    assert_eq!(InstallMode::of(&json!({ "installMode": "hoyoplay" })), InstallMode::Unknown);
}

#[test]
fn every_shaders_entry_names_a_known_engine_and_one_source_for_its_graphics_api() {
    let mut games = 0;
    for id in GAME_IDS {
        let profile = profile(id);
        let Some(raw) = profile.get("shaders") else {
            continue;
        };
        games += 1;
        let shaders = shader_profile(profile).unwrap_or_else(|| panic!("{id}'s shaders entry doesn't parse"));
        assert!(matches!(shaders.engine, Engine::Unity | Engine::Unreal), "{id}");
        assert_eq!(raw.get("api").is_some(), shaders.api.is_some(), "{id}'s shaders api is text");
        assert_eq!(raw.get("log").is_some(), shaders.log.is_some(), "{id}'s shaders log is a file name");
        assert!(
            !(shaders.api.is_some() && profile.get("graphicsApiArgs").is_some()),
            "{id} sets both shaders.api and graphicsApiArgs, so shaders.api is never read"
        );
        assert!(
            shaders.api.is_some_and(|api| matches!(api, "dx11" | "dx12" | "vulkan"))
                || profile.get("graphicsApiArgs").is_some(),
            "{id} names no graphics API, so it would be taken for DirectX 11"
        );
        assert_eq!(
            raw.get("cacheBytesPerItem").is_some(),
            shaders.cache_bytes_per_item.is_some(),
            "{id}'s cacheBytesPerItem is a whole number of bytes"
        );
    }
    assert_eq!(shader_game_ids().count(), games);
    let wuwa = shader_profile(profile("wuwa")).and_then(|shaders| shaders.cache_bytes_per_item);
    assert!(wuwa.is_some_and(|bytes| (40_000..50_000).contains(&bytes)), "WuWa's raster pipelines measured on NVIDIA");
    assert!(shader_profile(&json!({ "shaders": { "engine": "godot" } })).is_none());
    assert!(shader_profile(&json!({ "shaders": {} })).is_none());
    assert!(shader_profile(&json!({})).is_none());
}

#[test]
fn only_the_nte_launcher_is_driven_out_of_sight() {
    let nte = profile("nte");
    let driven = front_end(nte, std::path::Path::new(r"D:\Games\NTE\NTEGlobal\ntegloBALgame.EXE"))
        .expect("NTE's launcher is driven");
    assert_eq!(driven.ready_log.last().map(String::as_str), Some("NTEGlobalGame.log"));
    assert!(!driven.ready_line.is_empty() && !driven.button.is_empty());
    assert!(front_end(
        nte,
        std::path::Path::new(r"D:\Games\NTE\Client\WindowsNoEditor\HT\Binaries\Win64\HTGame.exe")
    )
    .is_none());
    assert!(front_end(profile("wuwa"), std::path::Path::new(r"D:\Games\NTEGlobalGame.exe")).is_none());
}

fn dir_for<'a>(dirs: &'a [(&'static str, PathBuf)], kind: &str) -> Option<&'a std::path::Path> {
    dirs.iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, dir)| dir.as_path())
}

#[test]
fn a_game_folder_is_offered_next_to_the_launcher_and_under_the_profile() {
    let dirs = default_install_dirs(profile("wuwa"));

    assert_eq!(dirs.len(), 3, "tests do not run from a protected root");
    assert!(dir_for(&dirs, "launcher")
        .expect("a launcher folder")
        .ends_with(Path::new("games").join("Wuthering Waves")));
    assert!(dir_for(&dirs, "user-home")
        .expect("a profile folder")
        .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
    assert!(dir_for(&dirs, "system-drive")
        .expect("a drive-root folder")
        .ends_with(Path::new("Peebify Games").join("Wuthering Waves")));
}

#[test]
fn a_name_windows_cannot_use_is_stripped_the_same_way_on_both_sides() {
    let dirs = default_install_dirs(profile("gf2"));

    let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
    assert!(
        launcher.ends_with(Path::new("games").join("Girls' Frontline 2 Exilium")),
        "unexpected folder: {}",
        launcher.display()
    );
}

#[test]
fn a_game_that_needs_room_is_not_offered_the_deepest_folder_first() {
    let profile = profile("re1999");
    let dirs = default_install_dirs(profile);

    let launcher = dir_for(&dirs, "launcher").expect("a launcher folder");
    if !fits_path_budget(launcher, profile) {
        assert_ne!(
            dirs[0].0,
            "launcher",
            "offered a folder the game cannot write from: {}",
            launcher.display()
        );
    }
    assert!(
        fits_path_budget(dirs[0].1.as_path(), profile),
        "the first choice has no room for the game's own paths: {}",
        dirs[0].1.display()
    );
    assert!(
        dirs.iter().any(|(kind, _)| *kind == "launcher"),
        "detection can no longer find installs next to the launcher"
    );
}

#[test]
fn nothing_is_adopted_from_a_folder_that_holds_no_game() {
    let empty = std::env::temp_dir().join(format!(
        "peebify-detect-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&empty).unwrap();

    let validation = validate_game_path_for_profile(
        &empty.to_string_lossy(),
        profile("wuwa"),
    );

    let _ = std::fs::remove_dir_all(&empty);
    assert!(!validation.is_valid);
}

#[test]
fn only_a_fresh_install_that_never_finished_blocks_adoption() {
    let tmp = crate::backend::system::fs_util::TempDir::new("marker");
    let dir = tmp.path().to_path_buf();
    let nested = dir.join("Game");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(!is_unfinished_fresh_install(&dir, &nested));

    std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": false}"#).unwrap();
    assert!(!is_unfinished_fresh_install(&dir, &nested));

    std::fs::write(dir.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
    assert!(is_unfinished_fresh_install(&dir, &nested));

    std::fs::remove_file(dir.join(".peebify-install")).unwrap();
    std::fs::write(nested.join(".peebify-install"), r#"{"ownedDir": true}"#).unwrap();
    assert!(is_unfinished_fresh_install(&dir, &nested));

}

#[test]
fn the_games_folder_matches_the_one_the_installer_spares() {
    let installer = include_str!("../../../../../installer/src/consts.rs");
    let declared = format!("pub const GAMES_DIR_NAME: &str = \"{GAMES_DIR_NAME}\";");
    assert!(installer.contains(&declared));
}
