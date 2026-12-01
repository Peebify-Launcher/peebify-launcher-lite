// ------------ Native UI Kit ------------
// The window and drawing code of the native UI: one thread that owns every native window, and what is drawn in them.
// It knows Windows and nothing else, and it is its own crate (see Cargo.toml here, imported as `peebify_ui`).

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod access;
pub mod clip;
pub mod clipboard;
pub mod clock;
pub mod compose;
pub mod decode;
pub mod devices;
pub mod drop;
pub mod event;
pub mod field;
pub mod flush;
pub mod focus;
pub mod frame;
pub mod glass;
pub mod image;
pub mod ime;
pub mod input;
pub mod layer;
pub mod layout;
pub mod look;
pub mod motion;
pub mod pacer;
pub mod path;
pub mod player;
pub mod probe;
pub mod procedure;
pub mod runs;
pub mod scene;
pub mod scroll;
pub mod spring;
pub mod stage;
pub mod surface;
pub mod text;
pub mod thread;
pub mod tray;
pub mod video;
pub mod window;

// ------------ Shared Types ------------
// The four plain values the kit's files pass around: a rectangle in CSS px, one in physical px, a colour and a curve.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Px {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::path::Path;

    // ------------ Native UI Kit Tests ------------
    // Search the kit's own sources: above its tests, no file may name the launcher's side or unwrap a result.

    fn sources() -> Vec<(String, String)> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut found = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.ends_with(".rs") || name == "Cargo.toml" {
                found.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
        found
    }

    fn above_tests(text: &str) -> &str {
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim();
            if trimmed.starts_with("// ------------ ") && trimmed.ends_with("Tests ------------") {
                return &text[..at];
            }
            at += line.len();
        }
        text
    }

    #[test]
    fn the_kit_names_no_tauri_and_no_backend_item() {
        let words = ["App", "BackendState", "backend", "Backend"];
        let texts = ["peebify_launcher", "peebify-launcher"];
        let files = sources();
        assert!(files.len() >= 11, "the kit's folder was not found");
        for (name, text) in &files {
            let code = above_tests(text);
            for word in code.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                assert!(!words.contains(&word), "{name} names {word}");
                assert!(!word.to_ascii_lowercase().starts_with("tauri"), "{name} names {word}");
            }
            for banned in texts {
                assert!(!code.contains(banned), "{name} names {banned}");
            }
        }
    }

    #[test]
    fn the_kit_never_unwraps_outside_its_tests() {
        let files = sources();
        assert!(files.len() >= 11, "the kit's folder was not found");
        for (name, text) in files.iter().filter(|(name, _)| name.ends_with(".rs")) {
            let code = above_tests(text);
            for banned in [".unwrap()", ".expect("] {
                assert!(!code.contains(banned), "{name} calls {banned} outside its tests");
            }
        }
    }
}
