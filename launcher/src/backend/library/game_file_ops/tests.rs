// ------------ Move And Uninstall Tests ------------
// Covers the move and uninstall rules.

use serde_json::json;
use super::*;
use super::move_game::{
    link_target_in, old_copy_deletable, recover_move, remove_with_retry, scan_tree, stream_copy, sync_copied, transfer,
    Recovery, Scan,
};

#[test]
fn leftovers_open_the_nearest_folder_that_still_exists() {
    let root = std::env::temp_dir().join(format!("peebify-leftovers-{}", std::process::id()));
    let kept = root.join("Wuthering Waves");
    std::fs::create_dir_all(&kept).unwrap();
    assert_eq!(nearest_existing_dir(&kept), Some(kept.as_path()));
    assert_eq!(
        nearest_existing_dir(&kept.join("Client").join("Binaries")),
        Some(kept.as_path())
    );
    std::fs::remove_dir_all(&kept).unwrap();
    assert_eq!(nearest_existing_dir(&kept), Some(root.as_path()));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn install_folder_name_keeps_the_existing_default_folders() {
    assert_eq!(
        game_profiles::install_folder_name(game_profiles::profile("hsr")),
        "Honkai Star Rail"
    );
    assert_eq!(
        game_profiles::install_folder_name(game_profiles::profile("gf2")),
        "Girls' Frontline 2 Exilium"
    );
    assert_eq!(
        game_profiles::install_folder_name(game_profiles::profile("wuwa")),
        "Wuthering Waves"
    );
}

#[test]
fn install_folder_name_strips_trailing_dots_and_falls_back_to_the_id() {
    let dotted = json!({ "id": "x", "displayName": "Game: Name. . " });
    assert_eq!(game_profiles::install_folder_name(&dotted), "Game Name");
    let unnamed = json!({ "id": "nameless", "displayName": "" });
    assert_eq!(game_profiles::install_folder_name(&unnamed), "nameless");
}

fn protected() -> Protected {
    Protected {
        exact: vec![
            r"C:\Program Files".to_string(),
            r"C:\Users\me\Desktop".to_string(),
            r"D:\Peebify\games".to_string(),
        ],
        tree: vec![r"C:\Windows".to_string()],
        keep: vec![
            r"C:\Users\me".to_string(),
            r"D:\Peebify".to_string(),
            r"E:\Games\Other".to_string(),
        ],
    }
}

#[test]
fn nested_same_folder() {
    assert!(is_nested(r"D:\Games\WW", r"D:\Games\WW"));
}

#[test]
fn nested_child_folder() {
    assert!(is_nested(r"D:\Games\WW\Wuthering Waves", r"D:\Games\WW"));
    assert!(is_nested(r"D:\Games\WW", r"D:\Games\WW\Client"));
}

#[test]
fn nested_ignores_case_slashes_and_trailing_separator() {
    assert!(is_nested(r"d:\games\ww\sub", r"D:\Games\WW\"));
    assert!(is_nested("D:/Games/WW/sub", r"D:\Games\WW"));
}

#[test]
fn sibling_with_shared_prefix_is_not_nested() {
    assert!(!is_nested(r"D:\Games\WW2", r"D:\Games\WW"));
    assert!(!is_nested(r"D:\Games\WW", r"D:\Games\WW2\Wuthering Waves"));
}

#[test]
fn drive_root_nests_everything_on_it() {
    assert!(is_nested(r"D:\Games\WW", r"D:\"));
    assert!(!is_nested(r"E:\Games\WW", r"D:\"));
}

#[test]
fn uninstall_refuses_drive_and_share_roots() {
    let p = protected();
    assert!(p.refuses(r"E:\"));
    assert!(p.refuses("E:"));
    assert!(p.refuses(r"\\server\share"));
    assert!(p.refuses(""));
}

#[test]
fn uninstall_refuses_known_and_system_folders() {
    let p = protected();
    assert!(p.refuses(r"C:\Program Files"));
    assert!(p.refuses(r"c:\users\me\desktop\"));
    assert!(p.refuses(r"C:\Windows\System32"));
    assert!(p.refuses(r"D:\Peebify\games"));
    assert!(p.refuses(r"F:\SteamLibrary\steamapps\common"));
    assert!(p.refuses(r"F:\SteamLibrary\steamapps"));
}

#[test]
fn uninstall_refuses_ancestors_of_kept_folders() {
    let p = protected();
    assert!(p.refuses(r"C:\Users"));
    assert!(p.refuses(r"C:\Users\me"));
    assert!(p.refuses(r"D:\Peebify"));
    assert!(p.refuses(r"E:\Games"));
}

#[test]
fn uninstall_allows_real_game_folders() {
    let p = protected();
    assert!(!p.refuses(r"C:\Program Files\HoYoPlay\games\Genshin Impact game"));
    assert!(!p.refuses(r"D:\Peebify\games\Wuthering Waves"));
    assert!(!p.refuses(r"C:\Users\me\Peebify Games\Zenless Zone Zero"));
    assert!(!p.refuses(r"F:\SteamLibrary\steamapps\common\Wuthering Waves"));
    assert!(!p.refuses(r"E:\Games\Other2"));
}

#[test]
fn uninstall_mark_is_exclusive_and_released_on_drop() {
    let first = mark_uninstalling("test-mark-game");
    assert!(first.is_some());
    assert!(is_uninstalling("test-mark-game"));
    assert!(mark_uninstalling("test-mark-game").is_none());
    drop(first);
    assert!(!is_uninstalling("test-mark-game"));
}

#[test]
fn recover_move_deletes_only_a_partial_destination() {
    let root = std::env::temp_dir().join(format!("peebify-move-test-{}", std::process::id()));
    let from = root.join("old");
    let to = root.join("new");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    std::fs::write(to.join("partial.bin"), b"x").unwrap();
    let from_text = from.to_string_lossy().into_owned();

    assert_eq!(recover_move("wuwa", &from_text, &from, &to, &[]), Recovery::Keep);
    assert!(!to.exists());
    assert!(from.exists());

    std::fs::create_dir_all(&to).unwrap();
    std::fs::remove_dir_all(&from).unwrap();
    assert_eq!(
        recover_move("wuwa", &from_text, &from, &to, &[]),
        Recovery::Adopt(to.to_string_lossy().into_owned())
    );
    assert!(to.exists());

    let to_text = to.to_string_lossy().into_owned();
    assert_eq!(recover_move("wuwa", &to_text, &from, &to, &[]), Recovery::Keep);
    assert!(to.exists());

    std::fs::create_dir_all(&from).unwrap();
    assert_eq!(
        recover_move("wuwa", &from_text, &from, &to, std::slice::from_ref(&to_text)),
        Recovery::Keep
    );
    assert!(to.exists());

    assert_eq!(
        recover_move("wuwa", &to_text, &from, &to, &[]),
        Recovery::OldCopy(from.clone())
    );
    assert!(from.exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_old_copy_is_only_deleted_when_it_is_the_games_own_folder() {
    let root = std::env::temp_dir().join(format!("peebify-old-copy-{}", uuid::Uuid::new_v4()));
    let from = root.join("old");
    let to = root.join("new");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&to).unwrap();
    let to_text = to.to_string_lossy().into_owned();
    let missing = root.join("gone").to_string_lossy().into_owned();
    let other = from.join("Other Game").to_string_lossy().into_owned();

    let own = old_copy_deletable(&to_text, &from, &[]);
    let new_copy_missing = old_copy_deletable(&missing, &from, &[]);
    let holds_other_game = old_copy_deletable(&to_text, &from, &[other]);
    let holds_new_copy = old_copy_deletable(&to_text, &root, &[]);
    let _ = std::fs::remove_dir_all(&root);

    assert!(own);
    assert!(!new_copy_missing);
    assert!(!holds_other_game);
    assert!(!holds_new_copy);
}

#[test]
fn the_launcher_folder_is_refused_except_its_games_folder() {
    let launcher = r"D:\Peebify";
    assert!(in_launcher_payload(r"D:\Peebify\Wuthering Waves", launcher));
    assert!(in_launcher_payload(r"d:\peebify\resources\Wuthering Waves", launcher));
    assert!(in_launcher_payload(r"D:\Peebify", launcher));
    assert!(!in_launcher_payload(r"D:\Peebify\games\Wuthering Waves", launcher));
    assert!(!in_launcher_payload(r"D:\Peebify Games\Wuthering Waves", launcher));
    assert!(!in_launcher_payload(r"E:\Wuthering Waves", launcher));
    assert!(!in_launcher_payload(r"E:\Wuthering Waves", ""));
}

#[test]
fn links_into_the_old_folder_follow_the_move() {
    let old_root = Path::new(r"D:\Games\WW");
    let new_root = Path::new(r"E:\WW");
    assert_eq!(
        link_target_in(new_root, old_root, Path::new(r"D:\Games\WW\Client\Mods")),
        PathBuf::from(r"E:\WW\Client\Mods")
    );
    assert_eq!(
        link_target_in(new_root, old_root, Path::new(r"\\?\d:\games\ww\Shots")),
        PathBuf::from(r"E:\WW\Shots")
    );
    assert_eq!(
        link_target_in(new_root, old_root, Path::new(r"F:\Mods")),
        PathBuf::from(r"F:\Mods")
    );
    assert_eq!(
        link_target_in(new_root, old_root, Path::new(r"D:\Games\WW2\Mods")),
        PathBuf::from(r"D:\Games\WW2\Mods")
    );
}

#[test]
fn deletes_clear_read_only_and_spend_no_budget_on_success() {
    let dir = std::env::temp_dir().join(format!("peebify-remove-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let locked = dir.join("readonly.bin");
    std::fs::write(&locked, b"x").unwrap();
    let mut perms = std::fs::metadata(&locked).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&locked, perms).unwrap();

    let mut budget = REMOVE_RETRY_BUDGET_MS;
    let removed = remove_with_retry(&locked, &mut budget);
    let gone = !locked.exists();
    let missing = remove_with_retry(&dir.join("absent.bin"), &mut budget);
    let _ = std::fs::remove_dir_all(&dir);

    assert!(removed.is_ok());
    assert!(gone);
    assert!(missing.is_ok());
    assert_eq!(budget, REMOVE_RETRY_BUDGET_MS);
}

#[test]
fn a_read_only_copy_is_flushed_and_stays_read_only() {
    let dir = std::env::temp_dir().join(format!("peebify-sync-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.ini");
    std::fs::write(&file, b"x").unwrap();
    let mut perms = std::fs::metadata(&file).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&file, perms).unwrap();

    let synced = sync_copied(&file);
    let still_readonly = std::fs::metadata(&file).unwrap().permissions().readonly();
    let mut writable = std::fs::metadata(&file).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    writable.set_readonly(false);
    let _ = std::fs::set_permissions(&file, writable);
    let _ = std::fs::remove_dir_all(&dir);

    assert!(synced.is_ok());
    assert!(still_readonly);
}

#[test]
fn a_cancelled_move_stops_before_it_changes_anything() {
    let root = std::env::temp_dir().join(format!("peebify-move-cancel-{}", uuid::Uuid::new_v4()));
    let old = root.join("old");
    let new = root.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("game.exe"), b"x").unwrap();
    let cancel = AtomicBool::new(true);
    let result = transfer(&|_, _, _, _, _| {}, &cancel, &old, &new);
    let kept = old.join("game.exe").is_file();
    let created = new.exists();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(result.err().as_deref(), Some(MOVE_CANCELLED));
    assert!(kept && !created);
}

#[test]
fn a_same_drive_move_is_a_rename_without_a_walk() {
    let root = std::env::temp_dir().join(format!("peebify-move-rename-{}", uuid::Uuid::new_v4()));
    let old = root.join("old");
    let new = root.join("nested").join("new");
    std::fs::create_dir_all(old.join("Data")).unwrap();
    std::fs::write(old.join("Data").join("a.pak"), b"abc").unwrap();
    let cancel = AtomicBool::new(false);
    let result = transfer(&|_, _, _, _, _| {}, &cancel, &old, &new);
    let moved = new.join("Data").join("a.pak").is_file();
    let old_gone = !old.exists();
    let _ = std::fs::remove_dir_all(&root);
    let result = result.unwrap();
    assert!(result.renamed);
    assert_eq!((result.files, result.bytes), (0, 0));
    assert!(moved && old_gone);
}

#[test]
fn a_streamed_copy_keeps_the_modified_time() {
    let root = std::env::temp_dir().join(format!("peebify-stream-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("big.pak");
    let dest = root.join("copy.pak");
    std::fs::write(&source, vec![7u8; 5 * 1024 * 1024 + 3]).unwrap();
    let stamp = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(stamp)
        .unwrap();

    let mut copied = 0u64;
    let result = stream_copy(&source, &dest, &|| Ok(()), &mut |n| copied += n);
    let source_mtime = std::fs::metadata(&source).and_then(|m| m.modified()).unwrap();
    let dest_meta = std::fs::metadata(&dest).unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert!(result.is_ok());
    assert_eq!(copied, 5 * 1024 * 1024 + 3);
    assert_eq!(dest_meta.len(), copied);
    assert_eq!(dest_meta.modified().unwrap(), source_mtime);
}

#[test]
fn only_a_move_still_copying_can_be_cancelled() {
    let id = "test-move-cancel-game";
    assert!(!cancel_running_move(id));
    let running = MoveCancel::register(id);
    assert!(cancel_running_move(id));
    assert!(running.flag.load(Ordering::SeqCst));
    drop(running);
    assert!(!cancel_running_move(id), "the copy finished, so nothing is left to stop");
}

#[test]
fn move_speed_is_smoothed_over_a_window_and_gives_the_time_left() {
    let t0 = Instant::now();
    let mut rate = CopyRate::new(t0);
    assert_eq!(rate.sample(t0 + Duration::from_millis(100), 50), 0.0);
    let first = rate.sample(t0 + Duration::from_secs(1), 100_000_000);
    assert!((first - 100_000_000.0).abs() < 1.0);
    let second = rate.sample(t0 + Duration::from_secs(2), 100_000_000);
    assert!((second - 60_000_000.0).abs() < 1.0, "a stall only pulls it down part way");
    assert_eq!(eta_secs(50.0, 100, 600), 10.0);
    assert_eq!(eta_secs(0.0, 100, 600), 0.0);
    assert_eq!(eta_secs(50.0, 700, 600), 0.0);
}

#[cfg(windows)]
#[test]
fn a_junction_is_scanned_as_a_link_and_deleted_without_its_target() {
    let root = std::env::temp_dir().join(format!("peebify-junction-{}", uuid::Uuid::new_v4()));
    let game = root.join("game");
    let outside = root.join("outside");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(game.join("a.pak"), b"abc").unwrap();
    std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
    let junction = game.join("Mods");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .output()
        .is_ok_and(|o| o.status.success());
    if !made {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }

    let mut scan = Scan::default();
    let scanned = scan_tree(&game, &game, &mut scan);
    let mut budget = REMOVE_RETRY_BUDGET_MS;
    let removed = remove_with_retry(&junction, &mut budget);
    let target_kept = outside.join("keep.txt").exists();
    let link_gone = std::fs::symlink_metadata(&junction).is_err();
    let _ = std::fs::remove_dir_all(&root);

    assert!(scanned.is_ok());
    assert_eq!(scan.files.len(), 1);
    assert_eq!(scan.links, vec![PathBuf::from("Mods")]);
    assert_eq!(scan.total, 3);
    assert!(removed.is_ok());
    assert!(target_kept);
    assert!(link_gone);
}
