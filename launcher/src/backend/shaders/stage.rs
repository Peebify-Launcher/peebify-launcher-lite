// ------------ Shader Compiler Staging ------------
// Puts the shader compiler under the game's exe name, with the game's own D3D12 runtime beside it.
// Says why a copy Windows closed as it started never ran.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use peebify_helpers::shaders::pe;
use serde_json::Value;

use crate::backend::{library::game_profiles, system::{fs_util, host}};
use super::gpu::Caps;
use super::outcome::{Code, Failure};
use super::warm::Target;

const WARM_EXE: &str = "peebify-shader-warm.exe";
const WARM_NT_EXE: &str = "peebify-shader-warm-nt.exe";
const MAX_STAGE_PATH: usize = 240;
const STAGE_SLOTS: usize = 10;
const AGILITY_DIR: &str = "D3D12";
const AGILITY_FILES: [&str; 3] = ["D3D12Core.dll", "d3d12SDKLayers.dll", "D3D12StateObjectCompiler.dll"];
const MAX_AGILITY_BYTES: u64 = 64 * 1024 * 1024;
const EXE_OPTIONS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

// ------------ Staging The Compiler ------------
// The warm exe is copied under the game's exe name at a path mirroring the install's (AMD profiles match paths), else
// under stage/1 to stage/9 when locked; NVIDIA's segment-heap and AMD's NT-heap builds are told apart byte for byte.

// Finds the game's client exe beside its launch target, else under its install root.
pub(super) fn client_exe(root: &Path, profile: &Value) -> Option<PathBuf> {
    let name = game_profiles::client_process_name(profile);
    let (launch, _) = game_profiles::resolve_launch(root, profile);
    if let Some(dir) = launch.parent() {
        if let Some(found) = file_named(dir, name) {
            return Some(found);
        }
    }
    let dir = game_profiles::find_game_install_root(root, name, 6)?;
    file_named(&dir, name)
}

// Finds a file in a folder by name, ignoring case.
fn file_named(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
        })
}

// Returns where a staging slot puts the compiler, mirroring the install's path unless that is too long.
fn stage_path(target: &Target, slot: usize) -> PathBuf {
    let stage = match slot {
        0 => target.dir.join("stage"),
        n => target.dir.join("stage").join(n.to_string()),
    };
    let folder = target.root.file_name().map(PathBuf::from).unwrap_or_default();
    let inside = target
        .exe
        .parent()
        .and_then(|p| p.strip_prefix(&target.root).ok())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mirrored = stage.join(folder).join(inside).join(&target.exe_name);
    if mirrored.as_os_str().len() <= MAX_STAGE_PATH {
        mirrored
    } else {
        stage.join(&target.exe_name)
    }
}

// Returns the compiler exe this card needs, the NT-heap build where its caps ask for it.
pub(super) fn warm_exe(caps: Caps) -> &'static str {
    match caps.nt_heap {
        true => WARM_NT_EXE,
        false => WARM_EXE,
    }
}

// Stages the right compiler build for the game and returns where it was put.
pub(super) fn stage_warm(target: &Target) -> Result<PathBuf, Failure> {
    let missing = || Failure::new(Code::CompilerMissing, "the shader compiler is missing from this install");
    let caps = target.gpu.caps();
    let source = fs_util::resource(warm_exe(caps)).ok_or_else(missing)?;
    let twin = [WARM_EXE, WARM_NT_EXE].into_iter().find(|name| *name != warm_exe(caps));
    let twin = twin.and_then(fs_util::resource);
    let place = |staged: &Path| place(&source, staged, twin.as_deref(), caps.key_case_sensitive);
    first_staged(target, place).map_err(|e| Failure::new(Code::Prepare, e))
}

// Places the compiler in the first staging slot that takes it, moving on when one is locked.
fn first_staged(target: &Target, mut place: impl FnMut(&Path) -> std::io::Result<()>) -> Result<PathBuf, String> {
    let mut error = None;
    for slot in 0..STAGE_SLOTS {
        let staged = stage_path(target, slot);
        match place(&staged) {
            Ok(()) => {
                if let Some(e) = &error {
                    let from = staged.display();
                    log::warn!("shaders: the staged compiler couldn't be replaced ({e}), so it runs from {from}");
                }
                return Ok(staged);
            }
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    Err(format!("could not prepare the compiler: {}", error.map(|e| e.to_string()).unwrap_or_default()))
}

// Tells whether the staged folder holds the same name in a different letter case.
fn recased(staged: &Path) -> bool {
    let (Some(dir), Some(name)) = (staged.parent(), staged.file_name().map(|n| n.to_string_lossy().into_owned())) else {
        return false;
    };
    let other_case = |found: String| found != name && found.eq_ignore_ascii_case(&name);
    std::fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| other_case(e.file_name().to_string_lossy().into())))
}

// Returns a file's size and modified time, or nothing when it cannot be read.
fn stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(path).ok().map(|meta| (meta.len(), meta.modified().ok()))
}

// Copies a file into place with its modified time, skipping the copy when the staged one already matches.
fn place(source: &Path, staged: &Path, twin: Option<&Path>, case: bool) -> std::io::Result<()> {
    if case && recased(staged) {
        std::fs::remove_file(staged)?;
    }
    let made = stamp(source);
    let stamped = made.is_some() && made == stamp(staged);
    let alike = twin.is_some_and(|twin| stamp(twin) == made);
    if stamped && (!alike || std::fs::read(source).ok() == std::fs::read(staged).ok()) {
        return Ok(());
    }
    if let Some(parent) = staged.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, staged)?;
    if let (Ok(meta), Ok(file)) = (std::fs::metadata(source), std::fs::File::options().write(true).open(staged)) {
        if let Ok(modified) = meta.modified() {
            let _ = file.set_modified(modified);
        }
    }
    Ok(())
}

// ------------ Staging The Game's Direct3D 12 Runtime ------------
// A game naming its own Agility runtime in its exe's D3D12SDKVersion and D3D12SDKPath exports has it copied beside the
// compiler, with its version passed on, if the path stays inside the exe folder; otherwise the system runtime is used.

// Stages the game's own Direct3D 12 runtime beside the compiler and returns its version, or zero.
pub(super) async fn stage_agility(target: &Target, staged: &Path) -> u32 {
    if target.api != "dx12" {
        return 0;
    }
    let (exe, exe_name) = (target.exe.clone(), target.exe_name.clone());
    let dest = staged.parent().map(|p| p.join(AGILITY_DIR));
    host::spawn_blocking(move || agility_runtime(&exe, &exe_name, dest.as_deref())).await.unwrap_or(0)
}

// Copies the Agility runtime the game's exe names and returns its version, or zero for the system one.
fn agility_runtime(exe: &Path, exe_name: &str, dest: Option<&Path>) -> u32 {
    let Some(exports) = pe::Exports::read(exe) else {
        return 0;
    };
    let Some(version) = exports.u32("D3D12SDKVersion").filter(|v| *v > 0) else {
        return 0;
    };
    let sdk_path = exports.string("D3D12SDKPath");
    let (Some(exe_dir), Some(dest)) = (exe.parent(), dest) else {
        return 0;
    };
    let Some(folder) = agility_folder(exe_dir, sdk_path.as_deref(), |dir| dir.join("D3D12Core.dll").is_file()) else {
        log::info!(
            "shaders: {exe_name} ships a D3D12 runtime but its folder wasn't found, so the system runtime is used"
        );
        return 0;
    };
    match copy_agility(&folder, dest) {
        Ok(()) => version,
        Err(e) => {
            log::warn!("shaders: couldn't stage {exe_name}'s D3D12 runtime ({e}), so the system runtime is used");
            0
        }
    }
}

// Joins a relative path to the exe folder, or nothing when it would leave that folder.
fn safe_relative(exe_dir: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let bad = relative
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_) | Component::RootDir));
    (!relative.as_os_str().is_empty() && !bad).then(|| exe_dir.join(relative))
}

// Finds the folder holding the game's D3D12Core.dll, trying its named path before the usual ones.
fn agility_folder(exe_dir: &Path, sdk_path: Option<&str>, has_core: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    sdk_path
        .and_then(|path| safe_relative(exe_dir, path))
        .into_iter()
        .chain([exe_dir.join(AGILITY_DIR), exe_dir.join(AGILITY_DIR).join("x64")])
        .find(|dir| has_core(dir))
}

// Copies the Agility runtime files beside the compiler, failing without a usable D3D12Core.dll.
fn copy_agility(folder: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut staged_core = false;
    for name in AGILITY_FILES {
        let source = folder.join(name);
        match std::fs::metadata(&source) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_AGILITY_BYTES => {
                place(&source, &dest.join(name), None, false)?;
                staged_core |= name == "D3D12Core.dll";
            }
            _ => {}
        }
    }
    if staged_core {
        Ok(())
    } else {
        Err(std::io::Error::other("D3D12Core.dll is missing or too large"))
    }
}

// ------------ A Copy Closed As It Started ------------
// The copy carries the game's exe name, so Windows settings for that name apply to it and can stop it before it runs.
// The large-page setting under Image File Execution Options is the known cause, in either registry view.

// Tells whether Windows has the large-page setting on for this exe name.
fn large_pages(exe_name: &str) -> bool {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY,
    };
    let sub = peebify_helpers::common::wide(&format!(r"{EXE_OPTIONS}\{exe_name}"));
    let value = peebify_helpers::common::wide("UseLargePages");
    [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY].into_iter().any(|view| {
        let (mut on, mut size) = (0u32, std::mem::size_of::<u32>() as u32);
        let (data, kind): (*mut u32, _) = (&mut on, RRF_RT_REG_DWORD | view);
        let (key, sub, value) = (HKEY_LOCAL_MACHINE, sub.as_ptr(), value.as_ptr());
        let read = unsafe { RegGetValueW(key, sub, value, kind, std::ptr::null_mut(), data.cast(), &mut size) };
        read == 0 && on != 0
    })
}

// Builds the failure for a compiler copy Windows closed as it started, naming large pages when on.
fn closed_at_start(exe_name: &str, large_pages: bool) -> Failure {
    match large_pages {
        true => Failure::new(
            Code::LargePages,
            format!(
                "Windows closed the compiler's copy of {exe_name} as it started: the large-page setting (UseLargePages \
                 under Image File Execution Options) is on for that exe name"
            ),
        ),
        false => Failure::new(
            Code::StoppedAtStart,
            format!(
                "Windows closed the compiler's copy of {exe_name} before its code ran; a Windows setting for that exe \
                 name or a security program can do that"
            ),
        ),
    }
}

// Returns the failure for a compiler copy that ended before its code ran.
pub(super) fn start_failure(exe_name: &str) -> Failure {
    closed_at_start(exe_name, large_pages(exe_name))
}

#[cfg(test)]
mod tests {
    use crate::backend::shaders::gpu::{self, Gpu, Vendor};
    use super::*;

    fn target(root: &str, exe: &str, dir: &str) -> Target {
        Target {
            root: PathBuf::from(root),
            exe: PathBuf::from(exe),
            exe_name: "Game.exe".into(),
            api: "dx11".into(),
            gpu: Gpu {
                vendor: Vendor::Nvidia,
                name: "GPU".into(),
                luid: 1,
                ids: (0x10de, 0x2b85, 0),
                memory: 0,
                driver_id: "id".into(),
                driver_version: "1.0.0.0".into(),
            },
            dir: PathBuf::from(dir),
            ags: None,
            ray_tracing: true,
        }
    }

    #[test]
    fn amd_stages_the_nt_heap_build_and_every_other_card_the_segment_heap_one() {
        assert_eq!(warm_exe(gpu::caps(Vendor::Amd)), "peebify-shader-warm-nt.exe");
        assert_eq!(warm_exe(gpu::caps(Vendor::Nvidia)), "peebify-shader-warm.exe", "NVIDIA keeps the segment heap");
        assert_eq!(warm_exe(gpu::caps(Vendor::Intel)), "peebify-shader-warm.exe");
    }

    #[test]
    fn a_copy_staged_from_one_build_is_staged_again_from_the_other() {
        let dir = std::env::temp_dir().join(format!("peebify-stage-heap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (segment, nt, staged) = (dir.join(WARM_EXE), dir.join(WARM_NT_EXE), dir.join("Game.exe"));
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000);
        for (path, bytes) in [(&segment, b"segment"), (&nt, b"ntheap!")] {
            std::fs::write(path, bytes).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
        }
        place(&segment, &staged, Some(&nt), false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"segment");
        place(&nt, &staged, Some(&segment), true).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"ntheap!", "the same size and write time, other bytes");
        place(&segment, &staged, None, false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"ntheap!", "a runtime file is only checked by size and time");
        let later = at + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&nt).unwrap().set_modified(later).unwrap();
        std::fs::write(&staged, b"segmenX").unwrap();
        std::fs::File::options().write(true).open(&staged).unwrap().set_modified(at).unwrap();
        place(&segment, &staged, Some(&nt), false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"segmenX", "builds told apart by their stamps are never read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_compiler_is_staged_at_a_path_that_mirrors_the_install() {
        let t = target("games\\Root", "games\\Root\\bin\\Game.exe", "data\\game");
        assert_eq!(stage_path(&t, 0), Path::new("data\\game\\stage\\Root\\bin\\Game.exe"));
    }

    #[test]
    fn a_path_too_long_for_windows_falls_back_to_the_exe_name_alone() {
        let long = "x".repeat(MAX_STAGE_PATH);
        let t = target(&format!("games\\{long}"), &format!("games\\{long}\\Game.exe"), "data\\game");
        assert_eq!(stage_path(&t, 0), Path::new("data\\game\\stage\\Game.exe"));
        assert_eq!(stage_path(&t, 4), Path::new("data\\game\\stage\\4\\Game.exe"));
    }

    #[test]
    fn a_staged_copy_that_cant_be_replaced_is_staged_again_under_stage_with_the_same_tail() {
        let t = target("games\\Root", "games\\Root\\bin\\Game.exe", "data\\game");
        let held = |path: &Path| match path.starts_with("data\\game\\stage\\2") {
            true => Ok(()),
            false => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        };
        assert_eq!(first_staged(&t, held), Ok(PathBuf::from("data\\game\\stage\\2\\Root\\bin\\Game.exe")));
        let mut tried = Vec::new();
        let never = first_staged(&t, |path| {
            tried.push(path.to_path_buf());
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert!(never.is_err_and(|e| e.starts_with("could not prepare the compiler")));
        assert_eq!(tried.len(), STAGE_SLOTS);
        let mirrored = |path: &PathBuf| path.starts_with("data\\game\\stage") && path.ends_with("Root\\bin\\Game.exe");
        assert!(tried.iter().all(mirrored));
    }

    #[test]
    fn a_copy_staged_under_another_case_is_staged_again_under_the_new_one() {
        let dir = std::env::temp_dir().join(format!("peebify-stage-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("peebify-shader-warm.exe");
        std::fs::write(&source, b"warm").unwrap();
        place(&source, &dir.join("client-win64-shipping.exe"), None, true).unwrap();
        assert!(!recased(&dir.join("client-win64-shipping.exe")));
        assert!(recased(&dir.join("Client-Win64-Shipping.exe")));
        place(&source, &dir.join("Client-Win64-Shipping.exe"), None, true).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into()).collect();
        assert!(names.contains(&"Client-Win64-Shipping.exe".to_string()), "{names:?}");
        assert!(!names.contains(&"client-win64-shipping.exe".to_string()), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_agility_folder_takes_a_safe_relative_path_then_falls_back_in_order() {
        let exe = Path::new("C:\\Games\\WuWa\\Client\\Binaries\\Win64");
        let all = |_: &Path| true;
        assert_eq!(
            agility_folder(exe, Some(".\\D3D12\\"), all),
            Some(exe.join("D3D12")),
            "the exe's own relative path wins when its folder has the core"
        );
        assert_eq!(agility_folder(exe, Some("C:\\elsewhere"), all), Some(exe.join("D3D12")), "an absolute path is refused");
        assert_eq!(agility_folder(exe, Some("..\\..\\steal"), all), Some(exe.join("D3D12")), "a parent escape is refused");
        assert_eq!(agility_folder(exe, None, |dir| dir.ends_with("x64")), Some(exe.join("D3D12").join("x64")));
        assert_eq!(agility_folder(exe, Some("..\\no"), |_| false), None, "no folder holds the core");
        assert_eq!(safe_relative(exe, "sub\\D3D12"), Some(exe.join("sub").join("D3D12")));
        assert_eq!(safe_relative(exe, ""), None);
    }

    #[test]
    fn a_copy_closed_as_it_started_has_its_own_failure_and_names_the_large_page_setting_when_it_is_on() {
        let plain = closed_at_start("Game.exe", false);
        assert_eq!(plain.code, Code::StoppedAtStart);
        assert!(plain.detail.starts_with("Windows closed the compiler's copy of Game.exe before its code ran"));
        let pages = closed_at_start("Game.exe", true);
        assert_eq!(pages.code, Code::LargePages);
        assert!(pages.detail.contains("UseLargePages"), "{}", pages.detail);
        assert!(!large_pages("peebify-no-such-game.exe"), "an exe name without the setting");
        assert_eq!(start_failure("peebify-no-such-game.exe").code, Code::StoppedAtStart);
    }
}
