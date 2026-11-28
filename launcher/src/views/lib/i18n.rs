// ------------ Strings ------------
// The launcher's one string table, behind a process-wide lock so the UI thread and the HUD read the same language.
// Rich strings come back in pieces: text, keycaps, the live timer and words only screen readers hear.

use std::sync::LazyLock;

use parking_lot::RwLock;
use peebify_ui::clipboard::MenuWords;
use serde_json::Value;
use windows::core::PWSTR;
use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

pub use super::translator::{Arg, Language, SYSTEM_LANGUAGE};
use super::translator::{tagged, Tagged, Translator};

const FILES: &[(&str, &str)] = &[("en", include_str!("../languages/en.json"))];

static TABLE: LazyLock<RwLock<Translator>> = LazyLock::new(|| RwLock::new(Translator::new(parsed())));

// Reads every built-in language file, logging and skipping any that cannot be read.
fn parsed() -> Vec<(String, Value)> {
    let mut files = Vec::new();
    for (code, text) in FILES {
        match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(dict) => files.push((code.to_string(), dict)),
            Err(error) => log::error!("The {code} strings could not be read: {error}"),
        }
    }
    files
}

// ------------ Lookups ------------
// t and tv fill {placeholders} and pick plural forms by `count`; has knows a plural key by its base name.

// Returns the string for a key in the current language, or the key itself when it is missing.
pub fn t(key: &str) -> String {
    TABLE.read().t(key, &[])
}

// Returns the string for a key with its placeholders filled and the plural picked by count.
pub fn tv(key: &str, vars: &[(&str, Arg)]) -> String {
    TABLE.read().t(key, vars)
}

// Tells whether the string table has a key, knowing a plural key by its base name.
pub fn has(key: &str) -> bool {
    TABLE.read().has(key)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Chip(String),
    Timer,
    ScreenReaderOnly(String),
}

// Returns a string split into text, keycaps, the live timer and screen reader words.
pub fn rich(key: &str, vars: &[(&str, Arg)]) -> Vec<Piece> {
    let text = tv(key, vars);
    let mut pieces: Vec<Piece> = Vec::new();
    for part in tagged(&text) {
        let piece = match part {
            Tagged::Text(text) => Piece::Text(text.to_string()),
            Tagged::Tag { name: "key", chunk } => Piece::Chip(chunk.to_string()),
            Tagged::Tag { name: "elapsed", .. } => Piece::Timer,
            Tagged::Tag { name: "sr", chunk } => Piece::ScreenReaderOnly(chunk.to_string()),
            Tagged::Tag { chunk, .. } => Piece::Text(chunk.to_string()),
        };
        match (pieces.last_mut(), piece) {
            (Some(Piece::Text(last)), Piece::Text(more)) => last.push_str(&more),
            (_, piece) => pieces.push(piece),
        }
    }
    pieces
}

// Returns the cut, copy, paste and select all words for text fields' menus.
pub fn menu_words() -> MenuWords {
    MenuWords {
        cut: t("ui.field.cut"),
        copy: t("ui.field.copy"),
        paste: t("ui.field.paste"),
        select_all: t("ui.field.selectAll"),
    }
}

// ------------ Language ------------
// The language setting: a shipped code or "system", which follows Windows' preferred display languages. Changed is
// true when the preference or the language moved; the store that calls it marks the language bit.

// Sets the language preference and tells whether the preference or the language changed.
pub fn set_language(pref: &str) -> bool {
    TABLE.write().set_language(Some(pref), system_languages)
}

// Returns the code of the language the strings are shown in now.
pub fn active_language() -> String {
    TABLE.read().active_language().to_string()
}

// Returns the locale of the language the strings are shown in now.
pub fn text_language() -> String {
    TABLE.read().active_locale().to_string()
}

// Returns the locale dates and numbers use, or nothing while following the system.
pub fn format_locale() -> Option<String> {
    TABLE.read().format_locale()
}

// Returns the languages the launcher ships.
pub fn languages() -> Vec<Language> {
    TABLE.read().languages().to_vec()
}

// Reads Windows' preferred display languages, or an empty list when Windows cannot say.
fn system_languages() -> Vec<String> {
    let (mut count, mut length) = (0u32, 0u32);
    let sized = unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut length) };
    if sized.is_err() || length == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; length as usize];
    let filled = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(buffer.as_mut_ptr())), &mut length)
    };
    if filled.is_err() {
        return Vec::new();
    }
    let end = (length as usize).min(buffer.len());
    buffer[..end].split(|unit| *unit == 0).filter(|tag| !tag.is_empty()).map(String::from_utf16_lossy).collect()
}

// ------------ Tests ------------
// The table and its pieces, then the key check: every key the views ask for exists, every English string is used, and
// each translation keeps English's placeholders, tags and plural sets.

#[cfg(test)]
mod tests;
