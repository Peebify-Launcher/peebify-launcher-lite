// ------------ File System Tests ------------
// Covers the helpers in fs_util.rs, the files the interface may open among them.
use super::*;

#[test]
fn folder_bytes_adds_up_nested_files() {
    let dir = TempDir::new("bytes");
    dir.write("a.bin", &[0u8; 7]);
    dir.write("sub/b.bin", &[0u8; 3]);
    let never = std::sync::atomic::AtomicBool::new(false);
    assert_eq!(folder_bytes(dir.path(), &never), Some(10));
    assert_eq!(folder_bytes(&dir.path().join("missing"), &never), Some(0));
    assert_eq!(folder_bytes(dir.path(), &std::sync::atomic::AtomicBool::new(true)), None);
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_store_whose_swap_never_finished_loads_from_its_tmp() {
    let dir = scratch("recover");
    let path = dir.join("profiles.json");
    std::fs::write(tmp_sibling(&path), b"{\"a\":1}").unwrap();

    let recovered = read_json_store(&path);
    std::fs::write(tmp_sibling(&path), b"{\"a\":").unwrap();
    let partial = read_json_store(&path);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(recovered, Ok(Some(serde_json::json!({ "a": 1 }))));
    assert_eq!(partial, Ok(None));
}

#[test]
fn json_stores_separate_missing_corrupt_and_unreadable() {
    let dir = std::env::temp_dir().join(format!("peebify-store-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("store.json");

    let missing = read_json_store(&path);
    std::fs::write(&path, b"{\"a\":1}").unwrap();
    let good = read_json_store(&path);
    std::fs::write(&path, b"{\"a\":").unwrap();
    let corrupt = read_json_store(&path);
    let set_aside = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("store.json.corrupt-"));
    let original_left = path.exists();
    std::fs::create_dir_all(&path).unwrap();
    let unreadable = read_json_store(&path);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(missing, Ok(None));
    assert_eq!(good, Ok(Some(serde_json::json!({ "a": 1 }))));
    assert_eq!(corrupt, Ok(None));
    assert!(set_aside);
    assert!(!original_left);
    assert!(unreadable.is_err());
}

#[test]
fn a_kept_store_comes_back_from_its_last_good_copy() {
    let dir = scratch("kept-store");
    let path = dir.join("library.json");
    let bak = PathBuf::from(format!("{}.bak", path.display()));
    let good = serde_json::json!({ "a": 1 });

    let first_run = read_kept_json_store(&path);
    std::fs::write(&path, b"{\"a\":1}").unwrap();
    let loaded = read_kept_json_store(&path);
    let backed_up = std::fs::read(&bak).unwrap();
    std::fs::write(&path, b"{\"a\":").unwrap();
    let damaged = read_kept_json_store(&path);
    let put_back = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let missing = read_kept_json_store(&path);
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&bak).unwrap();
    let gone = read_kept_json_store(&path);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(first_run, Ok(None));
    assert_eq!(loaded, Ok(Some(good.clone())));
    assert_eq!(backed_up, b"{\"a\":1}");
    assert_eq!(damaged, Ok(Some(good.clone())));
    assert_eq!(put_back, b"{\"a\":1}");
    assert_eq!(missing, Ok(Some(good)));
    assert_eq!(gone, Ok(None));
}

#[test]
fn a_store_with_invalid_utf8_is_set_aside_and_starts_empty() {
    let dir = scratch("store-utf8");
    let path = dir.join("library.json");
    std::fs::write(&path, b"{\"a\":\"\xff\xfe\"}").unwrap();

    let torn = read_json_store(&path);
    let set_aside = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("library.json.corrupt-"));
    let original_left = path.exists();
    std::fs::write(tmp_sibling(&path), b"{\"a\":\"\xff\"}").unwrap();
    let torn_tmp = read_json_store(&path);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(torn, Ok(None));
    assert!(set_aside);
    assert!(!original_left);
    assert_eq!(torn_tmp, Ok(None));
}

#[test]
fn folder_names_can_never_be_a_path() {
    for name in ["../escape", r"..\escape", "a/b", r"a\b", "C:/x"] {
        let safe = sanitize_folder_name(name);
        assert!(
            !safe.contains('/') && !safe.contains('\\') && !safe.contains(':'),
            "{name} sanitized to {safe}, which still has a separator"
        );
    }
}

#[test]
fn links_inside_an_extracted_tree_are_found() {
    let dir = std::env::temp_dir().join(format!("peebify-links-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
    std::fs::write(dir.join("a").join("b").join("f.txt"), "x").unwrap();
    assert_eq!(find_link(&dir), None);
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(dir.join("a").join("j"))
        .arg(std::env::temp_dir())
        .output()
        .is_ok_and(|o| o.status.success());
    if made {
        assert_eq!(find_link(&dir), Some(dir.join("a").join("j")));
        std::fs::remove_dir(dir.join("a").join("j")).unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_keys_agree_for_every_spelling_of_one_file() {
    let key = manifest_key("Client/Content/Paks/pakchunk0.pak");
    assert_eq!(manifest_key(r"/client\Content/./Paks/PAKCHUNK0.pak"), key);
    assert_eq!(manifest_key("CLIENT//content/paks/pakchunk0.pak"), key);
    assert_ne!(manifest_key("Client/Content/Paks/pakchunk1.pak"), key);
}

#[test]
fn a_writable_folder_passes_both_probes_and_leaves_nothing() {
    let dir = std::env::temp_dir().join(format!("peebify-probe-{}", uuid::Uuid::new_v4()));
    let nested = dir.join("a").join("b");

    let probed = probe_writable(&nested);
    let denied = dir_denies_writes(&nested);
    let leftovers = std::fs::read_dir(&nested).map(|rd| rd.count()).unwrap_or(99);
    let missing_denied = dir_denies_writes(&dir.join("missing"));
    let _ = std::fs::remove_dir_all(&dir);

    assert!(probed.is_ok());
    assert!(!denied);
    assert_eq!(leftovers, 0);
    assert!(!missing_denied);
}

#[test]
fn versions_compare_by_number_and_match_with_missing_parts_as_zero() {
    assert!(is_version_newer("2.4.1", "2.4.0"));
    assert!(is_version_newer("2.10", "2.9.9"));
    assert!(!is_version_newer("2.4", "2.4.0"));
    assert!(is_version_newer("1.0.5", "1.0.b"), "a part that is not a number counts as zero");
    assert!(!is_version_newer("1.0.b", "1.0.a"));
    assert!(!is_version_newer("", "1.0") && !is_version_newer("1.0", ""));

    assert!(same_version(" 1.2 ", "1.2.0"));
    assert!(same_version("1.2.0B", "1.2.0b"));
    assert!(!same_version("1.2.a", "1.2.0"), "text is not zero when matching");
    assert!(!same_version("1.2", "1.3"));
}

#[test]
fn ini_values_are_found_by_section_and_key_without_case() {
    let text = "top = 0\n[General]\n; game_version = 9\ngame_version = 5.1.0\n[ Other ]\nGame_Version=\n";
    assert_eq!(ini_value(text, "general", "GAME_VERSION").as_deref(), Some("5.1.0"));
    assert_eq!(ini_value(text, "other", "game_version").as_deref(), Some(""));
    assert_eq!(ini_value(text, "", "top").as_deref(), Some("0"));
    assert_eq!(ini_value(text, "missing", "top"), None);
    assert_eq!(ini_entries(text).count(), 3);
}

#[test]
fn free_space_is_measured_at_the_nearest_folder_that_exists() {
    let dir = scratch("free");
    let missing = dir.join("not").join("yet").join("created");

    let probe = existing_probe_dir(&missing).expect("an existing ancestor");
    assert_eq!(
        Path::new(probe.trim_end_matches('\\')),
        dir.as_path(),
        "probed {probe}"
    );
    assert!(probe.ends_with('\\'));
    assert!(free_bytes_for(&missing).is_some());
    assert!(existing_probe_dir(Path::new("")).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
fn dacl_is_protected(dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{
        GetFileSecurityW, GetSecurityDescriptorControl, DACL_SECURITY_INFORMATION,
        SE_DACL_PROTECTED,
    };

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut needed = 0u32;
    unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    let read = unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut needed,
        )
    };
    assert_ne!(read, 0, "could not read the DACL of {}", dir.display());
    let (mut control, mut revision) = (0u16, 0u32);
    let ok = unsafe {
        GetSecurityDescriptorControl(buf.as_mut_ptr().cast(), &mut control, &mut revision)
    };
    assert_ne!(ok, 0);
    control & SE_DACL_PROTECTED != 0
}

#[test]
fn a_restricted_root_stays_fully_usable_by_this_account() {
    let dir = scratch("acl");
    let root = dir.join("Peebify Games");

    assert_eq!(create_restricted_dir(&root), Ok(true));
    #[cfg(windows)]
    assert!(dacl_is_protected(&root), "the drive root's access was inherited");
    let game = root.join("Some Game");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("data.bin"), b"x").unwrap();
    assert_eq!(std::fs::read(game.join("data.bin")).unwrap(), b"x");
    assert_eq!(create_restricted_dir(&root), Ok(false));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_preview_probe_never_leaves_a_folder_behind() {
    let dir = scratch("preview");
    let target = dir.join("Peebify Games").join("Game");
    assert_eq!(preview_writable(&target), Ok(()));
    assert!(!target.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    assert_eq!(preview_writable(&dir), Ok(()));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}
#[test]
fn a_fresh_install_creates_only_a_missing_shared_root() {
    let dir = scratch("shared-root");
    let root = dir.join("Peebify Games");

    assert!(!create_shared_root_for(&dir.join("Elsewhere").join("Game"), &root));
    assert!(!root.exists(), "a folder outside the shared root created it");

    let install = dir.join("peebify games").join("Game");
    assert!(create_shared_root_for(&install, &root));
    assert!(root.is_dir());
    assert!(!install.exists(), "the game folder is left to the install");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_shared_root_the_user_already_has_keeps_its_access() {
    let dir = scratch("shared-root-kept");
    let root = dir.join("Peebify Games");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), b"mine").unwrap();

    assert!(!create_shared_root_for(&root.join("Game"), &root));
    #[cfg(windows)]
    assert!(!dacl_is_protected(&root), "a folder Peebify did not create was tightened");
    assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"mine");

    std::fs::remove_dir_all(&dir).unwrap();
}
#[test]
fn paths_compare_without_case_slashes_or_a_trailing_separator() {
    assert!(same_path(r"D:\Games\WW\", "d:/games/ww"));
    assert!(!same_path(r"D:\Games\WW", r"E:\Games\WW"));
}

// ------------ Files the Interface May Open ------------

struct Folders {
    scratch: TempDir,
    data: PathBuf,
}

impl Folders {
    fn new(tag: &str) -> Self {
        let scratch = TempDir::new(tag);
        for rel in [
            "Peebify Launcher/launcher-config.json",
            "Peebify Launcher/logs/launcher.log",
            "Peebify Launcher/wallpaper-cache/wall.png",
        ] {
            scratch.write(rel, b"x");
        }
        let data = scratch.path().join("Peebify Launcher");
        Self { scratch, data }
    }

    fn may_open(&self, path: &Path) -> bool {
        may_open_in(path, Some(&self.data))
    }
}

#[test]
fn only_absolute_paths_below_a_drive_root_may_be_opened() {
    for path in ["", "wall.png", r"\Users\me\wall.png", "C:wall.png"] {
        assert!(!ui_may_open(Path::new(path)), "{path}");
    }
    let shape = |path: &str| may_open_in(Path::new(path), None);
    assert!(shape(r"C:\Games\wall.png"));
    assert!(shape(r"\\?\D:\Walls\night.mp4"));
    assert!(shape(r"\\server\share\caps\shot.png"));
    assert!(!shape(r"C:\"));
    assert!(!shape(r"C:\Games\..\wall.png"));
    assert!(!shape(r"C:\Games\wall.png:hidden"));
    assert!(!shape(r"C:\Games\wall.png::$DATA"));
}

#[test]
fn the_launchers_private_files_are_refused_however_spelt() {
    let f = Folders::new("ui-open-private");
    assert!(f.may_open(&f.data.join("wallpaper-cache").join("wall.png")));
    for rel in [
        "launcher-config.json",
        "launcher-config.json.tmp",
        "LAUNCHER-CONFIG.JSON",
        "launcher-config.json ",
        "api-config-cache.json",
        "api-config-cache.json.bak",
        "logs",
        "logs/launcher.log",
        r"Logs\Old\launcher.log",
        "manifest-cache/sophon/abc",
        "mods/library.json",
        "mods/library.json.tmp",
        "ui-state.json",
        "ui-state.json.corrupt-1",
    ] {
        assert!(!f.may_open(&f.data.join(rel)), "{rel}");
    }
    let verbatim = format!(r"\\?\{}", f.data.join("launcher-config.json").display());
    assert!(!f.may_open(Path::new(&verbatim)));
}

#[test]
fn a_link_into_a_private_folder_is_refused() {
    let f = Folders::new("ui-open-link");
    let link = f.scratch.path().join("link");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(f.data.join("logs"))
        .output()
        .is_ok_and(|o| o.status.success());
    if made {
        assert!(!f.may_open(&link.join("launcher.log")));
        std::fs::remove_dir(&link).unwrap();
    }
}

const PRIVATE_PATTERNS: [&str; 8] = [
    "$DATA/Peebify Launcher/launcher-config.json",
    "$DATA/Peebify Launcher/launcher-config.json.*",
    "$DATA/Peebify Launcher/api-config-cache.json",
    "$DATA/Peebify Launcher/api-config-cache.json.*",
    "$DATA/Peebify Launcher/logs/**",
    "$DATA/Peebify Launcher/mods/library.json",
    "$DATA/Peebify Launcher/mods/library.json.*",
    "$DATA/Peebify Launcher/manifest-cache/**",
];

#[test]
fn every_private_launcher_pattern_is_refused() {
    let f = Folders::new("ui-open-scope");
    for pattern in PRIVATE_PATTERNS {
        let path = pattern
            .replace("$DATA/Peebify Launcher", &f.data.to_string_lossy())
            .replace("/**", "/x.bin")
            .replace(".*", ".tmp");
        assert!(!path.contains('$'), "{pattern}");
        assert!(!f.may_open(Path::new(&path)), "{pattern} as {path}");
    }
}
