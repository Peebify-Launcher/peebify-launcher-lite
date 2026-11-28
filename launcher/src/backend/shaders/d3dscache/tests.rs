// ------------ Shader D3DSCache Tests ------------
// Folder and db names, the driver and Windows boundary, rescues, folding, moving, damaged dbs, setting a folder aside,
// the fields a compile and a fold save, the hand-over speed, a noted run of the game and a user's linked folder.
use crate::backend::shaders::fold::tests::{make_db, never, temp, values, ADAPTER};
use super::*;
use super::super::fold::{Fail, OTHER_COMPILER};

#[test]
fn folder_names_are_the_crc_64_of_the_exe_path_as_windows_names_them() {
    let cases = [
        (r"C:\Users\Yudoki\AppData\Roaming\Peebify Launcher\shaders\zzz\stage\Zenless Zone Zero\ZenlessZoneZero.exe", "2fce204f074eac3e"),
        (r"C:\Users\Yudoki\AppData\Local\Programs\Peebify Launcher\games\Zenless Zone Zero\ZenlessZoneZero.exe", "1bf11e2878681b5c"),
        (
            r"C:\Users\Yudoki\AppData\Local\Programs\Peebify Launcher\games\Wuthering Waves\Client\Binaries\Win64\Client-Win64-Shipping.exe",
            "6c98ef40b4c68a33",
        ),
    ];
    for (exe, name) in cases {
        assert_eq!(folder_name(exe), name, "{exe}");
    }
    assert_ne!(folder_name(r"c:\games\game.exe"), folder_name(r"C:\Games\Game.exe"), "the case counts");
}

#[test]
fn the_boundary_is_driver_621_in_either_form_and_an_unknown_driver_is_older() {
    assert_eq!(gpu::driver_major("621.01"), Some(621));
    assert_eq!(gpu::driver_major("32.0.16.2101"), Some(621));
    assert_eq!(gpu::driver_major("31.0.15.8742"), Some(587));
    assert_eq!(gpu::driver_major(""), None);
    let kept = FoldState { windows_keeps: Some(true), ..FoldState::default() };
    let mut state = GameState { driver: "10de:2b85:1431196e:0020000000100835".into(), driver_label: "621.01".into(), d3dscache: kept, ..GameState::default() };
    assert!(compiled_on_d3dscache(&state));
    state.d3dscache.windows_keeps = Some(false);
    assert!(!compiled_on_d3dscache(&state), "compiled on a Windows that kept nothing in D3DSCache");
    state.d3dscache.windows_keeps = Some(true);
    state.driver_label = "617.42".into();
    assert!(!compiled_on_d3dscache(&state));
    state.driver = "1002:744c:0:1".into();
    state.driver_label = "625.00".into();
    assert!(!compiled_on_d3dscache(&state), "only NVIDIA's cache moved");
}

#[test]
fn windows_keeps_d3dscache_from_build_26100_and_an_unread_build_counts_as_keeping_it() {
    assert!(!keeps_d3dscache(Some(19_045)), "Windows 10");
    assert!(!keeps_d3dscache(Some(22_631)), "Windows 11 23H2");
    assert!(keeps_d3dscache(Some(26_100)) && keeps_d3dscache(Some(26_300)));
    assert!(keeps_d3dscache(None));
}

#[test]
fn the_hand_over_speed_is_its_megabytes_over_the_whole_time_so_far() {
    assert_eq!(hand_rate(0, 10.0), 0.0);
    assert_eq!(hand_rate(64 << 20, 0.5), 0.0, "too soon to tell");
    assert_eq!(hand_rate(64 << 20, 4.0), 16.0);
}

#[test]
fn a_run_of_the_game_is_noted_only_for_a_compile_set_aside_for_another_drivers_compiler() {
    let dir = temp("played");
    note_played(&dir);
    assert_eq!(load_state(&dir).d3dscache.refused, "");
    update_state(&dir, |state| state.d3dscache.refused = REFUSED_COMPILER.into()).unwrap();
    note_played(&dir);
    assert_eq!(load_state(&dir).d3dscache.refused, REFUSED_RAN);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_old_complete_direct3d_12_compiles_on_621_are_rescued() {
    let base = GameState {
        driver: "10de:2b85:1431196e:0020000000100835".into(),
        driver_label: "621.01".into(),
        api: "dx12".into(),
        complete_ms: Some(5),
        d3dscache: FoldState { windows_keeps: Some(true), ..FoldState::default() },
        ..GameState::default()
    };
    assert!(needs_rescue(&base));
    let older_windows = FoldState { windows_keeps: Some(false), ..FoldState::default() };
    assert!(!needs_rescue(&GameState { d3dscache: older_windows, ..base.clone() }), "it went to DXCache");
    assert!(!needs_rescue(&GameState { api: "dx11".into(), ..base.clone() }), "DirectX 11 stays in DXCache");
    assert!(!needs_rescue(&GameState { complete_ms: None, ..base.clone() }));
    let kept = GameState { d3dscache: FoldState { kept: true, ..FoldState::default() }, ..base };
    assert!(!needs_rescue(&kept));
}

#[test]
fn runtime_db_names_are_a_guid_with_an_optional_adapter() {
    assert_eq!(db_name(ADAPTER), Some(true));
    assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache"), Some(false));
    assert_eq!(db_name("f4eb2d6c-ed2b-4bdd-ad9d-f913287e6768.dxcache"), None, "lowercase isn't the runtime's");
    assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache-wal"), None);
    assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768_VEN_10DE&DEV_2B85.dxcache"), None);
    assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.idx"), None);
}

#[test]
fn paths_match_under_a_stage_folder_ignoring_case_and_the_verbatim_prefix() {
    let stage = r"C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage";
    assert!(under(r"c:\users\a\appdata\roaming\peebify launcher\shaders\zzz\stage\1\Game.exe", stage));
    assert!(under(r"\\?\C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage\Game.exe", stage));
    assert!(!under(r"C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage2\Game.exe", stage));
    assert!(!under(stage, stage));
    assert_eq!(verbatim_free(Path::new(r"\\?\UNC\server\share\x.exe")), r"\\server\share\x.exe");
}

#[test]
fn a_fold_finds_the_staged_folder_and_makes_the_games_before_its_first_run() {
    let base = temp("fold");
    let (root, data, games) = (base.join("D3DSCache"), base.join("data").join("zzz"), base.join("games"));
    let exe = games.join("Game.exe");
    let staged_exe = data.join("stage").join("Root").join("Game.exe");
    for dir in [&root, &games, staged_exe.parent().unwrap()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&exe, b"game").unwrap();
    std::fs::write(&staged_exe, b"warm").unwrap();
    let staged_path = staged_exe.to_string_lossy().into_owned();
    let staged_dir = root.join(folder_name(&staged_path));
    std::fs::create_dir_all(&staged_dir).unwrap();
    make_db(&staged_dir.join(ADAPTER), &staged_path, "NV_GB202", &[(b"k1", b"one"), (b"k2", b"two")]);
    let mut launch = run_for(&root, &data, &exe, true);
    assert!(!launch.fold("game.exe", false), "a launch never looks through every folder");
    assert!(staged_dir.exists() && launch.state.since_ms.is_some() && launch.state.made.is_empty());
    let mut run = run_for(&root, &data, &exe, false);
    assert!(run.fold("game.exe", false));
    run.record();
    let home = root.join(folder_name(&exe.to_string_lossy()));
    assert!(!staged_dir.exists(), "the staged folder goes once folded");
    assert_eq!(values(&home.join(ADAPTER)).len(), 2);
    assert_eq!(run.state.since_ms, None);
    assert_eq!(run.state.made, folder_name(&exe.to_string_lossy()));
    assert_eq!(run.state.identity, Some(AppIdentity::default()));
    assert_eq!(run.state.dbs.len(), 1);
    let found = find_game_folder(&root, &run.game, "", false).map(|(folder, path)| (folder.name, path));
    assert_eq!(found, Some((run.state.made.clone(), exe.to_string_lossy().into_owned())));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_moved_game_takes_its_compiled_pipelines_to_its_new_folder() {
    let base = temp("moved");
    let (root, data) = (base.join("D3DSCache"), base.join("data").join("zzz"));
    let (old_exe, new_exe) = (base.join("old").join("Game.exe"), base.join("new").join("Game.exe"));
    for dir in [&root, &data, new_exe.parent().unwrap()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&new_exe, b"game").unwrap();
    let old_path = old_exe.to_string_lossy().into_owned();
    let old_dir = root.join(folder_name(&old_path));
    std::fs::create_dir_all(&old_dir).unwrap();
    make_db(&old_dir.join(ADAPTER), &old_path, "NV_GB202", &[(b"k1", b"one")]);
    let mut run = run_for(&root, &data, &new_exe, false);
    run.state = FoldState { folder: folder_name(&old_path), exe: old_path, ..FoldState::default() };
    assert!(run.fold("game.exe", false));
    let home = root.join(folder_name(&new_exe.to_string_lossy()));
    assert!(!old_dir.exists(), "the old location's folder goes");
    assert_eq!(values(&home.join(ADAPTER)).len(), 1);
    assert_eq!(sql_paths(&home.join(ADAPTER)), Some([new_exe.to_string_lossy().into_owned()].into()));
    assert_eq!(run.state.folder, folder_name(&new_exe.to_string_lossy()));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_damaged_db_is_left_out_and_the_rest_of_its_folder_goes_in() {
    let base = temp("one-damaged");
    let (root, data, games) = (base.join("D3DSCache"), base.join("data").join("zzz"), base.join("games"));
    let exe = games.join("Game.exe");
    let staged_exe = data.join("stage").join("Root").join("Game.exe");
    for dir in [&root, &games, staged_exe.parent().unwrap()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(&exe, b"game").unwrap();
    std::fs::write(&staged_exe, b"warm").unwrap();
    let staged_path = staged_exe.to_string_lossy().into_owned();
    let staged_dir = root.join(folder_name(&staged_path));
    std::fs::create_dir_all(&staged_dir).unwrap();
    make_db(&staged_dir.join(ADAPTER), &staged_path, "NV_GB202", &[(b"k1", b"one")]);
    std::fs::write(staged_dir.join("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache"), b"not a database").unwrap();
    let mut run = run_for(&root, &data, &exe, false);
    assert!(run.fold("game.exe", false));
    let home = root.join(folder_name(&exe.to_string_lossy()));
    assert_eq!(values(&home.join(ADAPTER)).len(), 1, "the intact db still went in");
    assert!(run.state.damaged, "the compile is flagged to compile again");
    let _ = std::fs::remove_dir_all(&base);
}

fn junction(link: &Path, target: &Path) -> bool {
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output();
    made.is_ok_and(|out| out.status.success())
}

#[test]
fn a_users_junction_is_followed_by_name_to_a_plain_folder_outside_the_root_and_never_cleared_through() {
    let base = temp("junction");
    let (root, games, elsewhere) = (base.join("D3DSCache"), base.join("games"), base.join("elsewhere"));
    let hop = base.join("hop");
    for dir in [&root, &games, &elsewhere, &root.join("sibling")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let exe = games.join("Game.exe");
    std::fs::write(&exe, b"game").unwrap();
    let text = exe.to_string_lossy().into_owned();
    make_db(&elsewhere.join(ADAPTER), &text, "NV_GB202", &[(b"k", b"v")]);
    let link = root.join(folder_name(&text));
    if !junction(&link, &elsewhere) || !junction(&root.join("1"), &root.join("sibling")) || !junction(&hop, &elsewhere) {
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert!(junction(&root.join("2"), &hop));
    assert_eq!(followed(&root.join("1")), None, "a folder inside the root");
    assert_eq!(followed(&root.join("2")), None, "a link to a link");
    let found = find_game_folder(&root, &Game::new(&exe), "", true).unwrap();
    assert_eq!((found.0.name.as_str(), found.1.as_str()), (folder_name(&text).as_str(), text.as_str()));
    assert_eq!(plain(&found.0.path.to_string_lossy()), plain(&elsewhere.to_string_lossy()), "the target is read");
    let recorded = FoldState { folder: folder_name(&text), ..FoldState::default() };
    let state = GameState { d3dscache: recorded, ..GameState::default() };
    let data = base.join("data");
    let cleared = crate::backend::shaders::d3dsdisk::clear_folders(&root, &data, &state, &[exe], "Game.exe", true);
    assert_eq!(cleared.folders, 0);
    assert!(elsewhere.join(ADAPTER).exists(), "Clear never deletes through a link");
    let _ = std::fs::remove_dir_all(&base);
}

fn run_for<'a>(root: &Path, data: &Path, exe: &Path, cheap: bool) -> FoldRun<'a> {
    FoldRun {
        root: root.to_path_buf(),
        dir: data.to_path_buf(),
        game_id: "zzz",
        game: Game::new(exe),
        identity: Ok(None),
        stop: never(),
        state: FoldState { since_ms: Some(1), ..FoldState::default() },
        home: None,
        moved: 0,
        cheap,
        report: None,
        bytes: (0, 0),
    }
}

#[test]
fn a_folder_that_cant_be_set_aside_waits_and_keeps_the_compile_pending() {
    let base = temp("park-fails");
    let (folder, data) = (base.join("2fce204f074eac3e"), base.join("data"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(waiting_dir(&data), b"a file where the waiting folder goes").unwrap();
    let mut run = run_for(&base, &data, &base.join("Game.exe"), false);
    assert!(!run.settle(&folder, Err(Fail::Refuse("another identity".into())), true));
    assert!(folder.exists(), "it stays where the next fold finds it");
    std::fs::remove_file(waiting_dir(&data)).unwrap();
    assert!(run.settle(&folder, Err(Fail::Refuse("another identity".into())), true));
    assert!(!folder.exists() && waiting_folders(&data).len() == 1);
    assert_eq!(run.state.refused, "", "another identity isn't cleared by a run of the game");
    let compiled_by_another = base.join("1bf11e2878681b5c");
    std::fs::create_dir_all(&compiled_by_another).unwrap();
    assert!(run.settle(&compiled_by_another, Err(Fail::Refuse(OTHER_COMPILER.into())), true));
    assert_eq!(run.state.refused, REFUSED_COMPILER, "one run of the game rewrites the compiler row");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_compile_saves_over_its_own_fields_only_and_a_fold_over_its_own() {
    let dir = temp("fields");
    let folded = FoldState { folder: "abc".into(), kept: true, since_ms: Some(7), dbs: vec![DbLength::default()], ..FoldState::default() };
    update_state(&dir, |state| state.d3dscache = folded.clone()).unwrap();
    let compiling = GameState { api: "dx12".into(), d3dscache: FoldState { traced: true, ..FoldState::default() }, ..GameState::default() };
    update_state(&dir, |fresh| take_compile_fields(fresh, &compiling, false)).unwrap();
    let saved = load_state(&dir);
    assert_eq!(saved.api, "dx12");
    assert_eq!(saved.d3dscache, FoldState { traced: true, ..folded.clone() }, "the fold's fields stay as it saved them");

    let mut fresh = GameState {
        complete_ms: Some(5),
        reach: Some(crate::backend::shaders::status::Reach { compile_ms: 5, reached: false }),
        d3dscache: FoldState { since_ms: Some(9), kept: true, ..FoldState::default() },
        ..GameState::default()
    };
    let run = FoldState { folder: "def".into(), damaged: true, read_ms: Some(3), ..FoldState::default() };
    keep_folded(&mut fresh, run.clone(), Some(7), false);
    assert_eq!(fresh.d3dscache.since_ms, Some(9), "a newer compile's start stays");
    assert!(fresh.d3dscache.kept && fresh.d3dscache.damaged && fresh.d3dscache.folder == "def");
    assert_eq!((fresh.d3dscache.read_ms, fresh.reach.is_some()), (None, true), "nothing moved: the recorded dbs stay");
    fresh.d3dscache.since_ms = Some(7);
    keep_folded(&mut fresh, run, Some(7), true);
    assert_eq!((fresh.d3dscache.since_ms, fresh.d3dscache.read_ms), (None, Some(3)));
    assert_eq!(fresh.reach, None, "a fold that moved pipelines in clears the verdict that they never reached it");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_old_compile_is_kept_only_once_everything_went_in_and_never_redone_while_its_output_waits() {
    let dir = temp("rescue");
    let base = GameState { complete_ms: Some(5), ..GameState::default() };
    let mut some = base.clone();
    rescued(&mut some, &dir, "zzz", 2, false);
    assert!(!some.d3dscache.kept && some.complete_ms == Some(5), "the rest is looked for again");
    let mut all = base.clone();
    rescued(&mut all, &dir, "zzz", 2, true);
    assert!(all.d3dscache.kept);
    std::fs::create_dir_all(waiting_dir(&dir).join("2fce204f074eac3e")).unwrap();
    let mut parked = base.clone();
    rescued(&mut parked, &dir, "zzz", 0, true);
    assert!(!parked.d3dscache.kept && parked.complete_ms == Some(5), "it waits to go in");
    std::fs::remove_dir_all(waiting_dir(&dir)).unwrap();
    let mut lost = base;
    rescued(&mut lost, &dir, "zzz", 0, true);
    assert_eq!(lost.complete_ms, None, "nothing of it is anywhere: it compiles again");
    let _ = std::fs::remove_dir_all(&dir);
}
