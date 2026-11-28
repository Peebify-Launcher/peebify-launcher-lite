// ------------ Driver Shader Cache Tests ------------
// Each vendor's file names and keys, bytes in use, what a compile added, trimmed, lost and remade caches, the limits,
// and what an item takes.

use std::io::Write;
use super::*;
use super::amd_key::{candidates, evidence, keys_by_case, launched_name, name_key, project_name, reaches, staging_name};

const MIB: u64 = 1 << 20;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-cache-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn nvph(dir: &Path, name: &str, used: u64, len: u64) {
    let mut bytes = vec![0u8; len as usize];
    bytes[..4].copy_from_slice(NVPH_MAGIC);
    bytes[8..16].copy_from_slice(&used.to_le_bytes());
    std::fs::File::create(dir.join(name)).unwrap().write_all(&bytes).unwrap();
}

fn keys(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|k| k.to_string()).collect()
}

const A: &str = "0f6da91d1a2b3c4d.nvph";
const B: &str = "0f6ea91d1a2b3c4d.nvph";
const OTHER: &str = "0f6da91d99999999.nvph";

fn compiled(dir: &Path, learned: &[&str]) -> GameState {
    let mut state = GameState { cache_bytes: Some(MIB), ..GameState::default() };
    record(&mut state, &list(dir, Folder::Nvidia).unwrap(), &keys(learned), 0, crate::backend::now_ms() + 1_000);
    state
}

fn nvidia() -> Caps {
    gpu::caps(Vendor::Nvidia)
}

fn loss_in(dir: &Path, state: &GameState) -> Option<CacheLoss> {
    loss(state, nvidia(), None, list(dir, Folder::Nvidia).as_ref(), 0)
}

#[test]
fn nvidias_file_names_give_the_key_from_the_exe_name_in_lower_case() {
    assert_eq!(nvidia_key("0f6da91d1A2B3C4D.nvph").as_deref(), Some("1a2b3c4d"));
    assert_eq!(nvidia_key("0F6DA91D1a2b3c4d.NVPH").as_deref(), Some("1a2b3c4d"), "case doesn't matter");
    assert_eq!(nvidia_key(A), nvidia_key(B), "the driver's own digits don't change the key");
    assert_eq!(nvidia_key("0f6da91d1a2b3c4.nvph"), None, "20 characters");
    assert_eq!(nvidia_key("0f6da91d1a2b3c4dd.nvph"), None, "22 characters");
    assert_eq!(nvidia_key("0f6da91d1a2b3c4g.nvph"), None, "not hex");
    assert_eq!(nvidia_key("0f6da91d1a2b3c4d.nvpx"), None);
    assert_eq!(nvidia_key("0f6da91d1a2b3c4d_nvph"), None);
    assert_eq!(nvidia_key("é0f6da91d1a2b3c.nvph"), None, "not ASCII");
}

#[test]
fn the_bytes_in_use_come_from_a_header_that_makes_sense() {
    let dir = temp_dir("header");
    nvph(&dir, A, 4_000, 4_096);
    assert_eq!(used_bytes(&dir.join(A), 4_096), Some(Some(4_000)));
    nvph(&dir, A, 0, 4_096);
    assert_eq!(used_bytes(&dir.join(A), 4_096), Some(None), "nothing in use");
    nvph(&dir, A, 5_000, 4_096);
    assert_eq!(used_bytes(&dir.join(A), 4_096), Some(None), "more than the file holds");
    std::fs::write(dir.join(A), [b'x'; 64]).unwrap();
    assert_eq!(used_bytes(&dir.join(A), 64), Some(None), "another magic");
    std::fs::write(dir.join(A), b"nvph").unwrap();
    assert_eq!(used_bytes(&dir.join(A), 4), None, "too short to read");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_another_process_holds_counts_its_last_known_bytes_in_use_never_its_length() {
    assert_eq!(used_or_known(Some(Some(4_000)), Some(1_000), 8_192), Some(4_000), "a header read wins");
    assert_eq!(used_or_known(Some(None), Some(1_000), 8_192), None, "a readable header that holds nothing");
    assert_eq!(used_or_known(None, Some(1_000), 8_192), Some(1_000), "held: the last figure read");
    assert_eq!(used_or_known(None, Some(9_000), 8_192), None, "a figure past the file is another file's");
    let dir = temp_dir("held");
    nvph(&dir, A, 4_000, 8_192);
    let size = |dir: &Path| list(dir, Folder::Nvidia).unwrap().files[A].size();
    assert_eq!(size(&dir), 4_000);
    let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(dir.join(A)).unwrap();
    assert_eq!(size(&dir), 4_000, "the driver holds it open unshared");
    drop(held);
    let saved = WarmedFile { name: A.into(), len: 8_192, used: Some(3_000), created_ms: 0, id: None };
    let unread = CacheFile { len: 8_192, used: None, created_ms: 0, id: None };
    assert_eq!(size_with(&unread, Some(&saved)), 3_000, "nothing read this run: the saved figure");
    assert_eq!(size_with(&unread, None), 8_192);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_compile_adds_what_its_own_files_grew_by_and_a_new_file_counts_from_nothing() {
    let file = |len, used| CacheFile { len, used, created_ms: 0, id: None };
    let before = Listing {
        folder: Some(Folder::Nvidia),
        files: [(A.to_string(), file(4_096, Some(1_000)))].into_iter().collect(),
        total: 10_000,
        ..Listing::default()
    };
    let after = Listing {
        folder: Some(Folder::Nvidia),
        files: [
            (A.to_string(), file(4_096, Some(3_500))),
            (OTHER.to_string(), file(4_096, Some(4_000))),
            ("0f6da91d55555555.nvph".to_string(), file(65_536, None)),
        ]
        .into_iter()
        .collect(),
        total: 90_000,
        ..Listing::default()
    };
    assert_eq!(growth(&before, &after, &keys(&["1a2b3c4d"])), 2_500);
    assert_eq!(growth(&before, &after, &keys(&["1a2b3c4d", "55555555"])), 2_500 + 65_536, "a new file, length alone");
    assert_eq!(growth(&before, &after, &BTreeSet::new()), 80_000, "no key learned: the folder's growth");
    assert_eq!(growth(&after, &before, &keys(&["1a2b3c4d"])), 0, "a file that shrank adds nothing");
}

#[test]
fn the_listing_skips_links_and_other_files_and_an_unlistable_folder_gives_none() {
    let dir = temp_dir("listing");
    nvph(&dir, A, 1_000, 4_096);
    std::fs::write(dir.join("notes.txt"), b"12345").unwrap();
    std::fs::create_dir(dir.join("sub")).unwrap();
    let listing = list(&dir, Folder::Nvidia).unwrap();
    assert_eq!(listing.total, 4_096 + 5);
    assert_eq!(listing.files.len(), 1);
    assert_eq!(listing.files[A].used, Some(1_000));
    assert!(list(&dir.join("missing"), Folder::Nvidia).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_complete_compile_keeps_its_keys_and_files_and_a_new_exe_name_forgets_the_keys() {
    let dir = temp_dir("record");
    nvph(&dir, A, 1_000, 4_096);
    nvph(&dir, OTHER, 1_000, 4_096);
    let mut state = GameState { exe: "Game.exe".into(), ..GameState::default() };
    record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &keys(&["1a2b3c4d"]), 0, 7);
    assert_eq!(state.cache_keys, keys(&["1a2b3c4d"]));
    assert_eq!(state.warmed_files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec![A]);
    assert_eq!((state.warmed_files[0].used, state.warmed_at_ms), (Some(1_000), Some(7)));
    record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &BTreeSet::new(), 0, 8);
    assert_eq!(state.warmed_files.len(), 1, "a warm that learned no key keeps the game's keys");
    keep_keys(&mut state, "GAME.EXE", "", nvidia());
    assert!(!state.cache_keys.is_empty(), "NVIDIA's key ignores the exe name's case");
    let mut cleared = crate::backend::shaders::status::cleared_state(state.clone()).unwrap();
    keep_keys(&mut cleared, "Game.exe", "Client", nvidia());
    assert_eq!(cleared.cache_keys, keys(&["1a2b3c4d"]), "Clear keeps the keys for the next compile");
    let mut registered = state.clone();
    keep_keys(&mut registered, "Game.exe", "Client", nvidia());
    assert!(registered.cache_keys.is_empty(), "the keys of a plain compile aren't those of an AGS app's");
    keep_keys(&mut state, "Other.exe", "", nvidia());
    assert!(state.cache_keys.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_game_whose_files_are_all_gone_or_partly_gone_or_made_again_says_so() {
    let dir = temp_dir("gone");
    nvph(&dir, A, 61_440, 65_536);
    nvph(&dir, B, 1_000, 4_096);
    let state = compiled(&dir, &["1a2b3c4d"]);
    assert_eq!(state.warmed_files.len(), 2);
    assert_eq!(loss_in(&dir, &state), None, "all there");
    std::fs::remove_file(dir.join(B)).unwrap();
    assert_eq!(loss_in(&dir, &state), Some(CacheLoss::PartGone), "one file missing");
    std::fs::remove_file(dir.join(A)).unwrap();
    nvph(&dir, OTHER, 1_000, 4_096);
    assert_eq!(loss_in(&dir, &state), Some(CacheLoss::Gone), "another game's file doesn't count");
    nvph(&dir, A, 61_440, 65_536);
    nvph(&dir, B, 1_000, 4_096);
    let made_again = GameState { warmed_at_ms: Some(state.warmed_files[0].created_ms - 1), ..state.clone() };
    assert_eq!(loss_in(&dir, &made_again), Some(CacheLoss::PartGone), "made again after the compile");
    assert_eq!(loss(&state, nvidia(), None, None, 0), None, "a folder that can't be listed says nothing");
    assert_eq!(loss_in(&dir, &GameState::default()), None, "nothing recorded");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_quarter_less_in_use_is_trimmed_and_a_grown_or_unreadable_file_is_not() {
    let dir = temp_dir("trimmed");
    nvph(&dir, A, 61_440, 65_536);
    let state = compiled(&dir, &["1a2b3c4d"]);
    nvph(&dir, A, 34_816, 65_536);
    assert_eq!(loss_in(&dir, &state), Some(CacheLoss::PartGone), "61,440 to 34,816 bytes");
    nvph(&dir, A, 36_864, 65_536);
    let state = compiled(&dir, &["1a2b3c4d"]);
    nvph(&dir, A, 31_949, 65_536);
    assert_eq!(loss_in(&dir, &state), None, "36,864 to 31,949 is less than a quarter");
    nvph(&dir, A, 65_000, 65_536);
    assert_eq!(loss_in(&dir, &state), None, "a file that grew is fine");
    nvph(&dir, A, 1_000, 65_536);
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(A)).unwrap();
    assert_eq!(loss_in(&dir, &state), None, "a header held by the driver is unknown, not trimmed");
    drop(held);
    let unread = GameState {
        warmed_files: vec![WarmedFile { used: None, ..state.warmed_files[0].clone() }],
        ..state.clone()
    };
    assert_eq!(loss_in(&dir, &unread), None, "no bytes in use recorded: the same length is fine");
    nvph(&dir, A, 1_000, 4_096);
    assert_eq!(loss_in(&dir, &unread), Some(CacheLoss::PartGone), "and a shorter file is trimmed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_game_that_needs_more_than_the_limit_is_over_it_and_an_unlimited_or_unread_limit_never_is() {
    let dir = temp_dir("limit");
    nvph(&dir, A, 1_000, 4_096);
    let state = GameState { cache_bytes: Some(20 * MIB), ..compiled(&dir, &["1a2b3c4d"]) };
    std::fs::remove_file(dir.join(A)).unwrap();
    nvph(&dir, OTHER, 1_000, 4_096);
    let listing = list(&dir, Folder::Nvidia);
    let with = |raw: u32| loss(&state, nvidia(), Some(Limit { raw, is_default: false }), listing.as_ref(), 0);
    assert_eq!(with(10), Some(CacheLoss::OverLimit));
    assert_eq!(with(20), Some(CacheLoss::OverLimit), "exactly the limit");
    assert_eq!(with(100), Some(CacheLoss::Gone));
    assert_eq!(with(peebify_helpers::shaders::nvapi::UNLIMITED), Some(CacheLoss::Gone));
    assert_eq!(with(0), Some(CacheLoss::Gone), "a cache turned off holds compiles instead");
    assert_eq!(loss(&state, nvidia(), None, listing.as_ref(), 0), Some(CacheLoss::Gone), "a limit that can't be read");
    let fixed = Caps { cache_limit_settable: false, ..nvidia() };
    assert_eq!(loss(&state, fixed, Some(Limit { raw: 10, is_default: false }), listing.as_ref(), 0), Some(CacheLoss::Gone));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_driver_wins_over_files_that_are_gone() {
    let file = WarmedFile { name: A.into(), len: 4_096, used: Some(1_000), created_ms: 0, id: None };
    let state = GameState { driver: "d".into(), warmed_files: vec![file], warmed_at_ms: Some(1), ..GameState::default() };
    let gpu = Gpu {
        vendor: Vendor::Nvidia,
        name: String::new(),
        luid: 0,
        ids: (0x10de, 0, 0),
        memory: 0,
        driver_id: "e".into(),
        driver_version: String::new(),
    };
    let dir = Path::new("data");
    assert_eq!(cache_loss("bd2", dir, &state, &gpu), None, "everything is pending for the new driver already");
    assert_eq!(cache_loss("bd2", dir, &GameState { warmed_files: Vec::new(), ..state }, &gpu), None);
}

#[test]
fn a_lost_cache_starts_over_and_one_over_the_limit_only_when_someone_asks() {
    assert!(starts_over(CacheLoss::Gone, false) && starts_over(CacheLoss::PartGone, false));
    assert!(!starts_over(CacheLoss::OverLimit, false), "no background compile loop");
    assert!(starts_over(CacheLoss::OverLimit, true));
    assert!(CacheLoss::Gone.lost() && CacheLoss::PartGone.lost() && !CacheLoss::OverLimit.lost());
    assert!(!starts_over(CacheLoss::Full, false) && starts_over(CacheLoss::Full, true), "a full AMD cache too");
    assert!(starts_over(CacheLoss::Missed, false), "a compile that missed the game's key starts over");
    assert_eq!((CacheLoss::Full.code(), CacheLoss::Missed.code()), ("full", "missed"));
    assert_eq!((CacheLoss::Gone.code(), CacheLoss::PartGone.code(), CacheLoss::OverLimit.code()), ("gone", "partGone", "overLimit"));
}

#[test]
fn an_item_takes_the_measured_bytes_else_the_profiles_else_the_vendors() {
    assert_eq!(bytes_per_item(Some(30_000), Some(46_700), nvidia()), 30_000, "a measured figure wins");
    assert_eq!(bytes_per_item(None, Some(46_700), nvidia()), 46_700);
    assert_eq!(bytes_per_item(None, None, nvidia()), 24_576);
}

#[test]
fn the_bytes_an_item_takes_are_measured_from_a_thousand_items_and_kept_through_a_small_compile() {
    let file = |used, len| WarmedFile { name: A.into(), len, used, created_ms: 0, id: None };
    assert_eq!(item_bytes(&[file(Some(3_000_000), 4_194_304), file(Some(1_500_000), 2_097_152)], 1_500), Some(3_000));
    assert_eq!(item_bytes(&[file(None, 3_000_000)], 1_000), Some(3_000), "the length when the header can't be read");
    assert_eq!(item_bytes(&[file(Some(3_000_000), 4_194_304)], 999), None, "too few items to tell");
    assert_eq!(item_bytes(&[], 5_000), None);
    let dir = temp_dir("per-item");
    nvph(&dir, A, 1_500_000, 2_097_152);
    nvph(&dir, OTHER, 1_000_000, 2_097_152);
    let mut state = GameState::default();
    record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &keys(&["1a2b3c4d"]), 1_500, 1);
    assert_eq!(state.bytes_per_item, Some(1_000), "the game's own files over its items");
    record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &BTreeSet::new(), 10, 2);
    assert_eq!(state.bytes_per_item, Some(1_000), "a small compile keeps the figure");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_games_cache_is_its_items_at_the_bytes_each_and_a_compile_adds_what_is_pending() {
    let size = sized(Some(5), 40_000, 1_000, 250, None);
    let want = CacheSize { bytes: Some(5), estimate: Some(40_000_000), growth: Some(10_000_000), capped: false };
    assert_eq!(size, want);
    assert_eq!(sized(None, 40_000, 1_000, 0, None).growth, Some(0), "a compiled game queued again adds nothing");
    assert_eq!(sized(None, 40_000, 1_000, 0, Some(90_000_000)).estimate, Some(90_000_000), "what is on disk, when more");
    assert_eq!(sized(None, 40_000, 1_000, 0, Some(1)).estimate, Some(40_000_000));
    assert_eq!(sized(None, 40_000, 0, 0, None).estimate, None, "nothing planned or recorded");
}

#[test]
fn a_loss_is_logged_once_per_change() {
    let mut seen = HashMap::new();
    assert!(changed(&mut seen, "wuwa", Some(CacheLoss::PartGone)));
    assert!(!changed(&mut seen, "wuwa", Some(CacheLoss::PartGone)));
    assert!(changed(&mut seen, "bd2", Some(CacheLoss::PartGone)), "per game");
    assert!(changed(&mut seen, "wuwa", Some(CacheLoss::Gone)));
    assert!(changed(&mut seen, "wuwa", None));
    assert!(!changed(&mut seen, "wuwa", None));
    assert!(changed(&mut seen, "wuwa", Some(CacheLoss::Gone)), "lost again after a compile");
}

#[test]
fn a_cache_turned_off_or_a_folder_that_cant_be_reached_holds_compiles() {
    let limit = |raw| Some(Limit { raw, is_default: false });
    assert_eq!(cache_block(nvidia(), limit(0), false), Err(Unsupported::CacheOff));
    assert_eq!(cache_block(nvidia(), limit(peebify_helpers::shaders::nvapi::UNLIMITED), false), Ok(()));
    assert_eq!(cache_block(nvidia(), limit(4096), false), Ok(()));
    assert_eq!(cache_block(nvidia(), None, false), Ok(()), "a limit that can't be read never holds them");
    assert_eq!(cache_block(nvidia(), None, true), Err(Unsupported::CacheMissing));
    assert_eq!(cache_block(nvidia(), limit(0), true), Err(Unsupported::CacheMissing));
    assert_eq!(cache_block(gpu::caps(Vendor::Amd), limit(0), false), Ok(()));
    assert_eq!((Unsupported::CacheOff.code(), Unsupported::CacheMissing.code()), ("cacheOff", "cacheMissing"));
    assert_eq!(cache_block(gpu::caps(Vendor::Intel), limit(0), false), Ok(()), "Intel's cache has no setting");
    assert_eq!(cache_dir(Vendor::Other), None);
}

fn amd() -> Caps {
    gpu::caps(Vendor::Amd)
}

fn parc(dir: &Path, name: &str, len: usize) {
    std::fs::write(dir.join(name), vec![0u8; len]).unwrap();
}

const P1: &str = "2fa1c3d4.1.3.a0b1.0.parc";
const P2: &str = "2fa1c3d4.1.3.a0b1.1.PARC";
const POTHER: &str = "11111111.1.3.a0b1.0.parc";

fn amd_compiled(dir: &Path, learned: &[&str]) -> GameState {
    let mut state = GameState { api: "dx12".into(), ..GameState::default() };
    record(&mut state, &list(dir, Folder::AmdD3d12).unwrap(), &keys(learned), 0, crate::backend::now_ms() + 1_000);
    state
}

#[test]
fn amds_file_names_give_the_app_key_of_their_folder() {
    assert_eq!(amd_key(P1, true).as_deref(), Some("dxc:2fa1c3d4"));
    assert_eq!(amd_key(P2, true).as_deref(), Some("dxc:2fa1c3d4"), "'parc' in any case");
    assert_eq!(amd_key("A.1.3.a0b1.12.parc", true).as_deref(), Some("dxc:0000000a"), "upper-case hex");
    assert_eq!(amd_key("1a2b3c4d5e6f7a8b.1.3.a0b1.0.parc", false).as_deref(), Some("dx:1a2b3c4d5e6f7a8b"));
    assert_eq!(amd_key("1a2b3c4d5.1.3.a0b1.0.parc", true), None, "a 64-bit Direct3D 12 id");
    assert_eq!(amd_key("1a2b3c4d5.1.3.a0b1.0.parc", false).as_deref(), Some("dx:00000001a2b3c4d5"));
    assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.0.7.parc", true), None, "7 parts");
    assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.parc", true), None, "5 parts");
    assert_eq!(amd_key("2fa1c3dg.1.3.a0b1.0.parc", true), None, "not hex");
    assert_eq!(amd_key("02fa1c3d.1.3.a0b1.0.parc", true), None, "a leading zero");
    assert_eq!(amd_key("2fa1c3d4.0.3.a0b1.0.parc", true).as_deref(), Some("dxc:2fa1c3d4"), "a lone zero");
    assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.x.parc", true), None, "the slot is decimal");
    assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.0.bin", true), None);
    assert_eq!(amd_key("12345678123456789.1.3.a0b1.0.parc", false), None, "17 digits");
    assert_eq!(amd_key("0f6da91d1a2b3c4d.nvph", true), None);
    assert_eq!(nvidia_key(P1), None);
}

#[test]
fn the_folder_follows_the_vendor_and_the_graphics_api() {
    assert_eq!(folder(Vendor::Nvidia, "dx11"), Some(Folder::Nvidia));
    assert_eq!(folder(Vendor::Nvidia, "dx12"), Some(Folder::Nvidia));
    assert_eq!(folder(Vendor::Amd, "dx12"), Some(Folder::AmdD3d12));
    assert_eq!(folder(Vendor::Amd, "dx11"), Some(Folder::AmdD3d11));
    assert_eq!(folder(Vendor::Amd, ""), Some(Folder::AmdD3d12));
    assert_eq!(folder(Vendor::Other, "dx11"), None);
    assert!(Folder::AmdD3d12.path().is_some_and(|dir| dir.ends_with("AMD\\DxcCache")));
    assert!(Folder::AmdD3d11.path().is_some_and(|dir| dir.ends_with("AMD\\DxCache")));
    assert_eq!(cache_dir(Vendor::Amd), Folder::AmdD3d12.path(), "DxcCache carries the fixed cap");
    assert_eq!(cache_dir(Vendor::Nvidia), Folder::Nvidia.path());
}

#[test]
fn amds_cache_is_full_from_90_percent_of_its_fixed_cap() {
    let cap = 16u64 << 30;
    let at = (cap * 9).div_ceil(10);
    assert!(full(amd(), at), "exactly 90%");
    assert!(!full(amd(), at - 1), "1 byte under");
    assert!(full(amd(), cap));
    assert!(!full(nvidia(), u64::MAX), "NVIDIA has no fixed cap");
    assert!(evicts(amd(), Vendor::Amd, "dx12"), "DxcCache carries the cap");
    assert!(!evicts(amd(), Vendor::Amd, "dx11"), "DxCache has none");
    assert!(!evicts(nvidia(), Vendor::Nvidia, "dx12") && !evicts(nvidia(), Vendor::Nvidia, "dx11"));
}

#[test]
fn an_amd_listing_counts_subfolders_reads_file_ids_and_never_a_header() {
    let dir = temp_dir("amd-listing");
    parc(&dir, P1, 4_096);
    std::fs::create_dir_all(dir.join("sub").join("deeper")).unwrap();
    std::fs::write(dir.join("sub").join("deeper").join("x.bin"), [0u8; 100]).unwrap();
    let listing = list(&dir, Folder::AmdD3d12).unwrap();
    assert_eq!(listing.total, 4_196);
    assert_eq!(listing.files[P1].used, None);
    assert!(listing.files[P1].id.is_some(), "the NTFS file id");
    assert_eq!(list(&dir, Folder::Nvidia).unwrap().total, 4_096, "NVIDIA's folder stays one level");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_amd_game_whose_files_are_missing_or_made_again_is_trimmed() {
    let dir = temp_dir("amd-gone");
    parc(&dir, P1, 4_096);
    parc(&dir, P2, 8_192);
    let state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
    assert_eq!(state.warmed_files.len(), 2);
    let check = |state: &GameState| loss(state, amd(), None, list(&dir, Folder::AmdD3d12).as_ref(), 0);
    assert_eq!(check(&state), None, "all there");
    std::fs::remove_file(dir.join(P2)).unwrap();
    assert_eq!(check(&state), Some(CacheLoss::PartGone), "one file missing");
    std::fs::remove_file(dir.join(P1)).unwrap();
    parc(&dir, POTHER, 4_096);
    assert_eq!(check(&state), Some(CacheLoss::Gone), "another app's file doesn't count");
    parc(&dir, P1, 4_096);
    parc(&dir, P2, 8_192);
    let mut again = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
    again.warmed_at_ms = Some(0);
    assert_eq!(check(&again), None, "the same files, whatever their creation time");
    again.warmed_files[0].id = again.warmed_files[0].id.map(|(volume, index)| (volume, index + 1));
    assert_eq!(check(&again), Some(CacheLoss::PartGone), "a file id that changed was made again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_restored_or_copied_back_after_the_compile_is_not_made_again_unless_written_since() {
    let was = |name: &str, id| WarmedFile { name: name.into(), len: 4_096, used: Some(1_000), created_ms: 5, id };
    let state = |file| GameState { warmed_files: vec![file], warmed_at_ms: Some(10_000), ..GameState::default() };
    let listed = |folder, name: &str, id, written: Option<i64>| Listing {
        folder: Some(folder),
        files: [(name.to_string(), CacheFile { len: 4_096, used: Some(1_000), created_ms: 50_000, id })].into(),
        written_ms: written.map(|written| (name.to_string(), written)).into_iter().collect(),
        total: 4_096,
    };
    let on_nvidia = |written| {
        let listing = listed(Folder::Nvidia, A, None, written);
        loss(&state(was(A, None)), nvidia(), None, Some(&listing), 0)
    };
    assert_eq!(on_nvidia(Some(20_000)), None, "created after the compile, last written before that");
    assert_eq!(on_nvidia(Some(60_000)), Some(CacheLoss::PartGone), "made again, then written");
    assert_eq!(on_nvidia(None), Some(CacheLoss::PartGone), "no write time read");
    let on_amd = |written| {
        let listing = listed(Folder::AmdD3d12, P1, Some((1, 2)), written);
        loss(&state(was(P1, Some((1, 1)))), amd(), None, Some(&listing), 0)
    };
    assert_eq!(on_amd(Some(20_000)), None, "a copy gets a new file id too");
    assert_eq!(on_amd(Some(60_000)), Some(CacheLoss::PartGone));
}

#[test]
fn a_games_own_shader_cache_is_found_by_name_under_a_top_folders_saved_and_never_through_a_link() {
    let dir = temp_dir("own-cache");
    let pso = dir.join("Client").join("Saved").join("PSO");
    std::fs::create_dir_all(pso.join("OnLoad")).unwrap();
    std::fs::write(pso.join("OnLoad").join("Client_PCD3D_SM6.upipelinecache"), b"x").unwrap();
    std::fs::write(dir.join("D3DDriverByteCodeBlob_x.ushaderprecache"), b"x").unwrap();
    assert!(!keeps_own_cache(&dir), "one in the install folder itself, or a pipeline cache alone");
    std::fs::create_dir_all(pso.join("D3D12")).unwrap();
    std::fs::write(pso.join("D3D12").join("D3DDriverByteCodeBlob_V4318_B3.7_C0.ushaderprecache"), b"x").unwrap();
    assert!(keeps_own_cache(&dir));
    let linked = temp_dir("own-cache-link");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(linked.join("Client"))
        .arg(dir.join("Client"))
        .output()
        .is_ok_and(|out| out.status.success());
    if made {
        assert!(!keeps_own_cache(&linked), "behind a junction");
    }
    let _ = std::fs::remove_dir_all(&linked);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_full_amd_cache_turns_a_trim_into_full_and_keeps_what_is_compiled() {
    let dir = temp_dir("amd-full");
    parc(&dir, P1, 4_096);
    parc(&dir, P2, 4_096);
    let state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
    std::fs::remove_file(dir.join(P2)).unwrap();
    let listing = list(&dir, Folder::AmdD3d12);
    let cap = 16u64 << 30;
    assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap - 1), Some(CacheLoss::Full));
    assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap / 2), Some(CacheLoss::PartGone));
    assert!(!CacheLoss::Full.lost(), "its compiled set isn't reset, so nothing new is pending");
    std::fs::remove_file(dir.join(P1)).unwrap();
    let listing = list(&dir, Folder::AmdD3d12);
    assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap), Some(CacheLoss::Full), "all gone, but full");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_that_saw_the_games_earlier_files_vanish_lost_them() {
    let file = CacheFile { len: 4_096, used: None, created_ms: 0, id: None };
    let listed = |names: &[&str]| Listing {
        folder: Some(Folder::AmdD3d12),
        files: names.iter().map(|name| (name.to_string(), file)).collect(),
        ..Listing::default()
    };
    let game = keys(&["dxc:2fa1c3d4"]);
    assert!(evicted(&listed(&[P1, P2]), &listed(&[P2]), &game));
    assert!(!evicted(&listed(&[P1, POTHER]), &listed(&[P1]), &game), "another app's file");
    assert!(!evicted(&listed(&[P1, POTHER]), &listed(&[P1]), &BTreeSet::new()), "no key known: no file is the game's");
    assert!(!evicted(&listed(&[P1]), &listed(&[P1, P2]), &game));
    assert!(!evicted(&listed(&[P1]), &Listing::default(), &game), "a folder that couldn't be listed");
}

#[test]
fn amds_key_is_fnv_1a_over_the_utf16_name_and_tells_case_apart() {
    assert_eq!(name_key("selftest.exe"), "dxc:207c35a9");
    assert_eq!(name_key("chrome.exe"), "dxc:3c98ec7d");
    assert_eq!(name_key("steamwebhelper.exe"), "dxc:7d588db3");
    assert_ne!(name_key("AMDTESTA.EXE"), name_key("amdtestA.exe"));
    assert!(keys_by_case(amd()) && !keys_by_case(nvidia()));
}

#[test]
fn the_launched_case_comes_from_the_snapshot_entry() {
    let snapshot = vec![
        ("explorer.exe".to_string(), 4, 0),
        ("client-win64-shipping.exe".to_string(), 90, 4),
        ("Client-Win64-Shipping.exe".to_string(), 120, 4),
    ];
    let client = "Client-Win64-Shipping.exe";
    assert_eq!(launched_name(&snapshot, Some(90), client).as_deref(), Some("client-win64-shipping.exe"));
    assert_eq!(launched_name(&snapshot, Some(120), client).as_deref(), Some("Client-Win64-Shipping.exe"));
    assert_eq!(launched_name(&snapshot, Some(7), client).as_deref(), Some("client-win64-shipping.exe"), "by name");
    assert_eq!(launched_name(&snapshot, None, "Other.exe"), None);
}

#[test]
fn growth_across_a_session_names_the_candidate_key_the_game_uses() {
    let file = |len| CacheFile { len, used: None, created_ms: 0, id: None };
    let listed = |files: &[(String, u64)]| Listing {
        folder: Some(Folder::AmdD3d12),
        files: files.iter().map(|(name, len)| (name.clone(), file(*len))).collect(),
        ..Listing::default()
    };
    let named = |key: &str| format!("{}.1.3.a0b1.0.parc", key.trim_start_matches("dxc:").trim_start_matches('0'));
    let cands = candidates(&["Client-Win64-Shipping.exe", "client-win64-shipping.exe", ""], Some("Client"));
    assert_eq!(cands.len(), 3, "an empty name is no candidate");
    let (upper, lower, ags) = (named(&cands[0].key), named(&cands[1].key), named(&cands[2].key));
    assert!(cands[2].ags && !cands[0].ags);
    let before = listed(&[(upper.clone(), 4_096), (lower.clone(), 4_096)]);
    let grew = listed(&[(upper.clone(), 8_192), (lower.clone(), 4_096)]);
    assert_eq!(evidence(&before, &grew, &cands).map(|k| k.name).as_deref(), Some("Client-Win64-Shipping.exe"));
    let made = listed(&[(upper.clone(), 8_192), (lower.clone(), 4_096), (ags, 4_096)]);
    assert_eq!(evidence(&before, &made, &cands).map(|k| k.name).as_deref(), Some("Client"), "a new file weighs most");
    let other = listed(&[(upper, 4_096), (lower, 4_096), ("1234.1.3.a0b1.0.parc".into(), 9_999)]);
    assert_eq!(evidence(&before, &other, &cands), None, "other apps' keys are ignored");
    assert_eq!(evidence(&before, &before, &cands), None, "no growth keeps what was believed");
    assert_eq!(candidates(&["Game.exe", "Game.exe"], None).len(), 1, "one candidate per key");
}

#[test]
fn an_unreal_games_ags_app_is_the_project_folder_above_binaries() {
    let exe = Path::new("D:\\Games\\Wuthering Waves Game\\Client\\Binaries\\Win64\\Client-Win64-Shipping.exe");
    assert_eq!(project_name(exe).as_deref(), Some("Client"));
    let nte = Path::new("C:\\NTE\\HTGame\\binaries\\Win64\\HTGame.exe");
    assert_eq!(project_name(nte).as_deref(), Some("HTGame"), "Binaries in any case");
    assert_eq!(project_name(Path::new("C:\\Games\\Game\\Game.exe")), None);
}

#[test]
fn the_warm_is_staged_under_the_proven_name_then_the_launched_one_then_the_one_launched_then_on_disk() {
    let on_disk = "Client-Win64-Shipping.exe";
    let mut state = GameState::default();
    assert_eq!(staging_name(&state, None, on_disk), on_disk);
    assert_eq!(staging_name(&state, Some("client-win64-shipping.exe"), on_disk), "client-win64-shipping.exe");
    assert_eq!(staging_name(&state, Some("Launcher.exe"), on_disk), on_disk, "a launcher isn't the client");
    state.launched_name = "CLIENT-Win64-Shipping.exe".into();
    assert_eq!(staging_name(&state, Some("client-win64-shipping.exe"), on_disk), "CLIENT-Win64-Shipping.exe");
    let proven = |name: &str, ags| Some(GameKey { key: name_key(name), name: name.into(), ags, reachable: true });
    state.game_key = proven("client-WIN64-shipping.exe", false);
    assert_eq!(staging_name(&state, None, on_disk), "client-WIN64-shipping.exe", "evidence wins");
    state.game_key = proven("Client", true);
    assert_eq!(staging_name(&state, None, on_disk), "CLIENT-Win64-Shipping.exe", "an AGS key isn't an exe name");
    assert_eq!(warm_name(nvidia(), &state, Path::new("C:\\nowhere"), "bd2", on_disk), on_disk, "NVIDIA ignores case");
}

#[test]
fn a_proven_key_is_reached_by_its_exe_name_in_any_case_on_disk_or_by_the_ags_app_the_compiler_registers() {
    let key = |name: &str, ags| GameKey { key: name_key(name), name: name.into(), ags, reachable: false };
    let on_disk = "Client-Win64-Shipping.exe";
    assert!(reaches(&key("client-WIN64-shipping.exe", false), on_disk, None));
    assert!(!reaches(&key("Launcher.exe", false), on_disk, None), "a name that isn't the client on disk");
    assert!(reaches(&key("Client", true), on_disk, Some("Client")));
    assert!(!reaches(&key("Client", true), on_disk, None), "the AGS library Peebify ships missing or changed");
    assert!(fills(&key("Client", true), on_disk, "Client") && !fills(&key("Client", true), on_disk, ""));
    assert!(fills(&key(on_disk, false), on_disk, "") && !fills(&key(on_disk, false), on_disk, "Client"));
    assert!(!fills(&key("client-win64-shipping.exe", false), on_disk, ""), "the case the compile ran as");
}

#[test]
fn a_compile_that_filled_another_key_than_the_games_proven_one_missed_it() {
    let dir = temp_dir("amd-missed");
    parc(&dir, P1, 4_096);
    let mut state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
    let listing = list(&dir, Folder::AmdD3d12);
    let check = |state: &GameState| loss(state, amd(), None, listing.as_ref(), 0);
    assert_eq!(check(&state), None);
    let key = |key: &str, name: &str, ags| Some(GameKey { key: key.into(), name: name.into(), ags, reachable: true });
    state.game_key = key("dxc:2fa1c3d4", "Game.exe", false);
    assert_eq!(check(&state), None, "the key the compile filled");
    state.game_key = key("dxc:12345678", "game.exe", false);
    assert_eq!(check(&state), Some(CacheLoss::Missed));
    assert!(starts_over(CacheLoss::Missed, false));
    let aimed = GameState { exe: "game.exe".into(), ..state.clone() };
    assert_eq!(check(&aimed), None, "the last compile ran under that name, so another would end the same way");
    state.game_key = key("dxc:12345678", "Client", true);
    assert_eq!(check(&state), Some(CacheLoss::Missed), "an AGS app the next compile registers");
    let registered = GameState { warmed_ags: "Client".into(), ..state.clone() };
    assert_eq!(check(&registered), None, "the last compile registered it");
    state.game_key.as_mut().unwrap().reachable = false;
    assert_eq!(check(&state), None, "an AGS app no compile can register: compiling again wouldn't reach it");
    state.game_key = key("dxc:12345678", "game.exe", false);
    let dx11 = GameState { api: "dx11".into(), ..state.clone() };
    assert_eq!(loss(&dx11, amd(), None, list(&dir, Folder::AmdD3d11).as_ref(), 0), None, "DxCache keys aren't learned");
    let nvidia_list = list(&dir, Folder::Nvidia);
    assert_eq!(loss(&state, nvidia(), None, nvidia_list.as_ref(), 0), Some(CacheLoss::Gone), "not on NVIDIA");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_folder_is_readable_only_when_its_entry_and_its_target_are_there() {
    let dir = temp_dir("link");
    let (target, link) = (dir.join("target"), dir.join("link"));
    std::fs::create_dir(&target).unwrap();
    assert!(readable(&target) && !link_missing(&target));
    assert!(!readable(&dir.join("missing")) && !link_missing(&dir.join("missing")), "no folder yet isn't a broken link");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .is_ok_and(|out| out.status.success());
    if made {
        assert!(readable(&link));
        std::fs::remove_dir(&target).unwrap();
        assert!(!readable(&link) && link_missing(&link), "a junction to a folder that is gone");
        assert!(list(&link, Folder::Nvidia).is_none(), "and it can't be listed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn intel() -> Caps {
    gpu::caps(Vendor::Intel)
}

const I1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn intels_file_names_are_their_own_key_in_one_folder_for_both_apis() {
    assert_eq!(intel_key(I1).as_deref(), Some(I1));
    assert_eq!(intel_key(&I1.to_ascii_uppercase()).as_deref(), Some(I1), "in lower case");
    assert_eq!(intel_key(&I1[1..]), None, "63 digits");
    assert_eq!(intel_key(&format!("{I1}0")), None, "65 digits");
    assert_eq!(intel_key(&format!("{}g", &I1[1..])), None, "not hex");
    assert_eq!((intel_key(A), nvidia_key(I1), amd_key(I1, true)), (None, None, None));
    assert_eq!((folder(Vendor::Intel, "dx11"), folder(Vendor::Intel, "dx12")), (Some(Folder::Intel), Some(Folder::Intel)));
    assert!(Folder::Intel.path().is_some_and(|dir| dir.ends_with("LocalLow\\Intel\\ShaderCache")));
    assert_eq!(cache_dir(Vendor::Intel), Folder::Intel.path());
    assert!(!evicts(intel(), Vendor::Intel, "dx12") && !full(intel(), u64::MAX), "no cap on the whole folder");
    let launched = GameState { launched_name: "game.EXE".into(), ..GameState::default() };
    assert_eq!(warm_name(intel(), &launched, Path::new("C:\\nowhere"), "bd2", "Game.exe"), "game.EXE", "as launched");
}

#[test]
fn an_intel_listing_reads_sizes_alone() {
    let dir = temp_dir("intel-listing");
    std::fs::write(dir.join(I1), vec![0u8; 4_096]).unwrap();
    std::fs::write(dir.join("index.bin"), [0u8; 10]).unwrap();
    let listing = list(&dir, Folder::Intel).unwrap();
    assert_eq!((listing.total, listing.files.len()), (4_106, 1));
    assert!(listing.files[I1].used.is_none() && listing.files[I1].id.is_none(), "never a header or a file id");
    let _ = std::fs::remove_dir_all(&dir);
}

fn intel_state(len: u64) -> GameState {
    let file = WarmedFile { name: I1.into(), len, used: None, created_ms: 5, id: None };
    GameState { warmed_files: vec![file], warmed_at_ms: Some(1), ..GameState::default() }
}

fn intel_listing(len: Option<u64>) -> Listing {
    let file = |len| (I1.to_string(), CacheFile { len, used: None, created_ms: 9, id: None });
    let files = len.map(file).into_iter().collect();
    Listing { folder: Some(Folder::Intel), files, total: len.unwrap_or(0), ..Listing::default() }
}

#[test]
fn an_intel_game_is_trimmed_by_size_alone_and_its_own_full_cache_never_starts_a_compile_over() {
    let at = ((512 * MIB) * 9).div_ceil(10);
    let check = |was: u64, now: Option<u64>| loss(&intel_state(was), intel(), None, Some(&intel_listing(now)), 0);
    assert_eq!(check(100 * MIB, Some(100 * MIB)), None);
    assert_eq!(check(100 * MIB, Some(90 * MIB)), None, "written again a little smaller isn't a trim");
    assert_eq!(check(100 * MIB, Some(74 * MIB)), Some(CacheLoss::PartGone), "a quarter smaller");
    assert_eq!(check(100 * MIB, None), Some(CacheLoss::Gone));
    assert_eq!(check(100 * MIB, Some(at)), None, "an untrimmed file at its cap gets no verdict, as on AMD");
    assert_eq!(check(at, Some(at)), None, "a compile that filled the game's share isn't a warning");
    assert_eq!(check(100 * MIB, Some(at - 1)), None);
    assert_eq!(check(512 * MIB, Some(300 * MIB)), Some(CacheLoss::GameFull), "trimmed after the compile filled it");
    assert_eq!(check(512 * MIB, None), Some(CacheLoss::Gone), "a file that is gone wasn't trimmed by the cap");
    assert!(!CacheLoss::GameFull.lost() && !starts_over(CacheLoss::GameFull, false), "no background compile loop");
    assert!(starts_over(CacheLoss::GameFull, true));
    assert_eq!(CacheLoss::GameFull.code(), "gameFull");
    assert!(game_full(intel(), at) && !game_full(intel(), at - 1));
    assert!(!game_full(amd(), u64::MAX) && !game_full(nvidia(), u64::MAX), "only Intel caps each game");
}

#[test]
fn older_drivers_bin_and_toc_pairs_are_keyed_by_their_name() {
    assert_eq!(legacy_key("Game_ABC123.bin").as_deref(), Some("nvdx:game_abc123"));
    assert_eq!(legacy_key("game_abc123.TOC").as_deref(), Some("nvdx:game_abc123"), "the pair shares its key");
    assert_eq!(legacy_key(".bin"), None);
    assert_eq!(legacy_key("Game.nvph"), None);
    assert_eq!(legacy_key("Game"), None);
}

#[test]
fn the_older_drivers_folder_is_picked_only_when_it_holds_the_newest_file() {
    let dir = temp_dir("legacy");
    let (current, legacy) = (dir.join("Local").join("DXCache"), dir.join("LocalLow").join("DXCache"));
    std::fs::create_dir_all(current.join("sub")).unwrap();
    std::fs::create_dir_all(&legacy).unwrap();
    let at = |path: &Path, secs: u64| {
        let file = std::fs::File::create(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    };
    at(&current.join(A), 1_000);
    at(&legacy.join("game.bin"), 2_000);
    assert_eq!(pick_nvidia(current.clone(), Some(legacy.clone())), (legacy.clone(), true));
    at(&current.join("sub").join("x.bin"), 3_000);
    assert_eq!(pick_nvidia(current.clone(), Some(legacy.clone())), (current.clone(), false), "a subfolder counts");
    assert_eq!(pick_nvidia(current.clone(), None), (current.clone(), false));
    assert_eq!(pick_nvidia(current.clone(), Some(dir.join("missing"))), (current, false));
    let _ = std::fs::remove_dir_all(&dir);
}
