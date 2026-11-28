// ------------ Config Tests ------------
// Covers loading, recovery from damaged or held files, saving and backups, the data wipe, game paths kept through a
// missing drive or an unfinished move, and the window's game table.
use super::*;
use super::defaults::graphics_api_default;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "peebify-config-test-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_device_id_only_config_still_shows_the_picker() {
    let dir = scratch("device-only");
    std::fs::write(dir.join(CONFIG_FILE), r#"{"deviceId":"abcd1234"}"#).unwrap();
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.setupComplete"), json!(false));
    assert_eq!(cfg.get("library.visible"), json!([]));
    assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_corrupt_config_is_restored_from_the_last_good_copy() {
    let dir = scratch("restore");
    let good = r#"{"deviceId":"abcd1234","library":{"visible":["wuwa"],"setupComplete":true}}"#;
    std::fs::write(dir.join(CONFIG_FILE), good).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    assert!(dir.join(format!("{CONFIG_FILE}.bak")).exists());

    std::fs::write(dir.join(CONFIG_FILE), vec![0u8; 64]).unwrap();
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
    assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
    let _ = std::fs::remove_dir_all(&dir);
}

fn corrupt_copies(dir: &Path) -> Vec<PathBuf> {
    let prefix = format!("{CONFIG_FILE}.corrupt-");
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .collect()
}

fn on_disk(dir: &Path, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
}

const GOOD: &str =
    r#"{"deviceId":"abcd1234","library":{"visible":["wuwa"],"setupComplete":true}}"#;

#[test]
fn a_config_that_is_not_utf8_is_set_aside_restored_and_saved_again() {
    let dir = scratch("not-utf8");
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();

    let damaged = b"{\"deviceId\":\"caf\xE9\"}";
    std::fs::write(dir.join(CONFIG_FILE), damaged).unwrap();
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
    assert!(!cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
    let kept = corrupt_copies(&dir);
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read(&kept[0]).unwrap(), damaged);
    assert_eq!(cfg.startup_notice().unwrap()["type"], json!("info"));

    drop(cfg);
    assert!(LauncherConfig::load(&dir).startup_notice().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_config_saved_with_a_byte_order_mark_still_loads_and_is_saved_without_it() {
    let dir = scratch("bom");
    std::fs::write(dir.join(CONFIG_FILE), b"\xEF\xBB\xBF{\"deviceId\":\"abcd1234\"}").unwrap();
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
    assert!(cfg.startup_notice().is_none());
    assert!(corrupt_copies(&dir).is_empty());
    assert!(!std::fs::read(dir.join(CONFIG_FILE)).unwrap().starts_with(b"\xEF\xBB\xBF"));
    assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_config_that_is_not_an_object_counts_as_damaged() {
    let dir = scratch("not-object");
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    std::fs::write(dir.join(CONFIG_FILE), "null").unwrap();
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
    assert_eq!(corrupt_copies(&dir).len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_first_run_has_nothing_to_report() {
    let dir = scratch("first-run");
    let cfg = LauncherConfig::load(&dir);
    assert!(cfg.startup_notice().is_none());
    assert!(dir.join(CONFIG_FILE).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_config_is_restored_from_its_backup_instead_of_replacing_it() {
    let dir = scratch("missing");
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    std::fs::remove_file(dir.join(CONFIG_FILE)).unwrap();

    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
    assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
    assert_eq!(
        on_disk(&dir, &format!("{CONFIG_FILE}.bak"))["deviceId"],
        json!("abcd1234")
    );
    assert_eq!(
        cfg.startup_notice().unwrap()["title"],
        json!("Settings restored from a backup")
    );

    drop(cfg);
    let cfg = LauncherConfig::load(&dir);
    assert!(cfg.startup_notice().is_none());
    assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_newer_of_the_tmp_and_bak_copies_is_restored() {
    let dir = scratch("newest-copy");
    let path = dir.join(CONFIG_FILE);
    std::fs::write(sibling(&path, "bak"), r#"{"deviceId":"from-bak"}"#).unwrap();
    std::fs::write(sibling(&path, "tmp"), r#"{"deviceId":"from-tmp"}"#).unwrap();
    let age = |suffix: &str, secs: u64| {
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        std::fs::File::options()
            .write(true)
            .open(sibling(&path, suffix))
            .unwrap()
            .set_modified(when)
            .unwrap();
    };
    age("tmp", 3600);
    assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
    age("bak", 7200);
    assert_eq!(newest_good_copy(&path).unwrap().0, "tmp");
    std::fs::write(sibling(&path, "tmp"), "{\"deviceId\":").unwrap();
    assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
const NEWER: &str =
    r#"{"deviceId":"abcd1234","library":{"visible":["zzz"],"setupComplete":true}}"#;

#[cfg(windows)]
fn load_while_held(name: &str) -> (PathBuf, Arc<LauncherConfig>) {
    let dir = scratch(name);
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();

    let holder = hold(&dir.join(CONFIG_FILE));
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));
    assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(true));
    cfg.flush();
    drop(holder);
    assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);
    assert!(corrupt_copies(&dir).is_empty());
    (dir, cfg)
}

#[cfg(windows)]
#[test]
fn a_config_held_by_another_program_is_kept_after_it_is_let_go() {
    let (dir, cfg) = load_while_held("held");
    set_path(&mut cfg.data.write(), "window.width", json!(1234));
    cfg.flush();
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert!(cfg.read_failed_kept.load(Ordering::SeqCst));
    assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);
    assert!(corrupt_copies(&dir).is_empty());
    assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));

    std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
    cfg.flush();
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert!(corrupt_copies(&dir).is_empty());
    std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();

    drop(cfg);
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.visible"), json!(["zzz"]));
    assert!(cfg.startup_notice().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn a_held_config_with_no_backup_is_never_saved_over() {
    let dir = scratch("held-no-backup");
    std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();
    let holder = hold(&dir.join(CONFIG_FILE));
    let cfg = LauncherConfig::load(&dir);
    assert_eq!(cfg.get("library.setupComplete"), json!(false));
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));
    assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(true));

    drop(holder);
    set_path(&mut cfg.data.write(), "library.setupComplete", json!(true));
    cfg.flush();
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);

    std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
    cfg.flush();
    assert!(cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(
        std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
        "{\"deviceId\":"
    );
    assert!(corrupt_copies(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn a_held_config_that_is_gone_once_let_go_is_saved_from_the_restored_copy() {
    let (dir, cfg) = load_while_held("held-gone");
    std::fs::remove_file(dir.join(CONFIG_FILE)).unwrap();
    cfg.flush();
    assert!(!cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(on_disk(&dir, CONFIG_FILE)["library"]["visible"], json!(["wuwa"]));
    assert!(corrupt_copies(&dir).is_empty());
    assert_eq!(cfg.startup_notice().unwrap()["type"], json!("info"));
    assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(false));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn a_held_config_that_is_damaged_once_let_go_is_set_aside() {
    let (dir, cfg) = load_while_held("held-damaged");
    std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
    cfg.flush();
    assert!(!cfg.read_failed.load(Ordering::SeqCst));
    assert_eq!(on_disk(&dir, CONFIG_FILE)["library"]["visible"], json!(["wuwa"]));
    let kept = corrupt_copies(&dir);
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "{\"deviceId\":");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_saves_never_collide_on_the_temp_file() {
    let dir = scratch("concurrent");
    let cfg = LauncherConfig::load(&dir);
    let workers: Vec<_> = (0..8)
        .map(|n| {
            let cfg = Arc::clone(&cfg);
            std::thread::spawn(move || {
                for i in 0..25 {
                    set_path(&mut cfg.data.write(), "window.width", json!(n * 100 + i));
                    cfg.dirty.store(true, Ordering::SeqCst);
                    cfg.save_now().unwrap();
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(on_disk["window"]["width"], cfg.get("window.width"));
    assert!(!dir.join(format!("{CONFIG_FILE}.tmp")).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_write_that_changes_nothing_is_not_saved() {
    let dir = scratch("no-op-write");
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    let cfg = LauncherConfig::load(&dir);
    cfg.flush();
    assert!(!cfg.dirty.load(Ordering::SeqCst));

    assert!(cfg.set("behavior.activeGameId", cfg.get("behavior.activeGameId")));
    assert!(cfg.set("library.visible", json!(["wuwa"])));
    assert!(cfg.update("window", |window| {
        window["width"] = window["width"].clone();
        true
    }));
    assert!(!cfg.dirty.load(Ordering::SeqCst));

    assert!(cfg.update("window", |window| {
        window["width"] = json!(1600);
        true
    }));
    assert!(cfg.dirty.load(Ordering::SeqCst));
    cfg.flush();
    assert_eq!(on_disk(&dir, CONFIG_FILE)["window"]["width"], json!(1600));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_startup_backup_is_replaced_whole_and_skipped_when_unchanged() {
    let dir = scratch("backup");
    let bak = dir.join(format!("{CONFIG_FILE}.bak"));
    std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), GOOD);
    assert!(!dir.join(format!("{CONFIG_FILE}.bak.tmp")).exists());

    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&bak).unwrap().set_modified(when).unwrap();
    std::fs::write(dir.join(CONFIG_FILE), on_disk(&dir, CONFIG_FILE).to_string()).unwrap();
    let saved = std::fs::read(dir.join(CONFIG_FILE)).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    assert_eq!(std::fs::read(&bak).unwrap(), saved);

    let written = std::fs::metadata(&bak).unwrap().modified().unwrap();
    std::fs::File::options().write(true).open(&bak).unwrap().set_modified(when).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    assert_eq!(std::fs::read(&bak).unwrap(), saved);
    assert!(!dir.join(format!("{CONFIG_FILE}.bak.tmp")).exists());
    assert!(std::fs::metadata(&bak).unwrap().modified().unwrap() > when);
    assert!(written > when);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unchanged_backup_still_outranks_an_older_leftover_tmp() {
    let dir = scratch("backup-vs-tmp");
    let path = dir.join(CONFIG_FILE);
    std::fs::write(&path, GOOD).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    std::fs::write(&path, on_disk(&dir, CONFIG_FILE).to_string()).unwrap();
    LauncherConfig::load(&dir).wait_for_backup();
    let bak = sibling(&path, "bak");
    let tmp = sibling(&path, "tmp");
    let held = std::fs::read(&bak).unwrap();
    assert_eq!(held, std::fs::read(&path).unwrap());
    std::fs::write(&tmp, r#"{"deviceId":"from-tmp"}"#).unwrap();
    let date = |file: &Path, secs: u64| {
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(when).unwrap();
    };
    date(&bak, 7200);
    date(&tmp, 3600);
    assert_eq!(newest_good_copy(&path).unwrap().0, "tmp");

    LauncherConfig::load(&dir).wait_for_backup();
    assert_eq!(std::fs::read(&bak).unwrap(), held);
    assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wipe_keeps_install_locations() {
    let dir = scratch("wipe");
    std::fs::write(
        dir.join(CONFIG_FILE),
        r#"{"games":{"wuwa":{"gamePath":"D:/Games/Wuthering Waves","playtime":{"totalPlaytime":99}}},"library":{"visible":["wuwa"],"setupComplete":true}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    std::fs::write(dir.join("mods").join("profiles.json"), "{}").unwrap();
    std::fs::write(dir.join("mods").join("library.json"), "{}").unwrap();
    let cfg = LauncherConfig::load(&dir);
    cfg.wipe().unwrap();

    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap();
    assert_eq!(on_disk["games"]["wuwa"]["gamePath"], json!("D:/Games/Wuthering Waves"));
    assert_eq!(on_disk["games"]["wuwa"]["playtime"]["totalPlaytime"], json!(0));
    assert_eq!(on_disk["library"]["setupComplete"], json!(false));
    assert!(!dir.join(format!("{CONFIG_FILE}.bak")).exists());
    assert!(!dir.join("mods").join("profiles.json").exists());
    assert!(dir.join("mods").join("library.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_install_on_a_missing_drive_is_kept() {
    let Some(letter) = (b'F'..=b'Z')
        .rev()
        .map(char::from)
        .find(|l| std::fs::metadata(format!("{l}:\\")).is_err())
    else {
        return;
    };
    let dir = scratch("missing-drive");
    let cfg = LauncherConfig::load(&dir);
    let kept = format!("{letter}:\\Games\\Wuthering Waves");
    set_path(&mut cfg.data.write(), "games.wuwa.gamePath", json!(kept));
    assert!(!volume_reachable(&kept));
    assert!(!cfg.sanitize_installed_paths_deferred());
    assert_eq!(cfg.get("games.wuwa.gamePath"), json!(kept));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_game_with_an_unfinished_move_keeps_its_path_for_recovery() {
    let dir = scratch("pending-move");
    let cfg = LauncherConfig::load(&dir);
    let from = dir.join("old").to_string_lossy().into_owned();
    let to = dir.join("new").to_string_lossy().into_owned();
    set_path(&mut cfg.data.write(), "games.wuwa.gamePath", json!(from));
    set_path(
        &mut cfg.data.write(),
        "games.wuwa.pendingMove",
        json!({ "from": from, "to": to }),
    );
    assert!(!cfg.sanitize_installed_paths_deferred());
    assert_eq!(cfg.get("games.wuwa.gamePath"), json!(from));

    set_path(&mut cfg.data.write(), "games.wuwa.pendingMove", Value::Null);
    assert!(cfg.sanitize_installed_paths_deferred());
    assert_eq!(cfg.get("games.wuwa.gamePath"), json!(""));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn game_table_agrees_with_the_profiles() {
    let mut ids = Vec::new();
    for game in crate::views::data::games::GAMES.iter() {
        let id = game.id;
        ids.push(id.to_string());
        let profile = game_profiles::profile(id);
        assert_eq!(game.managed, game_profiles::is_managed(profile), "{id} managed");
        let api = graphics_api_default(profile);
        assert_eq!(game.graphics_api_choice, api.is_some(), "{id} graphics_api_choice");
        if let Some(api) = api {
            assert_eq!(game.graphics_api_default.as_str(), api, "{id} graphics_api_default");
        }
        assert_eq!(
            game.resource_quality_choice,
            game_profiles::resource_quality_default(profile).is_some(),
            "{id} resource_quality_choice"
        );
        assert_eq!(
            game.voice_pack_choice,
            game_profiles::install_mode(profile) == Some("sophon"),
            "{id} voice_pack_choice"
        );
        assert_eq!(game.fps_unlock, profile.get("fpsUnlock") == Some(&Value::Bool(true)), "{id} fps_unlock");
    }
    let mut expected: Vec<String> = GAME_IDS.iter().map(|id| id.to_string()).collect();
    expected.sort();
    ids.sort();
    assert_eq!(ids, expected);
}

#[test]
fn install_folder_names_match_the_install_modal() {
    use crate::views::components::dialogs::install_modal_side::folder_name_for;
    let rust_folder = |profile: &Value| -> String {
        let dirs = crate::backend::library::game_profiles::default_install_dirs(profile);
        let (_, dir) = dirs.last().unwrap();
        dir.file_name().unwrap().to_string_lossy().to_string()
    };

    for game in crate::views::data::games::GAMES.iter() {
        let profile = game_profiles::profile(game.id);
        assert_eq!(game_profiles::display_name(profile), game.name, "{} name", game.id);
        assert_eq!(rust_folder(profile), folder_name_for(game.name), "{} folder", game.id);
    }

    for name in [" Odd<Game>: Part/2\u{5c}Final|Cut?* ", "A \"Quoted\" Title", "Plain Name"] {
        let profile = json!({ "displayName": name });
        assert_eq!(rust_folder(&profile), folder_name_for(name), "{name}");
    }
}
