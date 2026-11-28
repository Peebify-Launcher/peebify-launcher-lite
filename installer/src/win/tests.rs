// ------------ Windows Helpers Tests ------------
// Processes in our session, files in use, named events, when the GPU tool runs and its disk cleanup names, and
// file versions and image paths.

use super::*;

#[test]
fn only_processes_in_our_session_count() {
    assert!(in_own_session(Some(1), Some(1)));
    assert!(!in_own_session(Some(1), Some(2)));
    assert!(!in_own_session(Some(1), None));
    assert!(in_own_session(None, Some(2)));
    assert!(in_own_session(None, None));
}

#[test]
fn file_in_use_sees_a_held_file_only() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = create_run_dir("peebify-win-test").unwrap();
    let path = dir.join("hook.dll");
    assert!(!file_in_use(&path));
    std::fs::write(&path, b"MZ").unwrap();
    assert!(!file_in_use(&path));
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0)
        .open(&path)
        .unwrap();
    assert!(file_in_use(&path));
    drop(hold);
    assert!(!file_in_use(&path));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn mapped_image_counts_as_in_use() {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{
        LoadLibraryExW, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
    };
    let dir = create_run_dir("peebify-win-test").unwrap();
    let path = dir.join("hook.dll");
    std::fs::copy(system32_dir().join("version.dll"), &path).unwrap();
    let module = unsafe {
        LoadLibraryExW(
            &HSTRING::from(path.as_os_str()),
            None,
            LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
    }
    .unwrap();
    assert!(file_in_use(&path));
    unsafe { FreeLibrary(module) }.unwrap();
    assert!(!file_in_use(&path));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_named_event_is_seen_once_set() {
    let name = format!(r"Local\PeebifyTestEvent{}", std::process::id());
    let waiting = NamedEvent::unset(&name).expect("event");
    assert!(!waiting.is_set());
    let _set = NamedEvent::signal(&name).expect("event");
    assert!(waiting.is_set());
    drop(NamedEvent::unset(&name));
    assert!(!waiting.is_set());
}

#[test]
fn the_gpu_tool_runs_only_when_its_saved_setting_is_there() {
    let dir = Path::new(r"D:\Games\Peebify Launcher");
    let tool = dir.join(consts::RESOURCES_DIR_NAME).join(GPU_TOOL_NAME);
    let present = |path: &Path| path == tool;
    assert_eq!(cleanup_restore_tool(Some(1), false, false, dir, present), Some(tool.clone()));
    assert_eq!(cleanup_restore_tool(Some(0), false, false, dir, present), Some(tool.clone()));
    assert_eq!(cleanup_restore_tool(Some(u32::MAX), false, true, dir, present), Some(tool.clone()));
    assert_eq!(cleanup_restore_tool(None, false, false, dir, present), None);
    assert_eq!(cleanup_restore_tool(Some(1), false, false, dir, |_| false), None);
    assert_eq!(cleanup_restore_tool(None, false, false, dir, |_| true), None);
}

#[test]
fn a_silent_uninstall_runs_the_gpu_tool_only_when_no_prompt_can_appear() {
    let dir = Path::new(r"D:\Games\Peebify Launcher");
    let tool = dir.join(consts::RESOURCES_DIR_NAME).join(GPU_TOOL_NAME);
    assert_eq!(cleanup_restore_tool(Some(1), true, false, dir, |_| true), None);
    assert_eq!(cleanup_restore_tool(Some(1), true, true, dir, |_| true), Some(tool));
    assert_eq!(cleanup_restore_tool(None, true, true, dir, |_| true), None);
    assert_eq!(cleanup_restore_tool(Some(1), true, true, dir, |_| false), None);
}

#[test]
fn the_disk_cleanup_names_match_the_gpu_tool() {
    let tool = include_str!("../../../helpers/src/bin/gpu.rs");
    assert!(tool.contains(&format!("const CLEANUP_HANDLER: &str = r\"{CLEANUP_HANDLER_KEY}\";")));
    assert!(tool.contains(&format!("const SAVED: &str = \"{CLEANUP_SAVED_VALUE}\";")));
    assert!(tool.contains("(\"--d3dscache-cleanup\", Some(value))") && tool.contains("\"allow\" => Some(false)"));
    assert!(tool.contains("(\"--result\", Some(path))"));
    assert!(consts::HELPER_BINARIES.contains(&GPU_TOOL_NAME));
}

#[test]
fn file_version_reads_a_system_dll() {
    let (major, _, _) = file_version(&system32_dir().join("kernel32.dll")).expect("version");
    assert!(major >= 6);
    assert!(file_version(&system32_dir().join("no-such-file.dll")).is_none());
}

#[test]
fn own_process_session_and_image_path_resolve() {
    let pid = std::process::id();
    assert!(session_of(pid).is_some());
    let image = process_image_path(pid).expect("image path");
    let expected = std::env::current_exe().unwrap();
    assert!(image
        .file_name()
        .unwrap()
        .eq_ignore_ascii_case(expected.file_name().unwrap()));
}
