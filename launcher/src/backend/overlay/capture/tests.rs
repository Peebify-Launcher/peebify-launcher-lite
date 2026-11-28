// ------------ Capture Tests ------------
// Covers capture names, thumbnails, sorting and what counts as a missing capture.
use super::*;
use super::gallery::{
    backfill_target, capture_thumb, game_id_of, lexically_local_to, locate_capture, name_prefix, newest_first,
    taken_at_from_name, taken_at_ms, thumb_size, walk_captures, THUMB_WIDTH,
};

#[test]
fn share_paths_are_refused_unless_the_capture_folder_is_on_that_share() {
    let local = Path::new(r"C:\Users\me\Pictures\Peebify");
    assert!(lexically_local_to(local, r"C:\Users\me\Pictures\Peebify\a.png"));
    assert!(!lexically_local_to(local, r"\\attacker\share\Peebify\a.png"));
    assert!(!lexically_local_to(local, r"//attacker/share/a.png"));
    let share = Path::new(r"\\nas\captures");
    assert!(lexically_local_to(share, r"\\NAS\captures\wuwa\a.png"));
    assert!(!lexically_local_to(share, r"\\nas\capturesX\a.png"));
    assert!(!lexically_local_to(share, r"\\other\captures\a.png"));
}

fn region(x: u32, y: u32, width: u32, height: u32) -> Region {
    Region {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn visible_region_crops_to_the_client_area() {
    assert_eq!(
        visible_region(Some(region(8, 31, 1280, 720)), 1296, 759),
        region(8, 31, 1280, 720)
    );
}

#[test]
fn visible_region_clamps_to_the_frame() {
    assert_eq!(
        visible_region(Some(region(8, 31, 1920, 1080)), 1296, 759),
        region(8, 31, 1288, 728)
    );
}

#[test]
fn visible_region_falls_back_to_the_whole_frame() {
    assert_eq!(visible_region(None, 1920, 1080), region(0, 0, 1920, 1080));
    assert_eq!(
        visible_region(Some(region(2000, 0, 100, 100)), 1920, 1080),
        region(0, 0, 1920, 1080)
    );
    assert_eq!(
        visible_region(Some(region(0, 0, 0, 1080)), 1920, 1080),
        region(0, 0, 1920, 1080)
    );
}

#[test]
fn name_prefix_never_leaves_the_folder() {
    assert_eq!(name_prefix("wuwa"), "wuwa");
    assert_eq!(name_prefix(r"..\..\x"), ".._.._x");
    assert_eq!(name_prefix(r"C:\Windows\evil"), "C__Windows_evil");
    assert_eq!(name_prefix(""), crate::backend::library::game_profiles::DEFAULT_GAME_ID);
    assert!(!name_prefix("my game").contains(' '));
}

#[test]
fn capture_paths_never_overwrite_and_still_parse() {
    let dir = std::env::temp_dir().join(format!("peebify-capture-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let first = capture_path(&dir, "wuwa", "png");
    std::fs::write(&first, b"x").unwrap();
    let second = capture_path(&dir, "wuwa", "png");
    std::fs::write(&second, b"x").unwrap();
    let third = capture_path(&dir, "wuwa", "png");
    let _ = std::fs::remove_dir_all(&dir);
    assert_ne!(first, second);
    assert_ne!(second, third);
    assert_ne!(first, third);
    for path in [&first, &second, &third] {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(taken_at_from_name(name).is_some(), "{}", path.display());
        assert_eq!(game_id_of(path).as_deref(), Some("wuwa"));
    }
}

#[test]
fn taken_at_parses_the_capture_filename_as_local_time() {
    use chrono::TimeZone;
    let expected = chrono::Local
        .with_ymd_and_hms(2026, 9, 17, 14, 3, 22)
        .single()
        .unwrap()
        .timestamp_millis();
    assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.png"), Some(expected));
    assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.mp4"), Some(expected));
    assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22 (2).png"), Some(expected));
    assert_eq!(taken_at_from_name("holiday.png"), None);
    assert_eq!(taken_at_from_name("wuwa notadate.png"), None);
}

#[test]
fn clip_thumbnails_sit_in_the_hidden_folder_by_stem() {
    let root = Path::new(r"C:\caps");
    assert_eq!(
        thumb_path(root, Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4")),
        root.join(THUMB_DIR).join("pending-wuwa 2026-01-01 10-00-00.jpg")
    );
}

#[test]
fn screenshots_never_share_a_clip_thumbnail() {
    let root = Path::new(r"C:\caps");
    let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
    let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
    let jpeg = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.jpg");
    assert_eq!(capture_thumb(root, clip), Some(thumb_path(root, clip)));
    let shot_thumb = capture_thumb(root, shot).unwrap();
    assert_eq!(
        shot_thumb,
        root.join(THUMB_DIR).join("shot-wuwa 2026-01-01 10-00-00.png.jpg")
    );
    assert_ne!(Some(shot_thumb.clone()), capture_thumb(root, clip));
    assert_ne!(Some(shot_thumb), capture_thumb(root, jpeg));
    assert_eq!(capture_thumb(root, Path::new(r"C:\caps\notes.txt")), None);
}

#[test]
fn the_backfill_picks_up_captures_without_a_thumbnail() {
    let root = Path::new(r"C:\caps");
    let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
    let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
    assert_eq!(backfill_target(root, clip, false), Some(thumb_path(root, clip)));
    assert_eq!(backfill_target(root, clip, true), None);
    assert_eq!(backfill_target(root, shot, false), Some(screenshot_thumb(root, shot)));
    assert_eq!(backfill_target(root, shot, true), None);
    assert_eq!(backfill_target(root, Path::new(r"C:\caps\a.webp"), false), None);
    assert_eq!(backfill_target(root, Path::new(r"C:\caps\notes.txt"), false), None);
}

#[test]
fn a_frame_with_too_few_pixels_is_refused() {
    let short = Frame {
        width: 2,
        height: 2,
        bgra: vec![0; 8],
    };
    assert!(frame_to_rgb(short).is_err());
}

#[test]
fn thumbnails_shrink_to_the_tile_width_and_keep_the_shape() {
    assert_eq!(thumb_size(3840, 2160), (THUMB_WIDTH, 180));
    assert_eq!(thumb_size(200, 100), (200, 100));
    assert_eq!(thumb_size(100_000, 1), (THUMB_WIDTH, 1));

    let dir = std::env::temp_dir().join(format!("peebify-thumb-{}", uuid::Uuid::new_v4()));
    let dest = dir.join(THUMB_DIR).join("shot-a.png.jpg");
    let image = image::RgbImage::from_pixel(640, 360, image::Rgb([200, 10, 10]));
    write_thumbnail(&image, &dest).unwrap();
    let written = image::open(&dest).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!((written.width(), written.height()), (THUMB_WIDTH, 180));
}

#[test]
fn captures_removed_outside_peebify_are_missing_not_outside() {
    let base = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
    let root = base.join("caps");
    std::fs::create_dir_all(root.join("Game")).unwrap();
    std::fs::create_dir_all(base.join("elsewhere")).unwrap();
    let present = root.join("Game").join("a.png");
    std::fs::write(&present, b"x").unwrap();
    let canonical_root = root.canonicalize().unwrap();
    let canonical_present = present.canonicalize().unwrap();

    let here = locate_capture(&canonical_root, &present);
    let gone = locate_capture(&canonical_root, &root.join("Game").join("b.png"));
    let gone_folder = locate_capture(&canonical_root, &root.join("Old").join("c.mp4"));
    let outside = locate_capture(&canonical_root, &base.join("elsewhere").join("d.png"));
    let escaping = locate_capture(
        &canonical_root,
        &root.join("Game").join("..").join("..").join("elsewhere").join("e.png"),
    );
    let not_capture = locate_capture(&canonical_root, &root.join("Game").join("notes.txt"));
    let _ = std::fs::remove_dir_all(&base);

    assert_eq!(here, Some(Located::Present(canonical_present)));
    assert!(matches!(gone, Some(Located::Missing(p)) if p.ends_with(r"Game\b.png")));
    assert!(matches!(gone_folder, Some(Located::Missing(p)) if p.ends_with(r"Old\c.mp4")));
    assert_eq!(outside, None);
    assert_eq!(escaping, None);
    assert_eq!(not_capture, None);
}

#[test]
fn access_denied_saves_explain_the_blocked_folder() {
    let folder = Path::new(r"C:\Users\me\Videos\Peebify\Wuthering Waves");
    let denied = std::io::Error::from_raw_os_error(5);
    let message = save_error("Could not create the captures folder", folder, &denied);
    assert!(message.contains(r"C:\Users\me\Videos\Peebify\Wuthering Waves"));
    assert!(message.contains("Controlled folder access"));

    let full = std::io::Error::from_raw_os_error(112);
    let other = save_error("Could not create the captures folder", folder, &full);
    assert!(other.starts_with("Could not create the captures folder"));
    assert!(!other.contains("Controlled folder access"));
}

#[test]
fn listing_sorts_by_the_name_stamp_before_the_modified_time() {
    let restored = std::time::SystemTime::now();
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
    let named = PathBuf::from(r"C:\caps\wuwa 2026-01-01 10-00-00.png");
    let newer_name = PathBuf::from(r"C:\caps\wuwa 2026-02-01 10-00-00.png");
    let unnamed = PathBuf::from(r"C:\caps\holiday.png");
    let listed = newest_first(
        vec![
            (restored, named.clone(), 1, false),
            (old, unnamed.clone(), 1, false),
            (old, newer_name.clone(), 1, false),
        ],
        2,
    );
    let order: Vec<&PathBuf> = listed.iter().map(|(_, path, _, _)| path).collect();
    assert_eq!(order, vec![&newer_name, &named]);
    assert_eq!(
        listed[1].0,
        taken_at_from_name("wuwa 2026-01-01 10-00-00.png").unwrap()
    );
    assert_eq!(taken_at_ms(&unnamed, old), 1_000_000);
}

#[test]
fn walking_uses_the_capture_extension_table() {
    let dir = std::env::temp_dir().join(format!("peebify-walk-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("Game")).unwrap();
    for name in ["a.webp", "b.webm", "c.png", "d.txt"] {
        std::fs::write(dir.join("Game").join(name), b"x").unwrap();
    }
    let mut found: Vec<(String, bool)> = walk_captures(&dir)
        .into_iter()
        .map(|(_, path, _, clip)| {
            (path.file_name().unwrap().to_string_lossy().to_string(), clip)
        })
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    found.sort();
    assert_eq!(
        found,
        vec![
            ("a.webp".to_string(), false),
            ("b.webm".to_string(), true),
            ("c.png".to_string(), false),
        ]
    );
}
