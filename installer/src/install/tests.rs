// ------------ Tests ------------
// Mostly uninstall safety: sweeping, keep lists, folder ownership and manifest paths that try to escape the folder.

use super::*;
use super::uninstall::{
    app_cache_removals, data_dir_keep_list, is_run_dir, keep_inside, manifest_entry_path, manifest_parent_dirs,
    owned_dir_keep_list, owns_directory, prune_manifest_dirs, remove_dir_contents_keeping, remove_known_layout,
    run_command_exe, run_command_targets, self_delete_command, sweep_key, UNINSTALL_RUN_PREFIX,
};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "peebify-install-test-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn manifest(created_dir: bool, files: &[&str]) -> InstallManifest {
    InstallManifest {
        version: "1.0.0".to_string(),
        main_binary: consts::MAIN_BINARY.to_string(),
        installed_at: String::new(),
        desktop_shortcut: false,
        created_dir,
        files: files.iter().map(|f| f.to_string()).collect(),
    }
}

const ATTACHED: &str = "Close your game first. Peebify is still attached to it.";

fn hook_dll(dir: &Path) -> PathBuf {
    dir.join(consts::RESOURCES_DIR_NAME).join("peebify_helpers.dll")
}

#[test]
fn helpers_are_closed_once_no_hook_dll_is_loaded() {
    let dir = Path::new(r"C:\Peebify");
    let gone = std::cell::Cell::new(false);
    let mut closes = 0;
    let mut waits = 0;
    let result = release_with(
        dir,
        |_| false,
        |name| if !gone.get() && name == "peebify-fps-helper.exe" { vec![7] } else { Vec::new() },
        |pids| {
            assert_eq!(pids, [7]);
            closes += 1;
            gone.set(true);
        },
        || {
            waits += 1;
            true
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(closes, 1);
    assert_eq!(waits, 0);
}

#[test]
fn a_hook_dll_held_with_no_helper_running_refuses_at_once() {
    let dir = Path::new(r"C:\Peebify");
    let hook = hook_dll(dir);
    let mut closed: Vec<Vec<u32>> = Vec::new();
    let mut waits = 0;
    let result = release_with(
        dir,
        |path| path == hook,
        |_| Vec::new(),
        |pids| closed.push(pids.to_vec()),
        || {
            waits += 1;
            true
        },
    );
    assert_eq!(result, Err(ATTACHED.to_string()));
    assert_eq!(waits, 0);
    assert!(closed.is_empty(), "helpers were closed before the refusal: {closed:?}");
}

#[test]
fn a_hook_dll_a_helper_lets_go_of_is_waited_for_then_helpers_close() {
    let dir = Path::new(r"C:\Peebify");
    let hook = hook_dll(dir);
    let polls = std::cell::Cell::new(0);
    let gone = std::cell::Cell::new(false);
    let mut closed: Vec<Vec<u32>> = Vec::new();
    let result = release_with(
        dir,
        |path| path == hook && polls.get() < 2,
        |name| if !gone.get() && name == "peebify-fps-helper.exe" { vec![7] } else { Vec::new() },
        |pids| {
            closed.push(pids.to_vec());
            gone.set(true);
        },
        || {
            polls.set(polls.get() + 1);
            true
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(polls.get(), 2);
    assert_eq!(closed, vec![vec![7]]);
}

#[test]
fn a_hook_dll_let_go_just_after_the_helper_exits_is_checked_once_more_then_helpers_close() {
    let dir = Path::new(r"C:\Peebify");
    let hook = hook_dll(dir);
    let polls = std::cell::Cell::new(0);
    let mut closed: Vec<Vec<u32>> = Vec::new();
    let result = release_with(
        dir,
        |path| path == hook && polls.get() < 2,
        |name| if polls.get() < 1 && name == "peebify-fps-helper.exe" { vec![7] } else { Vec::new() },
        |pids| closed.push(pids.to_vec()),
        || {
            polls.set(polls.get() + 1);
            true
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(polls.get(), 2);
    assert!(closed.is_empty(), "nothing was left to close: {closed:?}");
}

#[test]
fn a_hook_dll_still_held_one_poll_after_the_helpers_exit_refuses_and_closes_nothing() {
    let dir = Path::new(r"C:\Peebify");
    let hook = hook_dll(dir);
    let polls = std::cell::Cell::new(0);
    let mut closed: Vec<Vec<u32>> = Vec::new();
    let result = release_with(
        dir,
        |path| path == hook,
        |name| if polls.get() < 1 && name == "peebify-fps-helper.exe" { vec![7] } else { Vec::new() },
        |pids| closed.push(pids.to_vec()),
        || {
            polls.set(polls.get() + 1);
            true
        },
    );
    assert_eq!(result, Err(ATTACHED.to_string()));
    assert_eq!(polls.get(), 2);
    assert!(closed.is_empty(), "helpers were closed before the refusal: {closed:?}");
}

#[test]
fn a_hook_dll_held_past_the_wait_refuses_and_closes_nothing() {
    let dir = Path::new(r"C:\Peebify");
    let hook = hook_dll(dir);
    let mut polls = 0;
    let mut closed: Vec<Vec<u32>> = Vec::new();
    let result = release_with(
        dir,
        |path| path == hook,
        |name| if name == "peebify-fps-helper.exe" { vec![7] } else { Vec::new() },
        |pids| closed.push(pids.to_vec()),
        || {
            polls += 1;
            polls <= 3
        },
    );
    assert_eq!(result, Err(ATTACHED.to_string()));
    assert_eq!(polls, 4);
    assert!(closed.is_empty(), "helpers were closed before the refusal: {closed:?}");
}

#[test]
fn the_hook_wait_outlasts_the_recorders_restart_grace() {
    let recorder = include_str!("../../../helpers/src/bin/rec.rs");
    let grace: u64 = recorder
        .split("const RESTART_GRACE: Duration = Duration::from_secs(")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .and_then(|secs| secs.parse().ok())
        .expect("RESTART_GRACE is not in rec.rs");
    assert!(HOOK_RELEASE_WAIT > Duration::from_secs(grace));
}

#[test]
fn sweep_spares_games_folder_in_any_case() {
    let dir = scratch("games-case");
    std::fs::create_dir_all(dir.join("Games").join("Some Game")).unwrap();
    std::fs::write(dir.join("Games").join("Some Game").join("game.bin"), b"x").unwrap();
    std::fs::write(dir.join(consts::MAIN_BINARY), b"x").unwrap();
    std::fs::create_dir_all(dir.join("resources")).unwrap();

    remove_dir_contents_keeping(&dir, &[dir.join(consts::GAMES_DIR_NAME)]);

    assert!(dir.join("Games").join("Some Game").join("game.bin").exists());
    assert!(!dir.join(consts::MAIN_BINARY).exists());
    assert!(!dir.join("resources").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_descends_into_ancestors_of_kept_paths() {
    let dir = scratch("nested");
    std::fs::create_dir_all(dir.join("A").join("Keep")).unwrap();
    std::fs::write(dir.join("A").join("Keep").join("clip.mp4"), b"x").unwrap();
    std::fs::write(dir.join("A").join("other.txt"), b"x").unwrap();
    std::fs::write(dir.join("b.txt"), b"x").unwrap();

    let leftovers = remove_dir_contents_keeping(&dir, &[dir.join("a").join("keep")]);

    assert!(leftovers.is_empty());
    assert!(dir.join("A").join("Keep").join("clip.mp4").exists());
    assert!(!dir.join("A").join("other.txt").exists());
    assert!(!dir.join("b.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_reports_files_it_could_not_remove() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = scratch("locked");
    std::fs::write(dir.join("locked.bin"), b"x").unwrap();
    std::fs::write(dir.join("free.bin"), b"x").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join("locked.bin"))
        .unwrap();

    let leftovers = remove_dir_contents_keeping(&dir, &[]);

    assert_eq!(leftovers, vec![dir.join("locked.bin")]);
    assert!(!dir.join("free.bin").exists());
    drop(lock);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sweep_keeps_everything_when_the_root_itself_is_kept() {
    let dir = scratch("root-kept");
    std::fs::write(dir.join("capture.png"), b"x").unwrap();

    remove_dir_contents_keeping(&dir, std::slice::from_ref(&dir));

    assert!(dir.join("capture.png").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_parent_dirs_are_deepest_first_and_skip_escapes() {
    let files: Vec<String> = [
        "a/b/c.dll",
        "a/d.txt",
        "root.exe",
        "../evil/x.bin",
        "e\\f.bin",
        "C:/Users/x/Documents/a.txt",
        "/rooted/g.bin",
    ]
    .iter()
    .map(|f| f.to_string())
    .collect();
    assert_eq!(manifest_parent_dirs(&files), vec!["a/b", "a", "e"]);
}

#[test]
fn manifest_entries_outside_the_folder_are_skipped() {
    let dir = scratch("manifest-escape");
    let outside = scratch("manifest-escape-outside");
    std::fs::write(outside.join("victim.txt"), b"x").unwrap();
    let absolute = outside.join("victim.txt").display().to_string();
    let slashed = absolute.replace('\\', "/");
    for rel in [
        absolute.as_str(),
        slashed.as_str(),
        "../victim.txt",
        "resources/../../victim.txt",
        "resources/..",
        "/victim.txt",
        "\\victim.txt",
        "C:victim.txt",
        r"\\?\C:\victim.txt",
        "",
        ".",
    ] {
        assert_eq!(manifest_entry_path(&dir, rel), None, "{rel}");
    }
    assert_eq!(
        manifest_entry_path(&dir, "resources/app.dll"),
        Some(dir.join("resources").join("app.dll"))
    );
    assert_eq!(
        manifest_entry_path(&dir, "resources\\./app.dll"),
        Some(dir.join("resources").join("app.dll"))
    );
    assert_eq!(
        manifest_entry_path(&dir, consts::MAIN_BINARY),
        Some(dir.join(consts::MAIN_BINARY))
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn manifest_entries_through_a_junction_are_skipped() {
    let dir = scratch("manifest-junction");
    let outside = scratch("manifest-junction-outside");
    std::fs::write(outside.join("victim.txt"), b"x").unwrap();
    std::fs::create_dir_all(outside.join("sub")).unwrap();
    let link = dir.join("link");
    let made = std::process::Command::new(win::system32_dir().join("cmd.exe"))
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()
        .is_ok_and(|out| out.status.success());
    assert!(made, "mklink /J failed");

    assert!(link.join("victim.txt").exists());
    assert_eq!(manifest_entry_path(&dir, "link/victim.txt"), None);
    prune_manifest_dirs(&dir, Some(&manifest(false, &["link/sub/x.dll"])));
    assert!(outside.join("sub").is_dir());

    let _ = std::fs::remove_dir(&link);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn self_delete_uses_absolute_tools_and_clears_only_its_run_dir() {
    let system32 = Path::new(r"C:\Windows\System32");
    let run_dir = std::env::temp_dir().join(format!("{UNINSTALL_RUN_PREFIX}-1-2-3"));
    let staged =
        self_delete_command(&run_dir.join(format!("{UNINSTALL_RUN_PREFIX}.exe")), system32);
    assert!(staged.starts_with("/S /C \"\"C:\\Windows\\System32\\PING.EXE\" 127.0.0.1"));
    assert!(staged.ends_with(&format!(" & rmdir \"{}\"\"", run_dir.display())));

    assert!(!is_run_dir(Path::new(r"C:\Temp\peebify-uninstaller")));

    let installed = Path::new(r"D:\Games\Peebify Launcher").join(consts::UNINSTALLER_NAME);
    let command = self_delete_command(&installed, system32);
    assert!(command.contains(&format!("del /f \"{}\"", installed.display())));
    assert!(!command.contains("rmdir"));
}

#[test]
fn borrowed_folder_prune_leaves_foreign_empty_dirs() {
    let dir = scratch("borrowed");
    std::fs::create_dir_all(dir.join("resources").join("sub")).unwrap();
    std::fs::create_dir_all(dir.join("Saved")).unwrap();
    std::fs::create_dir_all(dir.join("Other Game").join("Logs")).unwrap();

    prune_manifest_dirs(&dir, Some(&manifest(false, &["resources/sub/x.dll"])));

    assert!(!dir.join("resources").exists());
    assert!(dir.join("Saved").is_dir());
    assert!(dir.join("Other Game").join("Logs").is_dir());
    assert!(dir.is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn borrowed_folder_prune_removes_the_folder_once_empty() {
    let dir = scratch("borrowed-empty");
    std::fs::create_dir_all(dir.join("resources")).unwrap();

    prune_manifest_dirs(&dir, Some(&manifest(false, &["resources/x.dll"])));

    assert!(!dir.exists());
}

#[test]
fn ownership_is_claimed_only_for_folders_setup_makes() {
    let root = scratch("ownership");
    let missing = root.join("Missing");
    let empty = root.join("Games");
    let busy = root.join("Busy");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("notes.txt"), b"x").unwrap();

    assert!(directory_ownership(&missing, None));
    assert!(!directory_ownership(&empty, None));
    assert!(!directory_ownership(&busy, None));
    assert!(directory_ownership(&busy, Some(&manifest(true, &[]))));
    assert!(!directory_ownership(&missing, Some(&manifest(false, &[]))));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn default_install_dir_is_owned_without_a_record() {
    let root = scratch("owns");
    assert!(owns_directory(&consts::default_install_dir(), None));
    assert!(owns_directory(&consts::default_install_dir(), Some(&manifest(false, &[]))));
    assert!(!owns_directory(&root, None));
    assert!(!owns_directory(&root, Some(&manifest(false, &[]))));
    assert!(owns_directory(&root, Some(&manifest(true, &[]))));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn keep_inside_rebases_other_spellings_and_drops_outside_paths() {
    let root = scratch("rebase");
    let outside = scratch("rebase-outside");
    std::fs::create_dir_all(root.join("Mods")).unwrap();
    let slashed = PathBuf::from(format!("{}/MODS", root.display()).replace('\\', "/"));

    let keep = keep_inside(&root, [slashed, outside.clone(), root.join("Absent")]);

    assert_eq!(keep.len(), 1);
    assert_eq!(sweep_key(&keep[0]), sweep_key(&root.join("Mods")));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn owned_keep_list_follows_the_options() {
    let dir = scratch("keep-list");
    std::fs::create_dir_all(dir.join(consts::GAMES_DIR_NAME)).unwrap();
    std::fs::create_dir_all(dir.join("Captures")).unwrap();
    std::fs::create_dir_all(dir.join("Mods")).unwrap();
    std::fs::create_dir_all(dir.join("Wuthering Waves")).unwrap();
    let config = serde_json::json!({
        "games": { "wuwa": { "gamePath": dir.join("Wuthering Waves").display().to_string() } },
        "behavior": {
            "overlayCaptureFolder": dir.join("Captures").display().to_string(),
            "modsPath": dir.join("Mods").display().to_string()
        }
    });
    let opts = |remove_data: bool, remove_games: bool| UninstallOptions {
        install_dir: dir.clone(),
        remove_data,
        remove_games,
    };
    let captures = sweep_key(&dir.join("Captures"));
    let keeps_captures = |keep: &[PathBuf]| keep.iter().any(|kept| sweep_key(kept) == captures);

    for (remove_data, remove_games, expected) in
        [(false, false, 4), (true, false, 3), (false, true, 2), (true, true, 1)]
    {
        let keep = owned_dir_keep_list(&dir, &opts(remove_data, remove_games), Some(&config));
        assert_eq!(keep.len(), expected);
        assert!(keeps_captures(&keep));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn data_keep_list_always_spares_captures() {
    let data = scratch("data-keep-list");
    let install = scratch("data-keep-list-install");
    std::fs::create_dir_all(data.join("Captures")).unwrap();
    std::fs::create_dir_all(data.join("Mods")).unwrap();
    std::fs::create_dir_all(data.join("Wuthering Waves")).unwrap();
    let config = serde_json::json!({
        "games": { "wuwa": { "gamePath": data.join("Wuthering Waves").display().to_string() } },
        "behavior": {
            "overlayCaptureFolder": data.join("Captures").display().to_string(),
            "modsPath": data.join("Mods").display().to_string()
        }
    });
    let opts = |remove_games: bool| UninstallOptions {
        install_dir: install.clone(),
        remove_data: true,
        remove_games,
    };

    assert_eq!(data_dir_keep_list(&data, &install, &opts(false), Some(&config)).len(), 2);
    let keep = data_dir_keep_list(&data, &install, &opts(true), Some(&config));
    assert_eq!(keep.len(), 1);
    assert_eq!(sweep_key(&keep[0]), sweep_key(&data.join("Captures")));
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&install);
}

#[test]
fn app_cache_drops_the_whole_web_profile_and_keeps_the_rest_unless_data_goes() {
    let cache = scratch("app-cache");

    assert_eq!(app_cache_removals(&cache, true), vec![cache.clone()]);
    let removals = app_cache_removals(&cache, false);
    assert_eq!(removals, vec![cache.join("EBWebView")]);
    assert!(removals.iter().all(|path| path.starts_with(&cache) && path != &cache));
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn the_old_web_profile_is_the_ebwebview_folder_right_under_the_cache() {
    let cache = Path::new(r"C:\Users\someone\AppData\Local\com.peebify.launcher");
    let profile = webview_profile(cache);
    assert_eq!(profile, cache.join("EBWebView"));
    assert_eq!(profile.parent(), Some(cache));
}

#[test]
fn install_recovers_an_interrupted_update_first() {
    let dir = scratch("interrupted");
    let backup = dir.join(consts::BACKUP_DIR_NAME);
    std::fs::create_dir_all(&backup).unwrap();
    manifest(true, &[consts::MAIN_BINARY]).save(&backup).unwrap();
    std::fs::write(backup.join(consts::MAIN_BINARY), b"old").unwrap();
    std::fs::write(dir.join(consts::UPDATE_STATE_NAME), b"{}").unwrap();

    let fallback = recover_interrupted_update(&dir, &backup, &crate::msg::log_sink());

    assert!(fallback.is_none());
    assert!(!dir.join(consts::UPDATE_STATE_NAME).exists());
    assert!(!backup.exists());
    assert!(InstallManifest::load(&dir).unwrap().created_dir);
    assert_eq!(std::fs::read(dir.join(consts::MAIN_BINARY)).unwrap(), b"old");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_marker_without_backup_is_cleared() {
    let dir = scratch("stale-marker");
    std::fs::write(dir.join(consts::UPDATE_STATE_NAME), b"{}").unwrap();

    let backup = dir.join(consts::BACKUP_DIR_NAME);
    let fallback = recover_interrupted_update(&dir, &backup, &crate::msg::log_sink());

    assert!(fallback.is_none());
    assert!(!dir.join(consts::UPDATE_STATE_NAME).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_record_removes_only_the_payload_layout() {
    let dir = scratch("no-record");
    std::fs::write(dir.join(consts::MAIN_BINARY), b"x").unwrap();
    std::fs::create_dir_all(dir.join("resources").join("sub")).unwrap();
    std::fs::write(dir.join("resources").join("sub").join("a.dll"), b"x").unwrap();
    std::fs::create_dir_all(dir.join("icons")).unwrap();
    std::fs::create_dir_all(dir.join("resources").join("Captures")).unwrap();
    std::fs::write(dir.join("resources").join("Captures").join("shot.png"), b"x").unwrap();
    std::fs::write(dir.join("notes.txt"), b"x").unwrap();
    std::fs::create_dir_all(dir.join(consts::GAMES_DIR_NAME)).unwrap();

    let keep = [dir.join("resources").join("Captures")];
    let leftovers = remove_known_layout(&dir, &keep);

    assert!(leftovers.is_empty());
    assert!(!dir.join(consts::MAIN_BINARY).exists());
    assert!(!dir.join("icons").exists());
    assert!(!dir.join("resources").join("sub").exists());
    assert!(dir.join("resources").join("Captures").join("shot.png").exists());
    assert!(dir.join("notes.txt").exists());
    assert!(dir.join(consts::GAMES_DIR_NAME).is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_record_without_the_launcher_leaves_the_folder_alone() {
    let dir = scratch("no-record-foreign");
    std::fs::create_dir_all(dir.join("resources")).unwrap();
    std::fs::create_dir_all(dir.join("icons")).unwrap();

    assert!(remove_known_layout(&dir, &[]).is_empty());

    assert!(dir.join("resources").is_dir());
    assert!(dir.join("icons").is_dir());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_value_must_name_this_folder_exactly() {
    let dir = Path::new(r"D:\Apps\Peebify");
    let sibling = r#""D:\Apps\Peebify Launcher\Peebify Launcher.exe" --from-boot"#;
    let ours = r#""d:\apps\peebify\Peebify Launcher.exe" --from-boot"#;
    let unquoted = r"D:\Apps\Peebify\launcher.exe --from-boot";
    assert!(!run_command_targets(sibling, dir));
    assert!(run_command_targets(ours, dir));
    assert!(run_command_targets(unquoted, dir));
    assert!(!run_command_targets("", dir));
    assert!(!run_command_targets("\"\"", dir));
    assert_eq!(
        run_command_exe(sibling),
        Some(r"D:\Apps\Peebify Launcher\Peebify Launcher.exe")
    );
}

#[test]
fn data_keep_list_spares_the_running_log() {
    let data = scratch("data-keep-log");
    let install = scratch("data-keep-log-install");
    std::fs::create_dir_all(data.join("logs")).unwrap();
    std::fs::write(data.join("logs").join("installer.log"), b"x").unwrap();
    std::fs::write(data.join("logs").join("launcher.log"), b"x").unwrap();
    std::fs::write(data.join("launcher-config.json"), b"{}").unwrap();
    let opts = UninstallOptions {
        install_dir: install.clone(),
        remove_data: true,
        remove_games: true,
    };

    let keep = data_dir_keep_list(&data, &install, &opts, None);
    let leftovers = remove_dir_contents_keeping(&data, &keep);

    assert!(leftovers.is_empty());
    assert!(data.join("logs").join("installer.log").exists());
    assert!(!data.join("logs").join("launcher.log").exists());
    assert!(!data.join("launcher-config.json").exists());
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&install);
}

#[test]
fn game_dir_verdict_keeps_steam_and_guarded_folders() {
    assert_eq!(
        game_dir_verdict(Path::new("D:/Games/Wuthering Waves")),
        GameDirVerdict::Removable
    );
    assert_eq!(
        game_dir_verdict(Path::new("D:/SteamLibrary/steamapps/common/Wuthering Waves")),
        GameDirVerdict::Steam
    );
    assert_eq!(game_dir_verdict(Path::new("C:/")), GameDirVerdict::Guarded);
    assert_eq!(game_dir_verdict(Path::new("Games/Relative")), GameDirVerdict::Guarded);
}
