// ------------ DNA Wallpaper ------------
// Rebuilds Duet Night Abyss's wallpapers from the official launcher's 5x24 sprite sheet of looping frames: the still
// (first frame) for this launcher and the website, the video beside the sheet for the admin Assets page. Needs ffmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;

const TAG: &str = "dna-wallpaper";
const COLUMNS: u32 = 5;
const ROWS: u32 = 24;
const FPS: u32 = 24;
const ANIMATED: &str = "wallpaper_dna_animated.mp4";
const STILL: &str = "wallpaper_dna_noneanimated.webp";

// Runs ffmpeg quietly with the given arguments and stops the tool when it fails.
fn ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg").args(["-hide_banner", "-loglevel", "error", "-y"]).args(args).status();
    match status {
        Err(e) => crate::fail(TAG, &format!("ffmpeg could not be started: {e}")),
        Ok(s) if !s.success() => crate::fail(TAG, &format!("ffmpeg exited with {}", s.code().map_or("no exit code".into(), |c| c.to_string()))),
        Ok(_) => {}
    }
}

// Returns a path as text for ffmpeg, stopping the tool when it is not valid Unicode.
fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_else(|| crate::fail(TAG, &format!("{} is not a valid path", path.display())))
}

// Cuts the sprite sheet into frames, then encodes the looping video and the first-frame still.
fn make(sheet: &Path, work: &Path) {
    let frames = work.join("f%03d.png");
    ffmpeg(&["-i", text(sheet), "-vf", &format!("untile={COLUMNS}x{ROWS}"), "-fps_mode", "passthrough", text(&frames)]);
    let animated = work.join(ANIMATED);
    let rate = FPS.to_string();
    ffmpeg(&[
        "-framerate", &rate, "-i", text(&frames),
        "-c:v", "libx264", "-preset", "veryslow", "-crf", "18", "-tune", "film",
        "-profile:v", "high", "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-an",
        text(&animated),
    ]);
    let still = work.join(STILL);
    ffmpeg(&["-i", text(&work.join("f001.png")), "-c:v", "libwebp", "-quality", "85", "-compression_level", "6", text(&still)]);
}

// Rebuilds the DNA wallpapers from a sprite sheet and copies them to every target folder found.
pub fn main(args: &[String]) {
    let root = crate::repo_root();
    let sheet = args.first().map_or_else(|| root.join("art").join("dna_wallpaper.png"), PathBuf::from);
    let sheet = std::path::absolute(&sheet).unwrap_or(sheet);
    if !sheet.exists() {
        crate::fail(TAG, &format!("no sprite sheet at {}", sheet.display()));
    }
    let sheet_dir = sheet.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let targets: [(PathBuf, &str); 3] = [
        (root.join("launcher").join("assets").join("icons"), STILL),
        (root.join("..").join("peebify-server").join("web").join("public").join("media").join("launcher"), STILL),
        (sheet_dir, ANIMATED),
    ];

    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let work = std::env::temp_dir().join(format!("peebify-dna-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap_or_else(|e| crate::fail(TAG, &format!("could not create {} ({e})", work.display())));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let cleanup = Cleanup(work.clone());
    make(&sheet, &work);

    for (dir, file) in &targets {
        if !dir.exists() {
            println!("[{TAG}] skipped {} (not found)", dir.display());
            continue;
        }
        let to = dir.join(file);
        std::fs::copy(work.join(file), &to).unwrap_or_else(|e| crate::fail(TAG, &format!("could not write {} ({e})", to.display())));
        println!("[{TAG}] wrote {}", to.display());
    }
    drop(cleanup);
}
