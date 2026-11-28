// ------------ Clean-up Tests ------------
// What the clean-up removes and, above all, what it must leave alone: changed, linked, locked and unrecorded files,
// anything outside the game folder or behind a link, saves, mods and launcher files, and folders the game does not own.
use std::os::windows::fs::OpenOptionsExt;
use std::time::Duration;

use crate::backend::downloads::manifest::Leftover;
use crate::backend::downloads::validator::on_disk_stamp;
use crate::backend::system::fs_util::TempDir;
use super::*;

fn stamped(dir: &TempDir, path: &str) -> RecordEntry {
    let (size, mtime) = on_disk_stamp(dir.path(), path).unwrap();
    RecordEntry { path: path.to_string(), size, hash: String::new(), mtime: Some(mtime) }
}

fn sized(path: &str, size: u64) -> RecordEntry {
    RecordEntry { path: path.to_string(), size, hash: String::new(), mtime: None }
}

fn sweep(dir: &TempDir, installed: &[&str]) -> Sweep {
    Sweep {
        dir: dir.0.clone(),
        installed: installed.iter().map(|path| (*path).into()).collect(),
        ceiling: u64::MAX,
        parts: Vec::new(),
        recorded: Vec::new(),
        ledger: Vec::new(),
        previous: Vec::new(),
        hook: Leftovers::default(),
        spare_current: false,
        playing: true,
    }
}

fn run(sweep: Sweep) -> Cleaned {
    sweep.run(&|| false, &|_| {})
}

fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
}

#[test]
fn a_file_the_new_build_dropped_is_removed_with_the_folder_it_emptied() {
    let dir = TempDir::new("clean-dropped");
    let kept = dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
    let dropped = dir.write("Client/Content/Old/pakchunk73.pak", b"dropped");
    let recorded = vec![stamped(&dir, "Client/Content/Paks/pakchunk0.pak"), stamped(&dir, "Client/Content/Old/pakchunk73.pak")];

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/Content/Paks/pakchunk0.pak"]) });

    assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (1, 7));
    assert!(!dropped.exists() && !dir.path().join("Client/Content/Old").exists(), "the emptied folder goes too");
    assert!(kept.is_file() && cleaned.leftovers.is_empty());
    assert_eq!(cleaned.payload()["freedBytes"], 7);
}

#[test]
fn a_file_never_recorded_is_never_touched_and_only_counted_among_the_games_files() {
    let dir = TempDir::new("clean-unrecorded");
    dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
    let stranger = dir.write("Client/Content/Paks/pakchunk9_old.pak", b"stranger");
    let elsewhere = dir.write("ReShade/preset.ini", b"mine");
    let recorded = vec![stamped(&dir, "Client/Content/Paks/pakchunk0.pak")];

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/Content/Paks/pakchunk0.pak"]) });

    assert_eq!((cleaned.freed_files, cleaned.unknown_files, cleaned.unknown_bytes), (0, 1, 8));
    assert!(stranger.is_file() && elsewhere.is_file(), "an unrecorded file was deleted");
}

#[test]
fn a_recorded_file_that_changed_since_it_was_installed_is_kept() {
    let dir = TempDir::new("clean-changed");
    dir.write("Game/keep.pak", b"data");
    let resized = dir.write("Game/resized.pak", b"data");
    let touched = dir.write("Game/touched.pak", b"data");
    let recorded = vec![stamped(&dir, "Game/resized.pak"), stamped(&dir, "Game/touched.pak")];
    std::fs::write(&resized, b"grown since install").unwrap();
    std::fs::write(&touched, b"DATA").unwrap();
    let later = std::fs::metadata(&touched).unwrap().modified().unwrap() + Duration::from_secs(5);
    std::fs::OpenOptions::new().write(true).open(&touched).unwrap().set_modified(later).unwrap();

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 0);
    assert!(resized.is_file(), "a file of another size was deleted");
    assert!(touched.is_file(), "a file of the same size but modified later was deleted");
    assert!(cleaned.leftovers.is_empty(), "a changed file is not tried again");
    assert_eq!(cleaned.unknown_files, 2, "what stays behind is reported");
}

#[test]
fn an_unknown_file_list_prunes_nothing_and_keeps_the_leftovers_for_later() {
    let dir = TempDir::new("clean-no-list");
    let file = dir.write("Client/Content/Paks/pakchunk0.pak", b"data");
    let waiting = dir.write("Client/old.pak", b"old");
    let recorded = vec![stamped(&dir, "Client/Content/Paks/pakchunk0.pak")];
    let ledger = vec![stamped(&dir, "Client/old.pak")];

    let cleaned = run(Sweep { recorded, ledger: ledger.clone(), parts: vec!["game.zip.001".into()], ..sweep(&dir, &[]) });

    assert!(file.is_file() && waiting.is_file(), "an empty file list must not wipe the install");
    assert_eq!((cleaned.freed_files, cleaned.unknown_files), (0, 0));
    assert_eq!(cleaned.leftovers, ledger);
}

#[test]
fn a_file_renamed_only_by_case_or_spelling_is_kept() {
    let dir = TempDir::new("clean-case");
    let live = dir.write("Client/Content/Paks/Foo.pak", b"data");
    let dropped = dir.write("Client/Content/Paks/pakchunk73.pak", b"data");
    let recorded = vec![sized(r"Client\Content\Paks\Foo.pak", 4), sized("Client/Content/Paks/pakchunk73.pak", 4)];

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &[r"/client\Content/./Paks/FOO.pak"]) });

    assert_eq!(cleaned.freed_files, 1);
    assert!(live.is_file(), "a case only rename deleted the live file");
    assert!(!dropped.exists());
}

#[test]
fn nothing_outside_the_game_folder_or_behind_a_link_is_removed() {
    let outside = TempDir::new("clean-outside");
    let stray = outside.write("stray.pak", b"data");
    let linked = outside.write("Linked/save.pak", b"data");
    let dir = TempDir::new("clean-inside");
    dir.write("Game/keep.pak", b"data");
    junction(&dir.path().join("Game").join("Junction"), &outside.path().join("Linked"));
    let escape = format!("../{}/stray.pak", outside.path().file_name().unwrap().to_string_lossy());
    let absolute = stray.to_string_lossy().into_owned();
    let recorded = vec![sized(&escape, 4), sized(&absolute, 4), sized("Game/Junction/save.pak", 4)];
    let hook = Leftovers {
        files: vec![Leftover::new(escape.clone()), Leftover::new(absolute.clone()), Leftover::sized("Game/Junction/save.pak", 4)],
        dirs: vec!["Game/Junction".into(), "..".into(), escape.rsplit_once('/').unwrap().0.into()],
        ..Leftovers::default()
    };

    let cleaned = run(Sweep { recorded, hook, ..sweep(&dir, &["Game/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 0);
    assert!(stray.is_file(), "a file outside the game folder was deleted");
    assert!(linked.is_file(), "a file behind a junction was deleted");
    assert!(dir.path().join("Game/Junction").exists() && outside.path().join("Linked").is_dir());
    assert!(cleaned.leftovers.is_empty());

    let target = outside.write("Sym/save.pak", b"data");
    if std::os::windows::fs::symlink_dir(outside.path().join("Sym"), dir.path().join("Game").join("Sym")).is_ok() {
        let cleaned = run(Sweep { recorded: vec![sized("Game/Sym/save.pak", 4)], ..sweep(&dir, &["Game/keep.pak"]) });
        assert_eq!(cleaned.freed_files, 0);
        assert!(target.is_file(), "a file behind a symlink was deleted");
    }
    if std::os::windows::fs::symlink_file(&target, dir.path().join("Game").join("link.pak")).is_ok() {
        let cleaned = run(Sweep { recorded: vec![sized("Game/link.pak", 4)], ..sweep(&dir, &["Game/keep.pak"]) });
        assert_eq!(cleaned.freed_files, 0);
        assert!(target.is_file() && dir.path().join("Game/link.pak").exists(), "a link was removed");
    }
}

#[test]
fn a_file_that_has_another_hard_link_is_kept() {
    let dir = TempDir::new("clean-hardlink");
    dir.write("Game/keep.pak", b"data");
    let dropped = dir.write("Game/dropped.pak", b"data");
    std::fs::hard_link(&dropped, dir.path().join("elsewhere.pak")).unwrap();
    let recorded = vec![stamped(&dir, "Game/dropped.pak")];

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 0);
    assert!(dropped.is_file() && cleaned.leftovers.is_empty());
}

#[test]
fn a_locked_file_waits_in_the_leftovers_and_the_next_job_removes_it() {
    let dir = TempDir::new("clean-locked");
    dir.write("Game/keep.pak", b"data");
    let locked = dir.write("Game/in-use.pak", b"locked");
    let recorded = vec![stamped(&dir, "Game/in-use.pak")];
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap();

    let first = run(Sweep { recorded: recorded.clone(), ..sweep(&dir, &["Game/keep.pak"]) });
    assert_eq!(first.freed_files, 0);
    assert!(locked.is_file());
    assert_eq!(first.leftovers, recorded, "a file that could not be removed is remembered");
    assert_eq!(first.unknown_files, 0, "a file waiting to be removed is not an unknown file");

    drop(held);
    let second = run(Sweep { ledger: first.leftovers, ..sweep(&dir, &["Game/keep.pak"]) });
    assert_eq!((second.freed_files, second.freed_bytes), (1, 6));
    assert!(!locked.exists() && second.leftovers.is_empty());
}

#[test]
fn a_leftover_the_new_build_lists_again_is_forgotten_not_removed() {
    let dir = TempDir::new("clean-relisted");
    let back = dir.write("Game/back.pak", b"data");
    let ledger = vec![stamped(&dir, "Game/back.pak")];

    let cleaned = run(Sweep { ledger, ..sweep(&dir, &["Game/back.pak"]) });

    assert!(back.is_file() && cleaned.leftovers.is_empty());
    assert_eq!(cleaned.freed_files, 0);
}

#[test]
fn a_read_only_file_is_removed_like_any_other() {
    let dir = TempDir::new("clean-readonly");
    dir.write("Game/keep.pak", b"data");
    let dropped = dir.write("Game/dropped.pak", b"data");
    let recorded = vec![stamped(&dir, "Game/dropped.pak")];
    let mut perms = std::fs::metadata(&dropped).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&dropped, perms).unwrap();

    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Game/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 1);
    assert!(!dropped.exists());
}

#[test]
fn saves_settings_mods_and_launcher_files_are_never_removed() {
    let dir = TempDir::new("clean-protected");
    dir.write("Client/keep.pak", b"data");
    let kept = [
        dir.write("Client/Saved/SaveGames/slot.sav", b"save"),
        dir.write("Game_Data/Persistent/cache.bin", b"data"),
        dir.write("Client/Saved/LocalStorage/LocalStorage.db", b"data"),
        dir.write("Game_Data/LocalCache/bundle.ab", b"data"),
        dir.write("Client/Content/Paks/~mods/skin.pak", b"mod!"),
        dir.write("Mods/loader.dll", b"mod!"),
        dir.write("launcherDownloadConfig.json", b"{}"),
        dir.write("launcherDownloadConfig/common.json", b"{}"),
        dir.write("steam_appid.txt", b"1234"),
        dir.write("peebify-install.json", b"{}"),
        dir.write("GameVersion.json", b"{}"),
        dir.write("Client/Config/UserEngine.ini", b"[x]"),
    ];
    let rel = |path: &PathBuf| path.strip_prefix(dir.path()).unwrap().to_string_lossy().replace('\\', "/");
    let recorded: Vec<RecordEntry> = kept.iter().map(|path| sized(&rel(path), 4)).collect();
    let hook = Leftovers {
        files: kept.iter().map(|path| Leftover::new(rel(path))).collect(),
        dirs: vec!["Client/Saved".into(), "Client/Saved/SaveGames".into(), "Mods".into(), "launcherDownloadConfig".into()],
        ..Leftovers::default()
    };
    dir.write("Client/Saved/SaveGames/slot.sav.part", b"x");
    dir.write("Mods/loader.dll.peebify-new", b"x");

    let cleaned = run(Sweep { recorded: recorded.clone(), previous: recorded, hook, ..sweep(&dir, &["Client/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 0);
    for path in &kept {
        assert!(path.is_file(), "{} was deleted", path.display());
    }
    assert!(dir.path().join("Client/Saved/SaveGames/slot.sav.part").exists() && dir.path().join("Mods/loader.dll.peebify-new").exists());
    assert_eq!(cleaned.unknown_files, 0, "saves and launcher files are not reported as unknown");

    let pack = dir.write("Client/Saved/Resources/3.8.0/pack.pak", b"pack");
    let recorded = vec![stamped(&dir, "Client/Saved/Resources/3.8.0/pack.pak"), stamped(&dir, "Mods/loader.dll")];
    let cleaned = run(Sweep { recorded, ..sweep(&dir, &["Client/keep.pak"]) });
    assert_eq!(cleaned.freed_files, 1, "a file Peebify itself installed among the saves, untouched since, still goes");
    assert!(!pack.exists() && kept[0].is_file() && kept[5].is_file(), "but nothing in a mods folder ever does");
}

#[test]
fn another_spelling_of_a_kept_files_name_does_not_get_it_removed() {
    let dir = TempDir::new("clean-alias");
    let kept = dir.write("Game/a long name for one pak.pak", b"data");
    let tree = dir.write("Game/Saved/slot.sav", b"save");
    let mut aliases = vec!["Game/a long name for one pak.pak.".to_string(), "Game/a long name for one pak.pak ".to_string()];
    let mut folders = vec!["Game/Saved.".to_string()];
    let short = |path: &Path| {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut buffer = vec![0u16; 1024];
        let len = unsafe { windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), 1024) } as usize;
        let name = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len.min(1024)]));
        name.file_name().map(|name| name.to_string_lossy().into_owned()).filter(|name| !path.ends_with(name))
    };
    aliases.extend(short(&kept).map(|name| format!("Game/{name}")));
    folders.extend(short(&dir.path().join("Game").join("Saved")).map(|name| format!("Game/{name}")));
    let recorded: Vec<RecordEntry> = aliases.iter().map(|alias| sized(alias, 4)).collect();
    let hook = Leftovers {
        files: aliases.iter().map(|alias| Leftover::new(alias.clone())).collect(),
        dirs: folders.into_iter().map(Into::into).collect(),
        ..Leftovers::default()
    };

    let cleaned = run(Sweep { recorded, hook, ..sweep(&dir, &["Game/a long name for one pak.pak"]) });

    assert_eq!(cleaned.freed_files, 0);
    assert!(kept.is_file(), "a kept file was deleted through another spelling of its name");
    assert!(tree.is_file(), "a saves folder was deleted through another spelling of its name");
}

#[test]
fn peebifys_own_artifacts_are_swept_only_where_the_game_lives() {
    let dir = TempDir::new("clean-artifacts");
    dir.write("Client/a.pak", b"data");
    dir.write("Client/big.bin", b"data");
    let swept = [
        dir.write("Client/a.pak.part", b"12"),
        dir.write("Client/a.pak.peebify-new", b"12"),
        dir.write("Client/a.pak.peebify-patch", b"12"),
        dir.write("Client/a.pak.peebify-pending", b""),
        dir.write("Client/a.pak.peebify-patch.part", b"12"),
        dir.write("Client/cef.dll.peebify-zip", b"12"),
        dir.write("Client/c.bin.3.peebify-part", b"12"),
        dir.write("Client/gone.bin.part", b"12"),
        dir.write("Client/gone.bin.part.id.json", b"{}"),
        dir.write("Client/old.pak.part.segments.json.tmp", b"{}"),
        dir.write("peebify-install.json.tmp", b"{}"),
        dir.write("game.zip.001.part", b"12"),
    ];
    let kept = [
        dir.write("Client/stranger.part", b"not ours"),
        dir.write("Client/notes.tmp", b"mine"),
        dir.write("ThirdParty/x.pak.part", b"mine"),
        dir.write("ThirdParty/y.pak.peebify-new", b"mine"),
        dir.write("settings.json.tmp", b"mine"),
    ];
    let parts = vec!["game.zip.001".into()];

    let spared = run(Sweep { parts: vec!["game.zip.001".into()], spare_current: true, ..sweep(&dir, &["Client/a.pak", "Client/big.bin"]) });
    assert!(swept[..4].iter().all(|path| path.exists()), "a repair keeps what its own files may still need");
    assert!(swept[4..11].iter().all(|path| !path.exists()) && swept[11].exists());
    assert_eq!(spared.freed_files, 7);

    let cleaned = run(Sweep { parts, ..sweep(&dir, &["Client/a.pak", "Client/big.bin"]) });
    for path in &swept {
        assert!(!path.exists(), "{} was left behind", path.display());
    }
    for path in &kept {
        assert!(path.is_file(), "{} was deleted", path.display());
    }
    assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (5, 8));
    assert_eq!(cleaned.unknown_files, 1, "only Client/notes.tmp sits unknown among the game's files");
    assert!(dir.path().join("Client/a.pak").is_file() && dir.path().join("Client/big.bin").is_file());
}

#[test]
fn what_the_publisher_names_is_removed_unless_the_new_build_or_a_keep_rule_holds_it() {
    let dir = TempDir::new("clean-hook");
    let live = dir.write("Game/live.pak", b"data");
    let listed = dir.write("Game/listed.pak", b"data");
    let wrong_size = dir.write("Game/wrong-size.pak", b"other size");
    let ruled = dir.write("Game/Keep/own.bundle", b"data");
    let exact = dir.write("Game/exact.bundle", b"data");
    let staging = dir.write("Game/StreamingAssets/PersistentRoot/_tmp1/part.dat", b"staged");
    dir.write("Game/StreamingAssets/PersistentRoot/_tmp1/deep/more.dat", b"more");
    let holds_live = dir.write("Game/Mixed/stale.dat", b"data");
    let live_inside = dir.write("Game/Mixed/live.dat", b"data");
    let hook = Leftovers {
        files: vec![
            Leftover::new("Game/live.pak"),
            Leftover::new("Game/listed.pak"),
            Leftover::sized("Game/wrong-size.pak", 4),
            Leftover::new("Game/Keep/own.bundle"),
            Leftover::new("Game/exact.bundle"),
            Leftover::new("Game/absent.pak"),
            Leftover::new(""),
        ],
        dirs: vec!["Game/StreamingAssets/PersistentRoot/_tmp1".into(), "Game/Mixed".into(), "Game/Keep".into(), "".into(), "/".into()],
        keep: vec!["Game/Keep".into(), "game/EXACT.bundle".into()],
        owned: Vec::new(),
    };

    let cleaned = run(Sweep { hook, ..sweep(&dir, &["Game/live.pak", "Game/Mixed/live.dat"]) });

    assert!(!listed.exists() && !staging.exists() && !dir.path().join("Game/StreamingAssets").exists());
    assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (3, 4 + 6 + 4));
    for path in [&live, &wrong_size, &ruled, &exact, &holds_live, &live_inside] {
        assert!(path.is_file(), "{} was deleted", path.display());
    }
    assert_eq!(cleaned.unknown_files, 2, "the wrong-size file and the stale one stay and are reported");
}

#[test]
fn a_cancel_removes_nothing_and_remembers_what_was_dropped() {
    let dir = TempDir::new("clean-cancel");
    dir.write("Game/keep.pak", b"data");
    let dropped = dir.write("Game/dropped.pak", b"data");
    let part = dir.write("Game/keep.pak.part", b"x");
    let recorded = vec![stamped(&dir, "Game/dropped.pak")];
    let hook = Leftovers { files: vec![Leftover::new("Game/dropped.pak")], ..Leftovers::default() };

    let cleaned = Sweep { recorded: recorded.clone(), hook, ..sweep(&dir, &["Game/keep.pak"]) }.run(&|| true, &|_| {});

    assert!(dropped.is_file() && part.is_file());
    assert_eq!((cleaned.freed_files, cleaned.leftovers), (0, recorded));
}

#[test]
fn an_install_nothing_recorded_is_pruned_from_the_previous_versions_list() {
    let dir = TempDir::new("clean-previous");
    dir.write("Game/keep.pak", b"data");
    let dropped = dir.write("Game/Old/dropped.pak", b"data");
    let modded = dir.write("Game/Old/modded.pak", b"another size");
    let previous = vec![sized("Game/keep.pak", 4), sized("Game/Old/dropped.pak", 4), sized("Game/Old/modded.pak", 4)];

    let cleaned = run(Sweep { previous, ..sweep(&dir, &["Game/keep.pak"]) });

    assert_eq!(cleaned.freed_files, 1);
    assert!(!dropped.exists() && modded.is_file() && dir.path().join("Game/keep.pak").is_file());
}

#[test]
fn a_file_list_that_would_drop_more_than_the_new_build_holds_is_not_believed() {
    let dir = TempDir::new("clean-mass-drop");
    dir.write("Voice/en.pck", b"voice");
    let game = [dir.write("Game/a.pak", b"0123456789"), dir.write("Game/b.pak", b"0123456789")];
    let waiting = dir.write("Game/old.pak", b"old");
    let recorded = vec![stamped(&dir, "Voice/en.pck"), stamped(&dir, "Game/a.pak"), stamped(&dir, "Game/b.pak")];
    let ledger = vec![stamped(&dir, "Game/old.pak")];

    let cleaned = run(Sweep { recorded: recorded.clone(), ledger, ceiling: 5, ..sweep(&dir, &["Voice/en.pck"]) });
    assert!(game.iter().all(|path| path.is_file()), "a list that lost the game's own files wiped them");
    assert!(!waiting.exists(), "a leftover an earlier list already dropped still goes");
    assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (1, 3));
    assert!(cleaned.leftovers.is_empty(), "what the list is not believed about is not queued for later either");

    let previous = recorded.iter().map(|file| sized(&file.path, file.size)).collect();
    let cleaned = run(Sweep { previous, ceiling: 5, ..sweep(&dir, &["Voice/en.pck"]) });
    assert_eq!(cleaned.freed_files, 0, "the same holds for the list of the version installed before");
    assert!(game.iter().all(|path| path.is_file()));

    let cleaned = run(Sweep { recorded, ceiling: 20, ..sweep(&dir, &["Voice/en.pck"]) });
    assert_eq!(cleaned.freed_files, 2, "a drop no larger than the new build is an update like any other");
}

#[test]
fn a_publishers_own_folder_among_the_saves_gives_up_only_listed_files_at_their_listed_size() {
    let dir = TempDir::new("clean-owned");
    dir.write("Client/keep.pak", b"data");
    let old = dir.write("Client/Saved/Resources/3.7.0/Base/old.pak", b"old pack");
    let other = dir.write("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/hd.pak", b"hd pack");
    let kept = [
        dir.write("Client/Saved/Resources/3.7.0/Base/resized.pak", b"edited since"),
        dir.write("Client/Saved/Resources/3.7.0/Base/unsized.pak", b"data"),
        dir.write("Client/Saved/SaveGames/slot.sav", b"save"),
        dir.write("Client/Saved/Config/Engine.ini", b"[x]"),
        dir.write("Client/Saved/Resources/~mods/skin.pak", b"mod!"),
    ];
    let recorded = vec![
        sized("Client/Saved/Resources/3.7.0/Base/old.pak", 8),
        sized("Client/Saved/Resources/3.7.0/Base/resized.pak", 4),
        sized("Client/Saved/SaveGames/slot.sav", 4),
        sized("Client/Saved/Resources/~mods/skin.pak", 4),
    ];
    let files = vec![
        Leftover::sized("Client/Saved/Resources/3.8.0/Option_Pack_HD/Base/hd.pak", 7),
        Leftover::new("Client/Saved/Resources/3.7.0/Base/unsized.pak"),
        Leftover::sized("Client/Saved/Config/Engine.ini", 3),
    ];
    let job = |owned: &[&str]| {
        let hook = Leftovers { files: files.clone(), owned: owned.iter().map(|path| (*path).into()).collect(), ..Leftovers::default() };
        Sweep { recorded: recorded.clone(), hook, ..sweep(&dir, &["Client/keep.pak"]) }
    };

    for too_wide in [&[][..], &["Client/Saved"], &["Client"], &["Saved"], &[""], &["Client/Content"]] {
        assert_eq!(run(job(too_wide)).freed_files, 0, "{too_wide:?} gave up a file among the saves");
    }
    let cleaned = run(job(&["client/saved/RESOURCES"]));
    assert_eq!((cleaned.freed_files, cleaned.freed_bytes), (2, 8 + 7));
    assert!(!old.exists() && !other.exists(), "a listed pack of the listed size stayed behind");
    for path in &kept {
        assert!(path.is_file(), "{} was deleted", path.display());
    }
}

#[test]
fn a_spent_patch_base_is_removed_only_when_the_new_build_dropped_it() {
    let dir = TempDir::new("clean-base");
    dir.write("Asb/old.block", b"base");
    dir.write("Asb/still.block", b"base");
    let keep: HashSet<String> = HashSet::from([manifest_key("Asb/still.block")]);

    assert_eq!(remove_base(dir.path(), &stamped(&dir, "Asb/still.block"), &keep, true), Err(None));
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.path().join("Asb/old.block")).unwrap();
    let base = stamped(&dir, "Asb/old.block");
    assert_eq!(remove_base(dir.path(), &base, &keep, true), Err(Some(base.clone())), "a locked base is tried again later");
    drop(held);
    assert_eq!(remove_base(dir.path(), &base, &keep, true), Ok(4));
    assert!(dir.path().join("Asb/still.block").is_file() && !dir.path().join("Asb/old.block").exists());
}

#[test]
fn artifact_names_are_told_from_game_files() {
    for (name, stem) in [
        ("a.pak.part", "a.pak"),
        ("a.pak.part.segments.json", "a.pak"),
        ("a.pak.part.id.json.tmp", "a.pak"),
        ("a.pak.peebify-new", "a.pak"),
        ("a.pak.peebify-patch", "a.pak"),
        ("a.pak.peebify-pending", "a.pak"),
        ("b.bin.7.peebify-part", "b.bin.7"),
        ("peebify-install.json.tmp", "peebify-install.json"),
        ("LocalGameResources.json.tmp", "LocalGameResources.json"),
    ] {
        assert_eq!(artifact_stem(name), Some(stem), "{name}");
    }
    for name in ["a.pak", ".part", "a.tmp", "part", "a.partial", "settings.json.tmp"] {
        assert_eq!(artifact_stem(name), None, "{name}");
    }
    assert!(is_state("client/config/userengine.ini") && is_state("launcherdownloadconfig/hd.json") && !is_state("client/a.pak"));
    assert!(inside(USER_DIRS, "client/saved/x.sav", false) && !inside(USER_DIRS, "client/saved", false) && inside(USER_DIRS, "client/saved", true));
    assert!(!inside(USER_DIRS, "game/persistentroot/_tmp1/a", false), "only whole folder names count");
    assert!(guarded("game/~mods/a.pak") && guarded("steam_appid.txt") && !guarded("game/content/a.pak"));
    assert_eq!((folder_of(r"Client\Content/./a.pak"), folder_of("a.pak")), ("Client/Content".to_string(), String::new()));
}
