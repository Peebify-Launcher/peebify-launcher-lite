// ------------ Strings And Formats ------------
// Every word on screen: the string table and its translator, the formats for sizes, speeds, times and dates,
// Discord-style marks in release notes, and the shared clock every "5m ago" label follows.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, FixedOffset, Local, TimeZone, Timelike, Utc};
use parking_lot::RwLock;
use peebify_ui::clipboard::MenuWords;
use peebify_ui::thread::{Delay, Ui};
use serde_json::Value;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    GetDateFormatEx, GetLocaleInfoEx, GetNumberFormatEx, GetTimeFormatEx, GetUserPreferredUILanguages,
    ResolveLocaleName, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, LOCALE_ILZERO, LOCALE_INEGNUMBER, LOCALE_NOUSEROVERRIDE,
    LOCALE_RETURN_NUMBER, LOCALE_SDECIMAL, LOCALE_SGROUPING, LOCALE_SLONGDATE, LOCALE_SNAME, LOCALE_STHOUSAND,
    LOCALE_STIMEFORMAT, MUI_LANGUAGE_NAME, NUMBERFMTW, TIME_FORMAT_FLAGS, TIME_NOSECONDS,
};
use windows::core::{PCWSTR, PWSTR};

use crate::views::app::{self, Windows};
use crate::views::store::Changed;

// ------------ Strings ------------
// The launcher's one string table, behind a process-wide lock so the UI thread and the HUD read the same language.
// Rich strings come back in pieces: text, keycaps, the live timer and words only screen readers hear.

const FILES: &[(&str, &str)] = &[("en", include_str!("languages/en.json"))];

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

// ------------ Translator ------------
// Looks strings up in language files: the chosen language, falling back to English, with plurals and {placeholders}.
// The Strings section above holds the launcher's one table, built from every file in views/languages.

pub const SYSTEM_LANGUAGE: &str = "system";
const ENGLISH: &str = "en";

#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Text(String),
    Number(f64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Language {
    pub code: String,
    pub name: String,
    pub english_name: String,
    pub locale: String,
    pub authors: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tagged<'a> {
    Text(&'a str),
    Tag { name: &'a str, chunk: &'a str },
}

pub struct Translator {
    tables: HashMap<String, HashMap<String, String>>,
    languages: Vec<Language>,
    preference: String,
    active: String,
    locale: String,
}

// ------------ Lookups ------------
// One flat table per language. A count picks the plural form by the active language's rules, then by English's; a
// key nobody has comes back as itself.

impl Translator {
    // Builds the translator from language files, listing English first and the rest by name.
    pub fn new(files: Vec<(String, Value)>) -> Self {
        let tables: HashMap<String, HashMap<String, String>> =
            files.into_iter().map(|(code, dict)| (code, flatten(&dict))).collect();
        let mut translator = Translator {
            tables,
            languages: Vec::new(),
            preference: SYSTEM_LANGUAGE.to_string(),
            active: ENGLISH.to_string(),
            locale: ENGLISH.to_string(),
        };
        let mut languages: Vec<Language> = translator.tables.keys().map(|code| translator.meta(code)).collect();
        languages.sort_by(|a, b| match (a.code == ENGLISH, b.code == ENGLISH) {
            (true, _) => Ordering::Less,
            (_, true) => Ordering::Greater,
            _ => compare_names(&a.name, &b.name),
        });
        translator.languages = languages;
        translator
    }

    // Reads a language's name, English name, locale and authors from its meta keys, with fallbacks.
    fn meta(&self, code: &str) -> Language {
        let table = self.tables.get(code);
        let get = |key: &str| table.and_then(|t| t.get(key)).filter(|value| !value.is_empty()).cloned();
        let name = get("_meta.name").unwrap_or_else(|| code.to_string());
        Language {
            code: code.to_string(),
            english_name: get("_meta.englishName").unwrap_or_else(|| name.clone()),
            name,
            locale: get("_meta.locale").unwrap_or_else(|| code.to_string()),
            authors: table
                .and_then(|t| t.get("_meta.authors"))
                .map(|authors| authors.split(',').map(|author| author.trim().to_string()).collect())
                .unwrap_or_default(),
        }
    }

    // Returns a key's string from one language's table, or nothing when it lacks it.
    fn get(&self, code: &str, key: &str) -> Option<&String> {
        self.tables.get(code).and_then(|table| table.get(key))
    }

    // Returns a key's string in the active language, falling back to English.
    fn lookup(&self, key: &str) -> Option<&String> {
        self.get(&self.active, key).or_else(|| self.get(ENGLISH, key))
    }

    // Returns the translated string with plural form and placeholders filled, or the key when none has it.
    pub fn t(&self, key: &str, vars: &[(&str, Arg)]) -> String {
        let count = vars.iter().find(|(name, _)| *name == "count").and_then(|(_, arg)| match arg {
            Arg::Number(n) => Some(*n),
            Arg::Text(_) => None,
        });
        let mut text = None;
        if let Some(count) = count {
            let form = plural(&self.locale, count);
            text = self
                .get(&self.active, &format!("{key}_{form}"))
                .or_else(|| self.get(&self.active, &format!("{key}_other")))
                .or_else(|| self.get(ENGLISH, &format!("{key}_{}", plural(ENGLISH, count))))
                .or_else(|| self.get(ENGLISH, &format!("{key}_other")));
        }
        match text.or_else(|| self.lookup(key)) {
            Some(text) => interpolate(text, vars),
            None => {
                if cfg!(debug_assertions) {
                    log::warn!("[i18n] missing key: {key}");
                }
                key.to_string()
            }
        }
    }

    // Tells whether any language has the key, either plain or as a plural form.
    pub fn has(&self, key: &str) -> bool {
        self.lookup(key).is_some() || self.lookup(&format!("{key}_other")).is_some()
    }
}

// ------------ Languages ------------
// The shipped languages, English first, and the pick: a known code, else the system's languages matched exactly,
// then by their base, else English. "Changed" means what the web told its listeners: a new preference or language.

impl Translator {
    // Returns the shipped languages, English first and the rest by name.
    pub fn languages(&self) -> &[Language] {
        &self.languages
    }

    // Returns the code of the language strings are shown in now.
    pub fn active_language(&self) -> &str {
        &self.active
    }

    // Returns the locale of the language strings are shown in now.
    pub fn active_locale(&self) -> &str {
        &self.locale
    }

    // Returns the chosen language's locale for formatting, or nothing while following the system.
    pub fn format_locale(&self) -> Option<String> {
        (self.preference != SYSTEM_LANGUAGE).then(|| self.locale.clone())
    }

    // Picks the first system language known exactly or by its base, else English.
    fn system_language(&self, wanted: &[String]) -> String {
        for tag in wanted {
            let lower = tag.to_lowercase();
            if let Some(exact) = self.languages.iter().find(|l| l.code.to_lowercase() == lower) {
                return exact.code.clone();
            }
            let base = lower.split('-').next().unwrap_or_default();
            if let Some(found) = self.languages.iter().find(|l| l.code.to_lowercase() == base) {
                return found.code.clone();
            }
        }
        ENGLISH.to_string()
    }

    // Sets the preferred language, or the system's for an unknown code, telling whether anything changed.
    pub fn set_language(&mut self, value: Option<&str>, system: impl FnOnce() -> Vec<String>) -> bool {
        let next = match value {
            Some(code) if self.tables.contains_key(code) => code.to_string(),
            _ => SYSTEM_LANGUAGE.to_string(),
        };
        let code = if next == SYSTEM_LANGUAGE { self.system_language(&system()) } else { next.clone() };
        if next == self.preference && code == self.active {
            return false;
        }
        self.preference = next;
        if code != self.active {
            self.locale = self.meta(&code).locale;
            self.active = code;
        }
        true
    }
}

// Orders language names ignoring case, then by exact text for a stable order.
fn compare_names(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

// ------------ Text ------------
// Nested groups flattened to dotted keys, {name} filled from the values given (the rest left as written), JavaScript's
// way of writing a number, and <tag>chunk</tag> split out of a string (no nesting).

// Flattens nested string groups into one table of dotted keys.
pub fn flatten(dict: &Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    walk(dict, "", &mut out);
    out
}

// Adds every string under an object to the table with its dotted key, ignoring other values.
fn walk(dict: &Value, prefix: &str, out: &mut HashMap<String, String>) {
    let Value::Object(map) = dict else {
        return;
    };
    for (name, value) in map {
        let key = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
        match value {
            Value::String(text) => {
                out.insert(key, text.clone());
            }
            Value::Object(_) => walk(value, &key, out),
            _ => {}
        }
    }
}

// Tells whether a character can be part of a placeholder or tag name.
fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

// Returns where the name starting at the given position ends.
fn word_end(text: &str, from: usize) -> usize {
    text[from..].find(|c: char| !word(c)).map_or(text.len(), |at| from + at)
}

// Fills each named placeholder that has a value, leaving the others exactly as written.
pub fn interpolate(text: &str, vars: &[(&str, Arg)]) -> String {
    if vars.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let end = word_end(rest, open + 1);
        let named = end > open + 1 && rest[end..].starts_with('}');
        let value = named.then(|| vars.iter().find(|(name, _)| *name == &rest[open + 1..end])).flatten();
        match value {
            Some((_, arg)) => {
                out.push_str(&arg_text(arg));
                rest = &rest[end + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// Returns an argument as the text a placeholder shows.
pub fn arg_text(arg: &Arg) -> String {
    match arg {
        Arg::Text(text) => text.clone(),
        Arg::Number(n) => number_text(*n),
    }
}

// Writes a number the way JavaScript does, with no trailing zeros and no negative zero.
pub fn number_text(n: f64) -> String {
    if n.is_nan() {
        "NaN".to_string()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else if n == 0.0 {
        "0".to_string()
    } else {
        format!("{n}")
    }
}

// Splits matching tag pairs out of a string, keeping unclosed or mismatched tags as text.
pub fn tagged(text: &str) -> Vec<Tagged<'_>> {
    let mut parts = Vec::new();
    let (mut last, mut at) = (0, 0);
    while let Some(found) = text[at..].find('<') {
        let open = at + found;
        let name_end = word_end(text, open + 1);
        let name = &text[open + 1..name_end];
        let closing = format!("</{name}>");
        let opened = !name.is_empty() && text[name_end..].starts_with('>');
        let close = opened.then(|| text[name_end + 1..].find(&closing)).flatten();
        let Some(close) = close else {
            at = open + 1;
            continue;
        };
        if open > last {
            parts.push(Tagged::Text(&text[last..open]));
        }
        let chunk_start = name_end + 1;
        parts.push(Tagged::Tag { name, chunk: &text[chunk_start..chunk_start + close] });
        last = chunk_start + close + closing.len();
        at = last;
    }
    if last < text.len() {
        parts.push(Tagged::Text(&text[last..]));
    }
    parts
}

// ------------ Plural Rules ------------
// CLDR's cardinal categories by language, from a number's integer part, its visible fraction digits and their value.
// English's one/other is the only set shipped today; the others are here for translations dropped in later.

struct Operands {
    n: f64,
    i: u64,
    v: usize,
    f: u64,
}

// Returns a count's plural operands, its value, integer part and visible fraction digits.
fn operands(count: f64) -> Operands {
    let n = count.abs();
    let text = number_text(n);
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    Operands { n, i: whole.parse().unwrap_or(n.trunc() as u64), v: fraction.len(), f: fraction.parse().unwrap_or(0) }
}

// Tells whether a number lies in the inclusive range.
fn between(x: u64, low: u64, high: u64) -> bool {
    (low..=high).contains(&x)
}

// Returns the CLDR plural category for a count in a locale, using English rules when unknown.
pub fn plural(locale: &str, count: f64) -> &'static str {
    let lower = locale.to_lowercase();
    let base = lower.split(['-', '_']).next().unwrap_or_default();
    let Operands { n, i, v, f } = operands(count);
    let int = v == 0;
    let millions = int && i != 0 && i % 1_000_000 == 0;
    match base {
        "ja" | "zh" | "ko" | "th" | "vi" | "id" | "ms" | "my" | "lo" | "km" | "yue" => "other",
        "pt" if lower == "pt-pt" => {
            if i == 1 && int {
                "one"
            } else if millions {
                "many"
            } else {
                "other"
            }
        }
        "fr" | "pt" => {
            if i <= 1 {
                "one"
            } else if millions {
                "many"
            } else {
                "other"
            }
        }
        "es" | "it" | "ca" => {
            let one = if base == "es" { n == 1.0 } else { i == 1 && int };
            if one {
                "one"
            } else if millions {
                "many"
            } else {
                "other"
            }
        }
        "el" | "hu" | "tr" | "bg" | "eu" | "sq" | "az" | "kk" | "ka" | "mn" | "ta" | "te" | "ml" => {
            if n == 1.0 {
                "one"
            } else {
                "other"
            }
        }
        "hi" | "bn" | "fa" | "gu" | "kn" | "zu" | "am" => {
            if i == 0 || n == 1.0 {
                "one"
            } else {
                "other"
            }
        }
        "da" => {
            if n == 1.0 || (f != 0 && i <= 1) {
                "one"
            } else {
                "other"
            }
        }
        "ru" | "uk" | "be" => {
            if !int {
                "other"
            } else if i % 10 == 1 && i % 100 != 11 {
                "one"
            } else if between(i % 10, 2, 4) && !between(i % 100, 12, 14) {
                "few"
            } else {
                "many"
            }
        }
        "pl" => {
            if i == 1 && int {
                "one"
            } else if !int {
                "other"
            } else if between(i % 10, 2, 4) && !between(i % 100, 12, 14) {
                "few"
            } else {
                "many"
            }
        }
        "cs" | "sk" => {
            if !int {
                "many"
            } else if i == 1 {
                "one"
            } else if between(i, 2, 4) {
                "few"
            } else {
                "other"
            }
        }
        "hr" | "sr" | "bs" => {
            let digits = if int { i } else { f };
            let tens = |low: u64, high: u64, skip_low: u64, skip_high: u64| {
                between(digits % 10, low, high) && !between(digits % 100, skip_low, skip_high)
            };
            if tens(1, 1, 11, 11) {
                "one"
            } else if tens(2, 4, 12, 14) {
                "few"
            } else {
                "other"
            }
        }
        "ro" => {
            if i == 1 && int {
                "one"
            } else if !int || n == 0.0 || between(i % 100, 1, 19) {
                "few"
            } else {
                "other"
            }
        }
        "he" | "iw" => {
            if (i == 1 && int) || (i == 0 && !int) {
                "one"
            } else if i == 2 && int {
                "two"
            } else {
                "other"
            }
        }
        "ar" => {
            let whole = int.then_some(i);
            match whole {
                Some(0) => "zero",
                Some(1) => "one",
                Some(2) => "two",
                Some(x) if between(x % 100, 3, 10) => "few",
                Some(x) if between(x % 100, 11, 99) => "many",
                _ => "other",
            }
        }
        _ => {
            if i == 1 && int {
                "one"
            } else {
                "other"
            }
        }
    }
}

// ------------ Formatting ------------
// Turns raw numbers into text people can read: file sizes, speeds, time left, durations, relative times like "5m ago",
// and dates, times and numbers in the language's locale (Windows' own regional format while following the system).

const LOCALE_NAME_LENGTH: usize = 85;

// Wraps a number as a string variable.
fn num(value: f64) -> Arg {
    Arg::Number(value)
}

// Wraps a piece of text as a string variable.
fn text(value: String) -> Arg {
    Arg::Text(value)
}

// ------------ Sizes, Speeds And Counts ------------
// Decimal units that move up a step instead of showing a thousand of the one below; JavaScript's toFixed and
// Math.round so every boundary falls where the web's did.

// Formats a byte count in decimal units, moving up a unit instead of showing a thousand.
pub fn fmt_bytes(n: f64) -> String {
    if n >= 999.5e9 {
        tv("format.tb", &[("n", text(trim_zero(fixed(n / 1e12, 1))))])
    } else if n >= 999.5e6 {
        tv("format.gb", &[("n", text(trim_zero(fixed(n / 1e9, 1))))])
    } else if n >= 999.5e3 {
        tv("format.mb", &[("n", num(js_round(n / 1e6)))])
    } else if n >= 999.5 {
        tv("format.kb", &[("n", num(js_round(n / 1e3)))])
    } else {
        tv("format.b", &[("n", num(n))])
    }
}

// Formats a transfer speed in KB/s or MB/s, or returns nothing for zero or less.
pub fn fmt_speed(n: f64) -> String {
    if n <= 0.0 {
        return String::new();
    }
    if n >= 9.95e6 {
        return tv("format.mbps", &[("n", num(js_round(n / 1e6)))]);
    }
    if n >= 999.5e3 {
        return tv("format.mbps", &[("n", text(fixed(n / 1e6, 1)))]);
    }
    let kilo = js_round(n / 1e3);
    tv("format.kbps", &[("n", num(if kilo < 1.0 { 1.0 } else { kilo }))])
}

// Formats a count compactly in thousands or millions, or as a plain number below a thousand.
pub fn fmt_compact(n: f64) -> String {
    if n >= 999_500.0 {
        let digits = if n >= 9_950_000.0 { 0 } else { 1 };
        return tv("format.millions", &[("n", text(trim_zero(fixed(n / 1e6, digits))))]);
    }
    if n >= 1000.0 {
        let digits = if n >= 9950.0 { 0 } else { 1 };
        return tv("format.thousands", &[("n", text(trim_zero(fixed(n / 1000.0, digits))))]);
    }
    number_text(n)
}

// Rounds halves upward the way JavaScript's Math.round does.
fn js_round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

// Drops a trailing .0 from a number's text.
fn trim_zero(value: String) -> String {
    match value.strip_suffix(".0") {
        Some(trimmed) => trimmed.to_string(),
        None => value,
    }
}

// Formats a number with fixed fraction digits, rounding the way JavaScript's toFixed does.
fn fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() {
        return number_text(x);
    }
    let long = format!("{:.*}", digits + 25, x.abs());
    let cut = long.find('.').map_or(long.len(), |dot| if digits == 0 { dot } else { dot + 1 + digits });
    let (head, tail) = long.split_at(cut);
    let tail = tail.trim_start_matches('.');
    let mut out = if tail.starts_with(['5', '6', '7', '8', '9']) { round_up(head) } else { head.to_string() };
    if x < 0.0 {
        out.insert(0, '-');
    }
    out
}

// Adds one to the last digit of a number's text, carrying through nines and the decimal point.
fn round_up(digits: &str) -> String {
    let mut chars: Vec<char> = digits.chars().collect();
    for at in (0..chars.len()).rev() {
        match chars[at] {
            '.' => continue,
            '9' => chars[at] = '0',
            c => {
                chars[at] = char::from_u32(u32::from(c) + 1).unwrap_or(c);
                return chars.into_iter().collect();
            }
        }
    }
    std::iter::once('1').chain(chars).collect()
}

// ------------ Durations ------------
// Time left drops fractions and shows minutes only when there are any; play time rounds to whole minutes; a clip's
// length pads seconds always and minutes only under an hour mark.

// Formats time left in hours and minutes, minutes and seconds, or seconds, or nothing when unknown.
pub fn fmt_eta(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::new();
    }
    let whole = secs.floor();
    let (h, m, s) = ((whole / 3600.0).floor(), ((whole % 3600.0) / 60.0).floor(), whole % 60.0);
    if h > 0.0 {
        tv("format.hm", &[("h", num(h)), ("m", num(m))])
    } else if m > 0.0 {
        tv("format.ms", &[("m", num(m)), ("s", num(s))])
    } else {
        tv("format.s", &[("s", num(s))])
    }
}

// Formats play time in whole minutes, as hours and minutes from an hour up.
pub fn fmt_hm(min: f64) -> String {
    let m = js_round(min);
    if !(m > 0.0) {
        return tv("format.m", &[("m", num(0.0))]);
    }
    if m < 60.0 {
        return tv("format.m", &[("m", num(m))]);
    }
    tv("format.hm", &[("h", num((m / 60.0).floor())), ("m", num(m % 60.0))])
}

// Formats a clip's length as minutes and seconds, with hours when it runs that long.
pub fn fmt_duration(ms: Option<f64>) -> String {
    let Some(ms) = ms.filter(|ms| ms.is_finite() && *ms > 0.0) else {
        return String::new();
    };
    let total = js_round(ms / 1000.0) as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ------------ Relative Times ------------
// Minutes, hours, days, months and years ago, and calendar days counted in local time rather than 24 hour spans.

// Formats how long ago a moment was, from just now up to years ago.
pub fn fmt_rel_time(ts: f64, now_ms: f64) -> String {
    if !ts.is_finite() {
        return String::new();
    }
    let m = ((now_ms - ts) / 60000.0).floor();
    if m < 1.0 {
        return t("format.justNow");
    }
    if m < 60.0 {
        return tv("format.minutesAgo", &[("n", num(m))]);
    }
    let h = (m / 60.0).floor();
    if h < 24.0 {
        return tv("format.hoursAgo", &[("n", num(h))]);
    }
    ago_in_days((h / 24.0).floor())
}

// Formats a number of days as days, months or years ago.
fn ago_in_days(d: f64) -> String {
    if d < 30.0 {
        tv("format.daysAgo", &[("n", num(d))])
    } else if d < 365.0 {
        tv("format.monthsAgo", &[("n", num((d / 30.0).floor()))])
    } else {
        tv("format.yearsAgo", &[("n", num((d / 365.0).floor()))])
    }
}

// Formats how many calendar days ago a moment was, counting today and yesterday in local time.
pub fn fmt_relative_days(epoch_seconds: Option<f64>, now_ms: f64) -> String {
    let Some(epoch_seconds) = epoch_seconds.filter(|secs| *secs != 0.0 && !secs.is_nan()) else {
        return String::new();
    };
    let (Some(today), Some(then)) = (local(now_ms), local(epoch_seconds * 1000.0)) else {
        return String::new();
    };
    let days = (today.date_naive() - then.date_naive()).num_days();
    match days {
        ..=0 => t("format.today"),
        1 => t("format.yesterday"),
        _ => ago_in_days(days as f64),
    }
}

// Returns a moment in local time, or in UTC while a snapshot run pins the clock.
fn local(ms: f64) -> Option<DateTime<FixedOffset>> {
    if !ms.is_finite() {
        return None;
    }
    if pinned() {
        return Utc.timestamp_millis_opt(ms as i64).single().map(|at| at.fixed_offset());
    }
    Local.timestamp_millis_opt(ms as i64).single().map(|at| at.fixed_offset())
}

// ------------ Clock And Calendar ------------
// The time format setting, and a stamp's local time, date and both in the locale: the user's own Windows format
// while the language follows the system, the language's locale without the user's changes when one is chosen.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeFormat {
    #[default]
    System,
    Twelve,
    TwentyFour,
}

impl TimeFormat {
    // Reads the time format setting, following the system for anything but 12 or 24.
    pub fn parse(value: &str) -> Self {
        match value {
            "12" => TimeFormat::Twelve,
            "24" => TimeFormat::TwentyFour,
            _ => TimeFormat::System,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DateParts {
    pub weekday: bool,
    pub day: bool,
    pub month: bool,
    pub year: bool,
}

// Formats a moment's clock time in the current locale and time format.
pub fn fmt_clock_time(ts: f64, fmt: TimeFormat) -> String {
    clock_in(&Locale::current(), ts, fmt)
}

// Formats a moment's short date and clock time in the current locale.
pub fn fmt_date_time(ts: f64, fmt: TimeFormat) -> String {
    date_time_in(&Locale::current(), ts, fmt)
}

// Formats a moment's date in the current locale with only the parts asked for.
pub fn fmt_date(ts: f64, parts: DateParts) -> String {
    date_in(&Locale::current(), ts, parts)
}

// Formats a number in the current locale with the given fewest and most fraction digits.
pub fn fmt_number(value: f64, min_fraction: usize, max_fraction: usize) -> String {
    number_in(&Locale::current(), value, min_fraction, max_fraction)
}

// Adds the percent sign to a number as the current locale writes it.
pub fn percent_text(number: String) -> String {
    percent_in(&Locale::current(), number)
}

// Tells whether clock times show in 12 hour form for the time format setting.
pub fn hour12(fmt: TimeFormat) -> bool {
    hour12_in(&Locale::current(), fmt)
}

// Formats a clock time in the given locale, falling back to plain hours and minutes.
fn clock_in(locale: &Locale, ts: f64, fmt: TimeFormat) -> String {
    let Some(time) = system_time(ts) else {
        return String::new();
    };
    time_text(locale, &time, fmt).unwrap_or_else(|| format!("{:02}:{:02}", time.wHour, time.wMinute))
}

// Formats a short date and clock time in the given locale, with plain fallbacks when Windows fails.
fn date_time_in(locale: &Locale, ts: f64, fmt: TimeFormat) -> String {
    let Some(time) = system_time(ts) else {
        return String::new();
    };
    let flags = ENUM_DATE_FORMATS_FLAGS(DATE_SHORTDATE.0 | locale.flags());
    let date = filled(|buffer| unsafe {
        GetDateFormatEx(locale.name(), flags, Some(std::ptr::from_ref(&time)), PCWSTR::null(), buffer, PCWSTR::null())
    });
    let date = date.unwrap_or_else(|| format!("{}-{:02}-{:02}", time.wYear, time.wMonth, time.wDay));
    let clock = time_text(locale, &time, fmt).unwrap_or_else(|| format!("{:02}:{:02}", time.wHour, time.wMinute));
    format!("{date}, {clock}")
}

// Asks Windows for a time's text in the locale's format or a fixed 12 or 24 hour picture.
fn time_text(locale: &Locale, time: &SYSTEMTIME, fmt: TimeFormat) -> Option<String> {
    let picture = match fmt {
        TimeFormat::System => None,
        TimeFormat::Twelve => Some(wide("h:mm tt")),
        TimeFormat::TwentyFour => Some(wide("HH:mm")),
    };
    let flags = if picture.is_some() { 0 } else { TIME_NOSECONDS.0 | locale.flags() };
    let picture = picture.as_ref().map_or(PCWSTR::null(), |picture| PCWSTR(picture.as_ptr()));
    filled(|buffer| unsafe {
        GetTimeFormatEx(locale.name(), TIME_FORMAT_FLAGS(flags), Some(std::ptr::from_ref(time)), picture, buffer)
    })
}

// Formats a date from the locale's long date pattern trimmed to the parts asked for.
fn date_in(locale: &Locale, ts: f64, parts: DateParts) -> String {
    let Some(time) = system_time(ts) else {
        return String::new();
    };
    let pattern = locale.text(LOCALE_SLONGDATE).unwrap_or_default();
    let picture = date_picture(&pattern, parts);
    if picture.is_empty() {
        return String::new();
    }
    let picture = wide(&picture);
    let shown = filled(|buffer| unsafe {
        let at = Some(std::ptr::from_ref(&time));
        GetDateFormatEx(locale.name(), ENUM_DATE_FORMATS_FLAGS(0), at, PCWSTR(picture.as_ptr()), buffer, PCWSTR::null())
    });
    shown.unwrap_or_else(|| format!("{}-{:02}-{:02}", time.wYear, time.wMonth, time.wDay))
}

// Tells whether the given locale shows 12 hour time, unless the setting forces a form.
fn hour12_in(locale: &Locale, fmt: TimeFormat) -> bool {
    match fmt {
        TimeFormat::Twelve => true,
        TimeFormat::TwentyFour => false,
        TimeFormat::System => locale.text(LOCALE_STIMEFORMAT).is_some_and(|pattern| {
            pattern.split('\'').step_by(2).any(|unquoted| unquoted.contains('h'))
        }),
    }
}

// Turns a moment into the local Windows system time, or nothing when it is out of range.
fn system_time(ts: f64) -> Option<SYSTEMTIME> {
    let at = local(ts)?;
    let part = |value: u32| u16::try_from(value).ok();
    Some(SYSTEMTIME {
        wYear: u16::try_from(at.year()).ok()?,
        wMonth: part(at.month())?,
        wDayOfWeek: part(at.weekday().num_days_from_sunday())?,
        wDay: part(at.day())?,
        wHour: part(at.hour())?,
        wMinute: part(at.minute())?,
        wSecond: part(at.second())?,
        wMilliseconds: part(at.timestamp_subsec_millis())?,
    })
}

// ------------ Date Pictures ------------
// The locale's long date pattern with only the parts asked for: unwanted fields go with their separators, names get
// short (a numbered month stays a number), and a weekday the pattern lacks goes in front.

#[derive(Clone, Debug, PartialEq)]
enum Element {
    Field(char),
    Literal(String),
}

// Splits a Windows date pattern into fields and literal text, marking named days and months.
fn elements(pattern: &str) -> Vec<Element> {
    let mut out: Vec<Element> = Vec::new();
    let mut chars = pattern.chars().peekable();
    let literal = |out: &mut Vec<Element>, piece: &str| match out.last_mut() {
        Some(Element::Literal(last)) => last.push_str(piece),
        _ => out.push(Element::Literal(piece.to_string())),
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let mut quoted = String::from('\'');
                for inner in chars.by_ref() {
                    quoted.push(inner);
                    if inner == '\'' {
                        break;
                    }
                }
                literal(&mut out, &quoted);
            }
            'd' | 'M' | 'y' | 'g' => {
                let mut run = 1;
                while chars.next_if_eq(&c).is_some() {
                    run += 1;
                }
                let named = run >= 3;
                out.push(Element::Field(match c {
                    'd' if named => 'W',
                    'M' if named => 'N',
                    other => other,
                }));
            }
            other => literal(&mut out, other.encode_utf8(&mut [0; 4])),
        }
    }
    out
}

// Builds a date picture from a long date pattern with only the wanted parts and their separators.
fn date_picture(pattern: &str, parts: DateParts) -> String {
    let wanted = |field: char| match field {
        'W' => parts.weekday,
        'd' => parts.day,
        'M' | 'N' => parts.month,
        'y' => parts.year,
        _ => false,
    };
    let all = elements(pattern);
    let mut kept: Vec<Element> = Vec::new();
    let mut skip_literal = false;
    for (at, element) in all.iter().enumerate() {
        match element {
            Element::Literal(_) if skip_literal => skip_literal = false,
            Element::Literal(piece) => kept.push(Element::Literal(piece.clone())),
            Element::Field(field) if wanted(*field) => kept.push(Element::Field(*field)),
            Element::Field(_) => {
                if matches!(all.get(at + 1), Some(Element::Literal(_))) {
                    skip_literal = true;
                } else if matches!(kept.last(), Some(Element::Literal(piece)) if !piece.contains('\'')) {
                    kept.pop();
                }
            }
        }
    }
    while matches!(kept.first(), Some(Element::Literal(piece)) if !piece.contains('\'')) {
        kept.remove(0);
    }
    while matches!(kept.last(), Some(Element::Literal(piece)) if !piece.contains('\'')) {
        kept.pop();
    }
    if parts.weekday && !kept.contains(&Element::Field('W')) {
        let rest = std::mem::take(&mut kept);
        kept.push(Element::Field('W'));
        if !rest.is_empty() {
            kept.push(Element::Literal(" ".into()));
        }
        kept.extend(rest);
    }
    kept.iter()
        .map(|element| match element {
            Element::Literal(piece) => piece.as_str(),
            Element::Field('W') => "ddd",
            Element::Field('d') => "d",
            Element::Field('N') => "MMM",
            Element::Field('M') => "M",
            Element::Field(_) => "yyyy",
        })
        .collect()
}

// ------------ Numbers ------------
// A number in the locale's digits, separators and grouping, rounded half away from zero to at most the fraction
// digits asked for and showing at least the fewest, as toLocaleString did, and a percent in the locale's pattern.

// Formats a number with the locale's digits, separators and grouping, falling back to plain digits.
fn number_in(locale: &Locale, value: f64, min_fraction: usize, max_fraction: usize) -> String {
    if !value.is_finite() {
        return number_text(value);
    }
    let mut digits = fixed(value, max_fraction.max(min_fraction));
    if let Some(dot) = digits.find('.') {
        while digits.len() - dot - 1 > min_fraction && digits.ends_with('0') {
            digits.pop();
        }
        if digits.ends_with('.') {
            digits.pop();
        }
    }
    let shown = digits.find('.').map_or(0, |dot| digits.len() - dot - 1);
    let mut decimal = wide(&locale.text(LOCALE_SDECIMAL).unwrap_or_else(|| ".".into()));
    let mut thousand = wide(&locale.text(LOCALE_STHOUSAND).unwrap_or_else(|| ",".into()));
    let format = NUMBERFMTW {
        NumDigits: u32::try_from(shown).unwrap_or(0),
        LeadingZero: locale.number(LOCALE_ILZERO).unwrap_or(1),
        Grouping: grouping(&locale.text(LOCALE_SGROUPING).unwrap_or_else(|| "3;0".into())),
        lpDecimalSep: PWSTR(decimal.as_mut_ptr()),
        lpThousandSep: PWSTR(thousand.as_mut_ptr()),
        NegativeOrder: locale.number(LOCALE_INEGNUMBER).unwrap_or(1),
    };
    let value_text = wide(&digits);
    let shown = filled(|buffer| unsafe {
        GetNumberFormatEx(locale.name(), 0, PCWSTR(value_text.as_ptr()), Some(std::ptr::from_ref(&format)), buffer)
    });
    shown.unwrap_or(digits)
}

// Places the percent sign after a number with the spacing the locale's language uses.
fn percent_in(locale: &Locale, number: String) -> String {
    let name = locale.text(LOCALE_SNAME).unwrap_or_default();
    let language = name.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
    match language.as_str() {
        "de" | "es" | "ru" | "sv" => format!("{number}\u{a0}%"),
        "fr" => format!("{number}\u{202f}%"),
        _ => format!("{number}%"),
    }
}

// Turns a Windows grouping pattern like 3;0 into the number the number format expects.
fn grouping(pattern: &str) -> u32 {
    let parts: Vec<&str> = pattern.split(';').collect();
    let (digits, repeats) = match parts.split_last() {
        Some((&"0", rest)) => (rest, true),
        _ => (&parts[..], false),
    };
    let digit = |text: &str| text.trim().parse::<u32>().unwrap_or(0);
    let value = digits.iter().fold(0u32, |sum, part| sum.saturating_mul(10).saturating_add(digit(part)));
    if repeats {
        value
    } else {
        value.saturating_mul(10)
    }
}

// ------------ Windows Locales ------------
// The locale a format uses: none (the user's default) while following the system, else the language's locale
// resolved to a specific one. Every Windows answer is checked; a failed one falls back to plain digits.

struct Locale {
    name: Option<Vec<u16>>,
}

impl Locale {
    // Returns the locale formats use now, pinned to en-US during a snapshot run.
    fn current() -> Self {
        if pinned() {
            return Locale::of(Some("en-US"));
        }
        Locale::of(format_locale().as_deref())
    }

    // Returns the locale for a language tag resolved to a specific one, or the user's default for none.
    fn of(tag: Option<&str>) -> Self {
        let Some(tag) = tag else {
            return Locale { name: None };
        };
        let asked = wide(tag);
        let mut resolved = [0u16; LOCALE_NAME_LENGTH];
        let length = unsafe { ResolveLocaleName(PCWSTR(asked.as_ptr()), Some(&mut resolved)) };
        let found = usize::try_from(length).ok().filter(|length| *length > 1 && *length <= resolved.len());
        let name = found.map_or(asked, |length| resolved[..length].to_vec());
        Locale { name: Some(name) }
    }

    // Returns the locale name to pass to Windows, null for the user's default.
    fn name(&self) -> PCWSTR {
        self.name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()))
    }

    // Returns the flag that ignores the user's own changes when a specific locale is chosen.
    fn flags(&self) -> u32 {
        if self.name.is_some() {
            LOCALE_NOUSEROVERRIDE
        } else {
            0
        }
    }

    // Reads one text value of the locale from Windows, or nothing when the call fails.
    fn text(&self, kind: u32) -> Option<String> {
        filled(|buffer| unsafe { GetLocaleInfoEx(self.name(), kind | self.flags(), buffer) })
    }

    // Reads one number value of the locale from Windows, or nothing when the call fails.
    fn number(&self, kind: u32) -> Option<u32> {
        let mut buffer = [0u16; 2];
        let kind = kind | LOCALE_RETURN_NUMBER | self.flags();
        let length = unsafe { GetLocaleInfoEx(self.name(), kind, Some(&mut buffer)) };
        (length == 2).then(|| u32::from(buffer[0]) | (u32::from(buffer[1]) << 16))
    }
}

// Turns text into a null-terminated wide string for Windows calls.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

// Calls a Windows text function twice, sizing then filling the buffer, and returns its text.
fn filled(call: impl Fn(Option<&mut [u16]>) -> i32) -> Option<String> {
    let size = usize::try_from(call(None)).ok().filter(|size| *size > 0)?;
    let mut buffer = vec![0u16; size];
    let written = usize::try_from(call(Some(&mut buffer))).ok().filter(|written| *written > 0)?;
    let end = written.saturating_sub(1).min(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

// ------------ Inline Formatting ------------
// Discord-style marks inside one line of release notes, read into a small tree: **bold**, __underline__, *italics*,
// ~~strikethrough~~, `code` and [links](https://…), with backslash escapes. Discord's custom emoji codes are dropped.

#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text(String),
    Code(String),
    Bold(Vec<Inline>),
    Underline(Vec<Inline>),
    Italic(Vec<Inline>),
    Strike(Vec<Inline>),
    Link { href: String, children: Vec<Inline> },
}

const ESCAPABLE: &[char] = &['\\', '`', '*', '_', '~', '[', ']', '(', ')', '#', '>', '-'];

enum Mark {
    Escaped(char),
    Code(Range<usize>),
    Bold(Range<usize>),
    Underline(Range<usize>),
    Strike(Range<usize>),
    Italic(Range<usize>),
    Link { label: Range<usize>, href: Range<usize> },
}

// ------------ Reading ------------
// The leftmost mark wins, and at one place the marks are tried in the web's order: escape, code, bold, underline,
// strikethrough, italics by star, italics by underscore between word edges, then a link to an http(s) address.

// Reads one line of release notes into a tree of text and marks, dropping custom emoji first.
pub fn parse_inline(source: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let chars: Vec<char> = without_custom_emoji(source).chars().collect();
    let mut rest: &[char] = &chars;
    while !rest.is_empty() {
        let Some((start, length, mark)) = next_mark(rest) else {
            push_text(&mut out, &collect(rest));
            break;
        };
        push_text(&mut out, &collect(&rest[..start]));
        let inner = |range: Range<usize>| parse_inline(&collect(&rest[range]));
        match mark {
            Mark::Escaped(c) => push_text(&mut out, &c.to_string()),
            Mark::Code(range) => out.push(Inline::Code(collect(&rest[range]))),
            Mark::Bold(range) => out.push(Inline::Bold(inner(range))),
            Mark::Underline(range) => out.push(Inline::Underline(inner(range))),
            Mark::Strike(range) => out.push(Inline::Strike(inner(range))),
            Mark::Italic(range) => out.push(Inline::Italic(inner(range))),
            Mark::Link { label, href } => out.push(Inline::Link { href: collect(&rest[href]), children: inner(label) }),
        }
        rest = &rest[start + length..];
    }
    out
}

// Joins a slice of characters back into a string.
fn collect(chars: &[char]) -> String {
    chars.iter().collect()
}

// Adds text to the tree, merging it into a text node just before and skipping empty text.
fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(Inline::Text(last)) => last.push_str(text),
        _ => out.push(Inline::Text(text.to_string())),
    }
}

// Tells whether a character counts as whitespace at a mark's edge, the byte order mark included.
fn space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

// Finds the leftmost mark in the text with its start, length and kind, or none.
fn next_mark(s: &[char]) -> Option<(usize, usize, Mark)> {
    (0..s.len()).find_map(|at| mark_at(s, at).map(|(length, mark)| (at, length, mark)))
}

// Tries each mark in order at one place and returns the first that opens and closes there.
fn mark_at(s: &[char], at: usize) -> Option<(usize, Mark)> {
    let get = |i: usize| s.get(i).copied();
    let first = get(at)?;
    if first == '\\' {
        if let Some(c) = get(at + 1).filter(|c| ESCAPABLE.contains(c)) {
            return Some((2, Mark::Escaped(c)));
        }
    }
    if first == '`' {
        if let Some(close) = (at + 1..s.len()).find(|&i| s[i] == '`').filter(|&close| close > at + 1) {
            return Some((close + 1 - at, Mark::Code(at + 1..close)));
        }
    }
    for (pair, make) in [('*', Mark::Bold as fn(Range<usize>) -> Mark), ('_', Mark::Underline), ('~', Mark::Strike)] {
        if first == pair && get(at + 1) == Some(pair) {
            let close = (at + 3..s.len().saturating_sub(1)).find(|&i| s[i] == pair && s[i + 1] == pair);
            if let Some(close) = close {
                return Some((close + 2 - at, make(at + 2..close)));
            }
        }
    }
    if first == '*' && get(at + 1).is_some_and(|c| !space(c)) {
        let end = (at + 1..s.len()).find(|&i| !space(s[i]) && get(i + 1) == Some('*'));
        if let Some(end) = end {
            return Some((end + 2 - at, Mark::Italic(at + 1..end + 1)));
        }
    }
    let edge_before = at == 0 || !word(s[at - 1]);
    if first == '_' && edge_before && get(at + 1).is_some_and(|c| !space(c)) {
        let closes = |i: usize| !space(s[i]) && get(i + 1) == Some('_') && get(i + 2).is_none_or(|c| !word(c));
        if let Some(end) = (at + 1..s.len()).find(|&i| closes(i)) {
            return Some((end + 2 - at, Mark::Italic(at + 1..end + 1)));
        }
    }
    if first == '[' {
        return link_at(s, at);
    }
    None
}

// Reads a link to an http or https address at an opening bracket, or none when it is not one.
fn link_at(s: &[char], at: usize) -> Option<(usize, Mark)> {
    let close = (at + 1..s.len()).find(|&i| s[i] == ']').filter(|&close| close > at + 1)?;
    if s.get(close + 1) != Some(&'(') {
        return None;
    }
    let href_start = close + 2;
    let tail: String = s[href_start..].iter().take(8).collect();
    let scheme = ["https://", "http://"].into_iter().find(|scheme| tail.starts_with(scheme))?;
    let body = href_start + scheme.len();
    let href_end = (body..s.len()).find(|&i| space(s[i]) || s[i] == ')').unwrap_or(s.len());
    if href_end == body || s.get(href_end) != Some(&')') {
        return None;
    }
    Some((href_end + 1 - at, Mark::Link { label: at + 1..close, href: href_start..href_end }))
}

// Returns the text with Discord custom emoji codes removed, keeping every other angle bracket.
fn without_custom_emoji(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        match custom_emoji_length(&rest[open..]) {
            Some(length) => rest = &rest[open + length..],
            None => {
                out.push('<');
                rest = &rest[open + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// Gives the length of a Discord custom emoji code at the start of the text, or none.
fn custom_emoji_length(text: &str) -> Option<usize> {
    let body = text.strip_prefix('<')?;
    let body = body.strip_prefix('a').filter(|after| after.starts_with(':')).unwrap_or(body);
    let after_colon = body.strip_prefix(':')?;
    let name = after_colon.find(|c: char| !word(c)).unwrap_or(after_colon.len());
    let after_name = after_colon[name..].strip_prefix(':').filter(|_| name > 0)?;
    let digits = after_name.find(|c: char| !c.is_ascii_digit()).unwrap_or(after_name.len());
    let after_digits = after_name[digits..].strip_prefix('>').filter(|_| digits > 0)?;
    Some(text.len() - after_digits.len())
}

// ------------ Laying Out ------------
// The tree as one string with a styled span per marked piece (byte ranges, as the text kit's runs take them) and the
// links the spans point at, for the formatted-text widget to turn into runs.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub range: Range<usize>,
    pub bold: bool,
    pub underline: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Formatted {
    pub text: String,
    pub spans: Vec<Span>,
    pub links: Vec<String>,
}

// Lays a line of release notes out as one string with styled spans and the links they point at.
pub fn formatted(source: &str) -> Formatted {
    let mut out = Formatted::default();
    lay(&parse_inline(source), &Span::default(), &mut out);
    out
}

// Walks the tree, adding each piece's text with the style its enclosing marks give it.
fn lay(nodes: &[Inline], style: &Span, out: &mut Formatted) {
    for node in nodes {
        let styled = |change: fn(&mut Span)| {
            let mut next = style.clone();
            change(&mut next);
            next
        };
        match node {
            Inline::Text(text) => put(text, style.clone(), out),
            Inline::Code(text) => put(text, styled(|s| s.code = true), out),
            Inline::Bold(children) => lay(children, &styled(|s| s.bold = true), out),
            Inline::Underline(children) => lay(children, &styled(|s| s.underline = true), out),
            Inline::Italic(children) => lay(children, &styled(|s| s.italic = true), out),
            Inline::Strike(children) => lay(children, &styled(|s| s.strike = true), out),
            Inline::Link { href, children } => {
                let mut linked = style.clone();
                linked.link = u32::try_from(out.links.len()).ok();
                out.links.push(href.clone());
                lay(children, &linked, out);
            }
        }
    }
}

// Appends text to the laid-out string and records a span for it unless it is unstyled.
fn put(text: &str, mut span: Span, out: &mut Formatted) {
    let start = out.text.len();
    out.text.push_str(text);
    span.range = start..out.text.len();
    if span != (Span { range: span.range.clone(), ..Span::default() }) {
        out.spans.push(span);
    }
}

// ------------ Shared Clock ------------
// One shared 30 second clock so every "5m ago" label on screen moves together, paused while the window is hidden.
// A snapshot run pins now, the time zone (UTC) and the locale (en-US) to its fixture.

const TICK: Duration = Duration::from_secs(30);

// Returns the current time in milliseconds, or the snapshot's pinned time during a snapshot run.
pub fn now_ms() -> f64 {
    #[cfg(debug_assertions)]
    if let Some(ms) = super::snapshot::now_ms() {
        return ms;
    }
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |since| since.as_millis() as f64)
}

// Tells whether a snapshot run has pinned the clock, time zone and locale.
#[cfg(debug_assertions)]
pub fn pinned() -> bool {
    super::snapshot::active()
}

// Tells whether a snapshot run pinned the clock, which never happens in a release build.
#[cfg(not(debug_assertions))]
pub fn pinned() -> bool {
    false
}

// ------------ Clock Rules ------------
// Who is watching and whether the clock is held, and what each change asks of the timer.

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    Start,
    Stop,
    TickAndStart,
}

#[derive(Default)]
struct Clock {
    watchers: u32,
    suspended: bool,
    running: bool,
}

impl Clock {
    // Adds a watcher and starts the clock if it was the first one and nothing holds it.
    fn watch(&mut self) -> Step {
        self.watchers += 1;
        self.start()
    }

    // Removes a watcher and stops the clock once nobody watches, safe to call too often.
    fn unwatch(&mut self) -> Step {
        self.watchers = self.watchers.saturating_sub(1);
        if self.watchers == 0 && self.running {
            self.running = false;
            return Step::Stop;
        }
        Step::Nothing
    }

    // Holds or releases the clock, ticking at once on release when someone is watching.
    fn suspend(&mut self, value: bool) -> Step {
        if self.suspended == value {
            return Step::Nothing;
        }
        self.suspended = value;
        if value {
            let was = std::mem::take(&mut self.running);
            return if was { Step::Stop } else { Step::Nothing };
        }
        if self.start() == Step::Start {
            Step::TickAndStart
        } else {
            Step::Nothing
        }
    }

    // Starts the clock unless it runs already, is held or has no watchers.
    fn start(&mut self) -> Step {
        if self.running || self.suspended || self.watchers == 0 {
            return Step::Nothing;
        }
        self.running = true;
        Step::Start
    }
}

// ------------ The Timer ------------
// The clock's state on the UI thread, the time it last read, and the one turn per open views window each tick runs.

#[derive(Default)]
struct Shared {
    clock: Clock,
    now: f64,
    timer: Option<Delay>,
}

// Returns the time the shared clock last read, reading the wall clock the first time.
pub fn now(ui: &mut Ui) -> f64 {
    let shared = ui.slot::<Shared>();
    if shared.now == 0.0 {
        shared.now = now_ms();
    }
    shared.now
}

// Starts watching the shared clock for a screen that shows relative times.
pub fn watch_now(ui: &mut Ui) {
    let step = ui.slot::<Shared>().clock.watch();
    if step == Step::Start {
        ui.slot::<Shared>().now = now_ms();
    }
    apply(ui, step);
}

// Stops watching the shared clock, stopping its timer once nobody watches.
pub fn unwatch_now(ui: &mut Ui) {
    let step = ui.slot::<Shared>().clock.unwatch();
    apply(ui, step);
}

// Holds the shared clock while the window is hidden, or releases it with an immediate tick.
pub fn set_now_suspended(ui: &mut Ui, value: bool) {
    let step = ui.slot::<Shared>().clock.suspend(value);
    apply(ui, step);
}

// Arms, cancels or fires the timer as a clock change asks.
fn apply(ui: &mut Ui, step: Step) {
    match step {
        Step::Nothing => {}
        Step::Start => arm(ui, TICK),
        Step::Stop => {
            if let Some(timer) = ui.slot::<Shared>().timer.take() {
                ui.cancel(timer);
            }
        }
        Step::TickAndStart => arm(ui, Duration::ZERO),
    }
}

// Replaces any pending timer with one that ticks after the given delay.
fn arm(ui: &mut Ui, delay: Duration) {
    if let Some(old) = ui.slot::<Shared>().timer.take() {
        ui.cancel(old);
    }
    let timer = ui.after(delay, tick);
    ui.slot::<Shared>().timer = Some(timer);
}

// Reads the time, tells every open views window that now moved and arms the next tick.
fn tick(ui: &mut Ui) {
    let shared = ui.slot::<Shared>();
    shared.timer = None;
    if !shared.clock.running {
        return;
    }
    shared.now = now_ms();
    let windows: Vec<_> = ui.slot::<Windows>().screens.iter().map(|(window, _)| *window).collect();
    for window in windows {
        app::with(ui, window, |cx, _| cx.stores.changed.insert(Changed::NOW));
    }
    if ui.slot::<Shared>().clock.running {
        arm(ui, TICK);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // ------------ Translator Tests ------------
    // translator.test.ts and languages.test.ts: plurals, the English fallback, {placeholders}, the system language
    // pick, the language list, the format locale and the change signal, then the shipped strings themselves.

    fn files() -> Vec<(String, Value)> {
        vec![
            (
                "en".into(),
                json!({
                    "_meta": { "name": "English" },
                    "common": { "close": "Close", "open": "Open {game}" },
                    "files_one": "{count} file",
                    "files_other": "{count} files",
                    "shots_one": "{count} shot",
                    "shots_other": "{count} shots",
                }),
            ),
            (
                "fr".into(),
                json!({
                    "_meta": { "name": "Francais", "englishName": "French", "locale": "fr-FR", "authors": "Ana, Bo" },
                    "common": { "close": "Fermer" },
                    "files_one": "{count} fichier",
                    "files_other": "{count} fichiers",
                }),
            ),
            ("ja".into(), json!({ "_meta": { "name": "Nihongo", "locale": "ja" }, "files_other": "{count} ko" })),
            (
                "de-AT".into(),
                json!({
                    "_meta": { "name": "Deutsch (AT)", "locale": "de-AT" },
                    "common": { "close": "Schliessen" },
                    "files_other": "{count} Dateien",
                }),
            ),
        ]
    }

    fn count(n: f64) -> [(&'static str, Arg); 1] {
        [("count", Arg::Number(n))]
    }

    fn pick(strings: &mut Translator, code: &str) {
        strings.set_language(Some(code), Vec::new);
    }

    fn system(tags: &[&str]) -> impl FnOnce() -> Vec<String> {
        let tags: Vec<String> = tags.iter().map(|tag| tag.to_string()).collect();
        move || tags
    }

    fn shipped() -> Translator {
        let text = include_str!("languages/en.json");
        Translator::new(vec![("en".into(), serde_json::from_str(text).unwrap())])
    }

    #[test]
    fn picks_the_one_or_other_form_by_count() {
        let strings = Translator::new(files());
        assert_eq!(strings.t("files", &count(1.0)), "1 file");
        assert_eq!(strings.t("files", &count(0.0)), "0 files");
        assert_eq!(strings.t("files", &count(7.0)), "7 files");
    }

    #[test]
    fn follows_the_active_languages_plural_rules() {
        let mut strings = Translator::new(files());
        pick(&mut strings, "fr");
        assert_eq!(strings.t("files", &count(0.0)), "0 fichier");
        assert_eq!(strings.t("files", &count(2.0)), "2 fichiers");
    }

    #[test]
    fn uses_the_active_languages_other_when_it_has_no_form_for_the_count() {
        let mut strings = Translator::new(files());
        pick(&mut strings, "de-AT");
        assert_eq!(strings.t("files", &count(1.0)), "1 Dateien");
        pick(&mut strings, "ja");
        assert_eq!(strings.t("files", &count(1.0)), "1 ko");
    }

    #[test]
    fn falls_back_to_the_english_forms_when_the_active_language_has_none() {
        let mut strings = Translator::new(files());
        pick(&mut strings, "fr");
        assert_eq!(strings.t("shots", &count(1.0)), "1 shot");
        assert_eq!(strings.t("shots", &count(3.0)), "3 shots");
    }

    #[test]
    fn knows_a_plural_key_by_its_base_name() {
        let strings = Translator::new(files());
        assert!(strings.has("files"));
        assert!(!strings.has("nothing"));
    }

    #[test]
    fn falls_back_to_english_for_a_key_the_active_language_lacks() {
        let mut strings = Translator::new(files());
        pick(&mut strings, "fr");
        assert_eq!(strings.t("common.close", &[]), "Fermer");
        assert_eq!(strings.t("common.open", &[("game", Arg::Text("Genshin".into()))]), "Open Genshin");
    }

    #[test]
    fn returns_the_key_itself_when_no_language_has_it() {
        let strings = Translator::new(files());
        assert_eq!(strings.t("common.missing", &[]), "common.missing");
    }

    #[test]
    fn fills_placeholders_it_has_values_for_and_leaves_the_rest() {
        let strings = Translator::new(vec![("en".into(), json!({ "line": "{who} has {n} of {total}" }))]);
        let vars = [("who", Arg::Text("Ana".into())), ("n", Arg::Number(3.0))];
        assert_eq!(strings.t("line", &vars), "Ana has 3 of {total}");
        assert_eq!(strings.t("line", &[]), "{who} has {n} of {total}");
        assert_eq!(interpolate("{{n}} {} {n", &vars), "{3} {} {n");
    }

    #[test]
    fn writes_numbers_the_way_javascript_does() {
        assert_eq!(number_text(3.0), "3");
        assert_eq!(number_text(-0.0), "0");
        assert_eq!(number_text(2.5), "2.5");
        assert_eq!(number_text(1_000_000.0), "1000000");
        assert_eq!(number_text(f64::NAN), "NaN");
        assert_eq!(number_text(f64::INFINITY), "Infinity");
    }

    #[test]
    fn lists_english_first_then_by_name_with_each_ones_details() {
        let strings = Translator::new(files());
        let codes: Vec<&str> = strings.languages().iter().map(|l| l.code.as_str()).collect();
        assert_eq!(codes, ["en", "de-AT", "fr", "ja"]);
        let french = strings.languages().iter().find(|l| l.code == "fr").unwrap();
        assert_eq!(
            french,
            &Language {
                code: "fr".into(),
                name: "Francais".into(),
                english_name: "French".into(),
                locale: "fr-FR".into(),
                authors: vec!["Ana".into(), "Bo".into()],
            }
        );
    }

    #[test]
    fn picks_the_system_language_by_exact_tag_then_by_its_base_else_english() {
        let mut by_base = Translator::new(files());
        by_base.set_language(Some(SYSTEM_LANGUAGE), system(&["fr-CA", "en-US"]));
        assert_eq!(by_base.active_language(), "fr");

        let mut exact = Translator::new(files());
        exact.set_language(Some(SYSTEM_LANGUAGE), system(&["de-at"]));
        assert_eq!(exact.active_language(), "de-AT");

        let mut second = Translator::new(files());
        second.set_language(None, system(&["ko-KR", "ja-JP"]));
        assert_eq!(second.active_language(), "ja");

        let mut none = Translator::new(files());
        none.set_language(Some(SYSTEM_LANGUAGE), system(&["ko-KR"]));
        assert_eq!(none.active_language(), "en");
    }

    #[test]
    fn treats_an_unknown_language_as_the_system_one() {
        let mut strings = Translator::new(files());
        strings.set_language(Some("xx"), system(&["fr-FR"]));
        assert_eq!(strings.active_language(), "fr");
        assert_eq!(strings.format_locale(), None);
    }

    #[test]
    fn formats_with_the_chosen_languages_locale_and_with_the_systems_when_following_it() {
        let mut strings = Translator::new(files());
        pick(&mut strings, "fr");
        assert_eq!(strings.format_locale().as_deref(), Some("fr-FR"));
        assert_eq!(strings.active_locale(), "fr-FR");
        strings.set_language(Some(SYSTEM_LANGUAGE), system(&["en-US"]));
        assert_eq!(strings.format_locale(), None);
    }

    #[test]
    fn says_changed_only_when_something_changed() {
        let mut strings = Translator::new(files());
        assert!(strings.set_language(Some("fr"), Vec::new));
        assert!(!strings.set_language(Some("fr"), Vec::new));
        assert!(strings.set_language(Some("ja"), Vec::new));
        assert!(strings.set_language(Some(SYSTEM_LANGUAGE), system(&["ja-JP"])));
        assert!(!strings.set_language(Some(SYSTEM_LANGUAGE), system(&["ja-JP"])));
    }

    #[test]
    fn splits_tags_out_of_a_string_and_leaves_lone_ones_as_text() {
        assert_eq!(
            tagged("Stop · <elapsed></elapsed>"),
            [Tagged::Text("Stop · "), Tagged::Tag { name: "elapsed", chunk: "" }]
        );
        assert_eq!(
            tagged("Press <key>F8</key> now <b>x</i>"),
            [Tagged::Text("Press "), Tagged::Tag { name: "key", chunk: "F8" }, Tagged::Text(" now <b>x</i>")]
        );
        assert_eq!(tagged("a <b>1</b><b>2</b>"), [
            Tagged::Text("a "),
            Tagged::Tag { name: "b", chunk: "1" },
            Tagged::Tag { name: "b", chunk: "2" }
        ]);
    }

    #[test]
    fn sorts_numbers_into_cldr_categories() {
        assert_eq!(plural("en", 1.0), "one");
        assert_eq!(plural("en", 1.5), "other");
        assert_eq!(plural("fr-FR", 1.5), "one");
        assert_eq!(plural("fr", 2_000_000.0), "many");
        assert_eq!(plural("ru", 21.0), "one");
        assert_eq!(plural("ru", 23.0), "few");
        assert_eq!(plural("ru", 11.0), "many");
        assert_eq!(plural("pl", 22.0), "few");
        assert_eq!(plural("pl", 25.0), "many");
        assert_eq!(plural("cs", 3.0), "few");
        assert_eq!(plural("ar", 0.0), "zero");
        assert_eq!(plural("ar", 104.0), "few");
        assert_eq!(plural("ja", 1.0), "other");
        assert_eq!(plural("pt-PT", 0.0), "other");
        assert_eq!(plural("pt-BR", 0.0), "one");
    }

    #[test]
    fn the_shipped_strings_list_english_first() {
        assert_eq!(shipped().languages().first().map(|l| l.code.as_str()), Some("en"));
    }

    #[test]
    fn the_shipped_strings_fill_placeholders() {
        let mut strings = shipped();
        pick(&mut strings, "en");
        let vars = [("h", Arg::Number(2.0)), ("m", Arg::Number(5.0))];
        assert_eq!(strings.t("format.hm", &vars), "2h 5m");
        assert!(!strings.has("format.nope"));
    }

    #[test]
    fn the_shipped_strings_pick_the_plural_form_from_count() {
        let mut strings = shipped();
        pick(&mut strings, "en");
        assert_eq!(strings.t("setup.status.picked", &count(1.0)), "1 game selected");
        assert_eq!(strings.t("setup.status.picked", &count(3.0)), "3 games selected");
        assert!(strings.has("setup.status.picked"));
    }

    #[test]
    fn the_shipped_strings_fall_back_to_english_for_an_unknown_language() {
        let mut strings = shipped();
        strings.set_language(Some("xx-not-shipped"), system(&["xx-not-shipped"]));
        assert_eq!(strings.t("common.cancel", &[]), "Cancel");
    }

    // ------------ Formatting Tests ------------
    // format.test.ts case by case, then the locale formats with the locale pinned so the machine's settings do not
    // matter.

    fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> f64 {
        Local.with_ymd_and_hms(year, month, day, hour, minute, 0).single().unwrap().timestamp_millis() as f64
    }

    fn us() -> Locale {
        Locale::of(Some("en-US"))
    }

    #[test]
    fn bytes_use_decimal_units_and_trim_a_trailing_zero_on_gigabytes() {
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(1500.0), "2 KB");
        assert_eq!(fmt_bytes(25_400_000.0), "25 MB");
        assert_eq!(fmt_bytes(3_000_000_000.0), "3 GB");
        assert_eq!(fmt_bytes(3_450_000_000.0), "3.5 GB");
        assert_eq!(fmt_bytes(10_000_000_000.0), "10 GB");
    }

    #[test]
    fn bytes_move_up_a_unit_when_rounding_would_reach_a_thousand() {
        assert_eq!(fmt_bytes(0.0), "0 B");
        assert_eq!(fmt_bytes(999.0), "999 B");
        assert_eq!(fmt_bytes(999_400.0), "999 KB");
        assert_eq!(fmt_bytes(999_500.0), "1 MB");
        assert_eq!(fmt_bytes(3_000_000.0), "3 MB");
        assert_eq!(fmt_bytes(999_400_000.0), "999 MB");
        assert_eq!(fmt_bytes(999_950_000.0), "1 GB");
    }

    #[test]
    fn bytes_switch_to_terabytes_instead_of_showing_a_thousand_gigabytes() {
        assert_eq!(fmt_bytes(999_400_000_000.0), "999.4 GB");
        assert_eq!(fmt_bytes(999_500_000_000.0), "1 TB");
        assert_eq!(fmt_bytes(1_834_200_000_000.0), "1.8 TB");
        assert_eq!(fmt_bytes(3_500_000_000_000.0), "3.5 TB");
    }

    #[test]
    fn speed_is_empty_when_idle_and_never_shows_zero_kilobytes() {
        assert_eq!(fmt_speed(0.0), "");
        assert_eq!(fmt_speed(200.0), "1 KB/s");
        assert_eq!(fmt_speed(450_000.0), "450 KB/s");
        assert_eq!(fmt_speed(2_500_000.0), "2.5 MB/s");
        assert_eq!(fmt_speed(42_000_000.0), "42 MB/s");
    }

    #[test]
    fn speed_moves_up_a_unit_or_drops_the_decimal_when_rounding_would_reach_the_next_step() {
        assert_eq!(fmt_speed(999_400.0), "999 KB/s");
        assert_eq!(fmt_speed(999_600.0), "1.0 MB/s");
        assert_eq!(fmt_speed(9_940_000.0), "9.9 MB/s");
        assert_eq!(fmt_speed(9_970_000.0), "10 MB/s");
        assert_eq!(fmt_speed(10_000_000.0), "10 MB/s");
    }

    #[test]
    fn eta_drops_fractions_and_shows_minutes_only_when_there_are_any() {
        assert_eq!(fmt_eta(0.0), "");
        assert_eq!(fmt_eta(9.9), "9s");
        assert_eq!(fmt_eta(125.0), "2m 5s");
    }

    #[test]
    fn eta_switches_to_hours_and_minutes_at_an_hour_and_is_empty_for_nonsense() {
        assert_eq!(fmt_eta(-3.0), "");
        assert_eq!(fmt_eta(f64::INFINITY), "");
        assert_eq!(fmt_eta(f64::NAN), "");
        assert_eq!(fmt_eta(59.0), "59s");
        assert_eq!(fmt_eta(61.0), "1m 1s");
        assert_eq!(fmt_eta(3599.0), "59m 59s");
        assert_eq!(fmt_eta(3600.0), "1h 0m");
        assert_eq!(fmt_eta(3661.0), "1h 1m");
        assert_eq!(fmt_eta(18_000.0), "5h 0m");
    }

    #[test]
    fn hours_and_minutes_round_to_whole_minutes() {
        assert_eq!(fmt_hm(0.0), "0m");
        assert_eq!(fmt_hm(0.4), "0m");
        assert_eq!(fmt_hm(59.6), "1h 0m");
        assert_eq!(fmt_hm(135.0), "2h 15m");
        assert_eq!(fmt_hm(45.0), "45m");
        assert_eq!(fmt_hm(59.4), "59m");
        assert_eq!(fmt_hm(65.0), "1h 5m");
        assert_eq!(fmt_hm(-5.0), "0m");
        assert_eq!(fmt_hm(f64::NAN), "0m");
    }

    #[test]
    fn relative_time_steps_from_minutes_to_hours_to_days_months_and_years() {
        let now = 10_000_000_000.0;
        let day = 86_400_000.0;
        assert_eq!(fmt_rel_time(now - 30_000.0, now), "just now");
        assert_eq!(fmt_rel_time(now - 5.0 * 60_000.0, now), "5m ago");
        assert_eq!(fmt_rel_time(now - 3.0 * 3_600_000.0, now), "3h ago");
        assert_eq!(fmt_rel_time(now - 50.0 * 3_600_000.0, now), "2d ago");
        assert_eq!(fmt_rel_time(now - 29.0 * day, now), "29d ago");
        assert_eq!(fmt_rel_time(now - 45.0 * day, now), "1mo ago");
        assert_eq!(fmt_rel_time(now - 212.0 * day, now), "7mo ago");
        assert_eq!(fmt_rel_time(now - 400.0 * day, now), "1y ago");
        assert_eq!(fmt_rel_time(now - 800.0 * day, now), "2y ago");
        assert_eq!(fmt_rel_time(f64::NAN, now), "");
    }

    #[test]
    fn relative_days_name_today_and_yesterday_then_count_days_months_and_years() {
        let now_ms = 1_000_000.0 * 86_400_000.0;
        let days_ago = |d: f64| Some(now_ms / 1000.0 - d * 86_400.0);
        assert_eq!(fmt_relative_days(None, now_ms), "");
        assert_eq!(fmt_relative_days(days_ago(0.0), now_ms), "today");
        assert_eq!(fmt_relative_days(days_ago(1.0), now_ms), "yesterday");
        assert_eq!(fmt_relative_days(days_ago(12.0), now_ms), "12d ago");
        assert_eq!(fmt_relative_days(days_ago(95.0), now_ms), "3mo ago");
        assert_eq!(fmt_relative_days(days_ago(800.0), now_ms), "2y ago");
    }

    #[test]
    fn relative_days_count_calendar_days_in_local_time_rather_than_24_hour_spans() {
        let secs = |ms: f64| Some(ms / 1000.0);
        assert_eq!(fmt_relative_days(secs(at(2026, 3, 14, 23, 0)), at(2026, 3, 15, 9, 0)), "yesterday");
        assert_eq!(fmt_relative_days(secs(at(2026, 3, 15, 0, 0)), at(2026, 3, 15, 23, 0)), "today");
        assert_eq!(fmt_relative_days(secs(at(2026, 3, 13, 23, 0)), at(2026, 3, 15, 5, 0)), "2d ago");
    }

    #[test]
    fn durations_pad_seconds_always_and_minutes_only_when_there_are_hours() {
        assert_eq!(fmt_duration(None), "");
        assert_eq!(fmt_duration(Some(0.0)), "");
        assert_eq!(fmt_duration(Some(65_000.0)), "1:05");
        assert_eq!(fmt_duration(Some(3_723_000.0)), "1:02:03");
    }

    #[test]
    fn compact_counts_keep_one_decimal_below_ten_thousand() {
        assert_eq!(fmt_compact(999.0), "999");
        assert_eq!(fmt_compact(1_250.0), "1.3k");
        assert_eq!(fmt_compact(12_600.0), "13k");
    }

    #[test]
    fn compact_counts_switch_to_millions_and_never_show_10_0k_or_1000k() {
        assert_eq!(fmt_compact(1_000.0), "1k");
        assert_eq!(fmt_compact(9_999.0), "10k");
        assert_eq!(fmt_compact(999_499.0), "999k");
        assert_eq!(fmt_compact(999_999.0), "1M");
        assert_eq!(fmt_compact(1_500_000.0), "1.5M");
        assert_eq!(fmt_compact(2_345_000.0), "2.3M");
        assert_eq!(fmt_compact(12_400_000.0), "12M");
    }

    #[test]
    fn fixed_rounds_like_javascripts_to_fixed() {
        assert_eq!(fixed(1.25, 1), "1.3");
        assert_eq!(fixed(2.345, 1), "2.3");
        assert_eq!(fixed(9.95, 1), "9.9");
        assert_eq!(fixed(0.99995, 1), "1.0");
        assert_eq!(fixed(99.96, 1), "100.0");
        assert_eq!(fixed(2.5, 0), "3");
        assert_eq!(fixed(-0.04, 1), "-0.0");
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_round(0.49999999999999994), 0.0);
    }

    #[test]
    fn the_time_format_setting_reads_its_three_values() {
        assert_eq!(TimeFormat::parse("12"), TimeFormat::Twelve);
        assert_eq!(TimeFormat::parse("24"), TimeFormat::TwentyFour);
        assert_eq!(TimeFormat::parse("system"), TimeFormat::System);
        assert_eq!(TimeFormat::parse(""), TimeFormat::System);
    }

    #[test]
    fn clock_times_follow_the_time_format_in_a_pinned_locale() {
        let ts = at(2026, 3, 14, 15, 5);
        assert_eq!(clock_in(&us(), ts, TimeFormat::Twelve), "3:05 PM");
        assert_eq!(clock_in(&us(), ts, TimeFormat::TwentyFour), "15:05");
        assert_eq!(clock_in(&us(), ts, TimeFormat::System), "3:05 PM");
        assert_eq!(clock_in(&us(), at(2026, 3, 14, 3, 7), TimeFormat::TwentyFour), "03:07");
        assert_eq!(clock_in(&Locale::of(Some("en")), ts, TimeFormat::System), "3:05 PM");
        assert_eq!(clock_in(&us(), f64::NAN, TimeFormat::System), "");
    }

    #[test]
    fn date_times_join_the_short_date_and_the_clock() {
        let ts = at(2026, 3, 14, 15, 5);
        assert_eq!(date_time_in(&us(), ts, TimeFormat::Twelve), "3/14/2026, 3:05 PM");
        assert_eq!(date_time_in(&Locale::of(Some("en-GB")), ts, TimeFormat::TwentyFour), "14/03/2026, 15:05");
    }

    #[test]
    fn dates_show_only_the_parts_asked_for_in_the_locales_order() {
        let ts = at(2026, 3, 14, 12, 0);
        let full = DateParts { weekday: false, day: true, month: true, year: true };
        let tip = DateParts { weekday: true, day: true, month: true, year: false };
        let weekday = DateParts { weekday: true, ..DateParts::default() };
        assert_eq!(date_in(&us(), ts, full), "Mar 14, 2026");
        assert_eq!(date_in(&us(), ts, tip), "Sat, Mar 14");
        assert_eq!(date_in(&us(), ts, weekday), "Sat");
        assert_eq!(date_in(&Locale::of(Some("en-GB")), ts, full), "14 Mar 2026");
        assert_eq!(date_in(&us(), ts, DateParts::default()), "");
    }

    #[test]
    fn date_pictures_drop_fields_with_their_separators() {
        let day_month = DateParts { day: true, month: true, ..DateParts::default() };
        let year_month = DateParts { month: true, year: true, ..DateParts::default() };
        let tip = DateParts { weekday: true, day: true, month: true, year: false };
        assert_eq!(date_picture("dddd, MMMM d, yyyy", day_month), "MMM d");
        assert_eq!(date_picture("dddd, d. MMMM yyyy", tip), "ddd, d. MMM");
        assert_eq!(date_picture("yyyy'年'M'月'd'日'", day_month), "M'月'd'日'");
        assert_eq!(date_picture("yyyy'年'M'月'd'日'", year_month), "yyyy'年'M'月'");
        assert_eq!(date_picture("dd MMMM yyyy", tip), "ddd d MMM");
        assert_eq!(date_picture("gg yyyy", year_month), "yyyy");
    }

    #[test]
    fn numbers_use_the_locales_separators_and_fraction_limits() {
        assert_eq!(number_in(&us(), 1_234_567.891, 0, 3), "1,234,567.891");
        assert_eq!(number_in(&us(), 12.345, 1, 1), "12.3");
        assert_eq!(number_in(&us(), 7.0, 1, 1), "7.0");
        assert_eq!(number_in(&us(), 2.5, 0, 0), "3");
        assert_eq!(number_in(&us(), 1500.0, 0, 3), "1,500");
        assert_eq!(number_in(&us(), -1234.5, 0, 3), "-1,234.5");
        assert_eq!(number_in(&Locale::of(Some("de-DE")), 1234.5, 0, 3), "1.234,5");
    }

    #[test]
    fn a_percent_follows_the_locales_pattern() {
        assert_eq!(percent_in(&us(), "12.5".into()), "12.5%");
        assert_eq!(percent_in(&Locale::of(Some("de-DE")), "12,5".into()), "12,5\u{a0}%");
        assert_eq!(percent_in(&Locale::of(Some("fr-FR")), "12,5".into()), "12,5\u{202f}%");
    }

    #[test]
    fn grouping_patterns_become_windows_numbers() {
        assert_eq!(grouping("3;0"), 3);
        assert_eq!(grouping("3;2;0"), 32);
        assert_eq!(grouping("3"), 30);
        assert_eq!(grouping(""), 0);
    }

    #[test]
    fn hour12_follows_the_setting_then_the_locale() {
        assert!(hour12_in(&us(), TimeFormat::Twelve));
        assert!(!hour12_in(&us(), TimeFormat::TwentyFour));
        assert!(hour12_in(&us(), TimeFormat::System));
        assert!(!hour12_in(&Locale::of(Some("de-DE")), TimeFormat::System));
    }

    // ------------ Inline Formatting Tests ------------
    // inlineFormat.test.ts: marks, nesting, arrows and snake_case, links, escapes, custom emoji and lone marks, then
    // the laid-out string with its spans.

    fn show(nodes: &[Inline]) -> String {
        nodes
            .iter()
            .map(|node| match node {
                Inline::Text(text) => text.clone(),
                Inline::Code(text) => format!("<code>{text}</code>"),
                Inline::Link { href, children } => format!("<a {href}>{}</a>", show(children)),
                Inline::Bold(children) => format!("<b>{}</b>", show(children)),
                Inline::Underline(children) => format!("<u>{}</u>", show(children)),
                Inline::Italic(children) => format!("<i>{}</i>", show(children)),
                Inline::Strike(children) => format!("<s>{}</s>", show(children)),
            })
            .collect()
    }

    fn read(source: &str) -> String {
        show(&parse_inline(source))
    }

    #[test]
    fn reads_discords_marks_nested_ones_included() {
        assert_eq!(read("**About** has a __Banner__ at the top"), "<b>About</b> has a <u>Banner</u> at the top");
        assert_eq!(read("*one* _two_ ~~three~~ `four`"), "<i>one</i> <i>two</i> <s>three</s> <code>four</code>");
        assert_eq!(read("**__both__**"), "<b><u>both</u></b>");
    }

    #[test]
    fn leaves_arrows_dashes_and_snake_case_alone() {
        assert_eq!(read("__Settings --> About__"), "<u>Settings --> About</u>");
        assert_eq!(read("Peebify-Launcher and snake_case_name"), "Peebify-Launcher and snake_case_name");
    }

    #[test]
    fn reads_links_honours_escapes_and_drops_discords_custom_emoji() {
        assert_eq!(read("[site](https://peebify.net)"), "<a https://peebify.net>site</a>");
        assert_eq!(read("\\*not italic\\*"), "*not italic*");
        assert_eq!(read("Done <:peebify_hi:1234567890>"), "Done ");
        assert_eq!(read("<a:wave:42>hi <b>"), "hi <b>");
        assert_eq!(read("[site](ftp://x) [a](http://b c)"), "[site](ftp://x) [a](http://b c)");
    }

    #[test]
    fn keeps_a_lone_mark_as_plain_text() {
        assert_eq!(read("5 * 3 and a ** pair"), "5 * 3 and a ** pair");
        assert_eq!(read("``"), "``");
    }

    #[test]
    fn lays_the_marks_out_as_spans_over_one_string() {
        let laid = formatted("Hi **bold [x](https://a.b)** `c`");
        assert_eq!(laid.text, "Hi bold x c");
        assert_eq!(laid.links, ["https://a.b"]);
        assert_eq!(
            laid.spans,
            [
                Span { range: 3..8, bold: true, ..Span::default() },
                Span { range: 8..9, bold: true, link: Some(0), ..Span::default() },
                Span { range: 10..11, code: true, ..Span::default() },
            ]
        );
    }

    // ------------ Shared Clock Tests ------------
    // The clock runs only while someone watches and nothing holds it, and coming back from a hold ticks at once.

    #[test]
    fn the_first_watcher_starts_it_and_the_last_one_stops_it() {
        let mut clock = Clock::default();
        assert_eq!(clock.watch(), Step::Start);
        assert_eq!(clock.watch(), Step::Nothing);
        assert_eq!(clock.unwatch(), Step::Nothing);
        assert_eq!(clock.unwatch(), Step::Stop);
        assert_eq!(clock.unwatch(), Step::Nothing);
        assert_eq!(clock.watch(), Step::Start);
    }

    #[test]
    fn a_hold_stops_it_and_its_end_ticks_at_once() {
        let mut clock = Clock::default();
        clock.watch();
        assert_eq!(clock.suspend(true), Step::Stop);
        assert_eq!(clock.suspend(true), Step::Nothing);
        assert_eq!(clock.watch(), Step::Nothing);
        assert_eq!(clock.suspend(false), Step::TickAndStart);
        assert!(clock.running);
    }

    #[test]
    fn nobody_watching_means_no_tick_after_a_hold() {
        let mut clock = Clock::default();
        assert_eq!(clock.suspend(true), Step::Nothing);
        assert_eq!(clock.suspend(false), Step::Nothing);
        assert!(!clock.running);
    }

    #[test]
    fn the_wall_clock_reads_milliseconds() {
        assert!(now_ms() > 1_700_000_000_000.0);
    }
}

#[cfg(test)]
mod i18n_tests {
    use std::collections::{BTreeSet, HashMap, HashSet};
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::*;

    // ------------ Strings Tests ------------
    // The table and its pieces, then the key check: every key the views ask for exists, every English string is used,
    // and each translation keeps English's placeholders, tags and plural sets.

    const DYNAMIC: &[&str] = &[
        "app.jobDone.text.",
        "app.jobDone.title.",
        "app.jobFailed.title.",
        "downloads.outcome.",
        "games.",
        "settings.items.shaderBackground.options.",
        "settings.items.shaderBeforeLaunch.options.",
        "shaders.buckets.",
        "shaders.failure.",
        "shaders.options.groups.",
        "shaders.queue.warning.",
        "shaders.record.block.",
        "shaders.record.phase.",
        "shaders.views.",
    ];
    const PLURAL: &[&str] = &["zero", "one", "two", "few", "many", "other"];
    const ASKS: &[&str] = &["t", "tv", "rich"];
    const RUST_QUOTES: &[(char, Option<&str>)] = &[('"', Some("{"))];

    type Strings = HashMap<String, String>;

    // ------------ Sources ------------
    // The views' code above its tests, the launcher's lib.rs and the HUD's file.

    fn src() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
    }

    fn languages_folder() -> PathBuf {
        src().join("views").join("languages")
    }

    fn files_under(folder: &Path, wanted: &dyn Fn(&Path) -> bool, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_under(&path, wanted, found);
            } else if wanted(&path) {
                found.push(path);
            }
        }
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

    fn rust_code() -> Vec<(PathBuf, String)> {
        let mut paths = Vec::new();
        let rust = |path: &Path| {
            path.extension().is_some_and(|ext| ext == "rs") && path.file_name().is_some_and(|name| name != "tests.rs")
        };
        files_under(&src().join("views"), &rust, &mut paths);
        assert!(paths.len() >= 20, "the views folder was not found");
        paths.push(src().join("lib.rs"));
        paths.push(src().join("views").join("mod.rs"));
        paths.push(src().join("backend").join("overlay").join("hud.rs"));
        paths
            .into_iter()
            .map(|path| {
                let text = std::fs::read_to_string(&path).unwrap();
                let code = above_tests(&text).to_string();
                (path, code)
            })
            .collect()
    }

    // ------------ String Files ------------
    // Each file's leaves, the placeholders and tags in a string, and what a translation must keep from English.

    fn load(path: &Path) -> Value {
        let text = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap()
    }

    fn leaves(dict: &Value, prefix: &str, out: &mut Strings, errors: &mut Vec<String>) {
        let Value::Object(map) = dict else {
            errors.push(format!("{prefix}: a language file must be a group of keys"));
            return;
        };
        for (name, value) in map {
            let key = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
            match value {
                Value::String(text) => {
                    out.insert(key, text.clone());
                }
                Value::Object(_) => leaves(value, &key, out, errors),
                other => errors.push(format!("{key}: value must be text or a group of keys, not {other}")),
            }
        }
    }

    fn strings_of(dict: &Value) -> (Strings, Vec<String>) {
        let (mut out, mut errors) = (Strings::new(), Vec::new());
        leaves(dict, "", &mut out, &mut errors);
        (out, errors)
    }

    fn english() -> Strings {
        let (strings, errors) = strings_of(&load(&languages_folder().join("en.json")));
        assert!(errors.is_empty(), "{errors:#?}");
        strings
    }

    fn plural_base(key: &str) -> Option<&str> {
        let (base, form) = key.rsplit_once('_')?;
        PLURAL.contains(&form).then_some(base)
    }

    fn exists(strings: &Strings, key: &str) -> bool {
        strings.contains_key(key) || strings.contains_key(&format!("{key}_other"))
    }

    fn words_between(text: &str, open: char, close: char) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for (at, c) in text.char_indices() {
            if c != open {
                continue;
            }
            let rest = &text[at + 1..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len());
            if end > 0 && rest[end..].starts_with(close) {
                found.insert(rest[..end].to_string());
            }
        }
        found
    }

    fn translation_problems(en: &Strings, other: &Strings) -> Vec<String> {
        let mut problems = Vec::new();
        if other.get("_meta.name").is_none_or(|name| name.is_empty()) {
            problems.push("_meta.name is missing".to_string());
        }
        let mut keys: Vec<&String> = other.keys().filter(|key| !key.starts_with("_meta.")).collect();
        keys.sort();
        for key in keys {
            let value = &other[key];
            let plural_source = || plural_base(key).and_then(|base| en.get(&format!("{base}_other")));
            let Some(source) = en.get(key).or_else(plural_source) else {
                problems.push(format!("{key}: not in en.json"));
                continue;
            };
            let wanted = words_between(source, '{', '}');
            for name in words_between(value, '{', '}').difference(&wanted) {
                problems.push(format!("{key}: {{{name}}} is not a placeholder in English"));
            }
            let (want_tags, have_tags) = (words_between(source, '<', '>'), words_between(value, '<', '>'));
            for tag in have_tags.difference(&want_tags) {
                problems.push(format!("{key}: <{tag}> is not a tag in English"));
            }
            for tag in want_tags.difference(&have_tags) {
                problems.push(format!("{key}: <{tag}> is missing"));
            }
        }
        problems
    }

    fn plural_problems(strings: &Strings) -> Vec<String> {
        let bases: BTreeSet<&str> = strings.keys().filter_map(|key| plural_base(key)).collect();
        bases
            .into_iter()
            .filter(|base| !strings.contains_key(&format!("{base}_other")))
            .map(|base| format!("{base}: has plural forms but no {base}_other"))
            .collect()
    }

    // ------------ Usage ------------
    // A key is used when it, its plural base or a prefix it starts with is quoted in the code; t, tv and rich ask.

    #[derive(Default)]
    struct Uses {
        exact: HashSet<String>,
        prefixes: HashSet<String>,
    }

    fn keyish(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
    }

    impl Uses {
        fn scan(&mut self, text: &str, quotes: &[(char, Option<&str>)]) {
            for (at, c) in text.char_indices() {
                let Some((quote, opener)) = quotes.iter().find(|(quote, _)| *quote == c) else {
                    continue;
                };
                let rest = &text[at + 1..];
                let end = rest.find(|c: char| !keyish(c)).unwrap_or(rest.len());
                if end == 0 {
                    continue;
                }
                let (word, after) = rest.split_at(end);
                if after.starts_with(*quote) {
                    self.exact.insert(word.to_string());
                } else if opener.is_some_and(|open| after.starts_with(open)) && word.contains('.') {
                    self.prefixes.insert(word.to_string());
                }
            }
        }

        fn has(&self, key: &str) -> bool {
            let base = plural_base(key).unwrap_or(key);
            self.exact.contains(key)
                || self.exact.contains(base)
                || self.prefixes.iter().any(|prefix| key.starts_with(prefix.as_str()))
                || DYNAMIC.iter().any(|prefix| key.starts_with(prefix))
        }
    }

    fn asked_keys(code: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for ask in ASKS {
            let call = format!("{ask}(");
            for (at, _) in code.match_indices(&call) {
                let before = code[..at].chars().next_back();
                if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    continue;
                }
                let rest = code[at + call.len()..].trim_start();
                let Some(quoted) = rest.strip_prefix('"') else {
                    continue;
                };
                if let Some(end) = quoted.find('"') {
                    keys.push(quoted[..end].to_string());
                }
            }
        }
        keys
    }

    // ------------ The Key Check ------------
    // Every language file is valid and embedded, every asked key exists, every English string is used, and every
    // translation matches English.

    #[test]
    fn every_language_file_is_valid_and_embedded() {
        let mut paths = Vec::new();
        files_under(&languages_folder(), &|path: &Path| path.extension().is_some_and(|ext| ext == "json"), &mut paths);
        let mut codes: Vec<String> =
            paths.iter().map(|path| path.file_stem().unwrap().to_string_lossy().into_owned()).collect();
        codes.sort();
        let mut embedded: Vec<String> = FILES.iter().map(|(code, _)| code.to_string()).collect();
        embedded.sort();
        assert_eq!(codes, embedded, "every file in views/languages must be in FILES");
        for path in &paths {
            let (_, errors) = strings_of(&load(path));
            assert!(errors.is_empty(), "{}: {errors:#?}", path.display());
        }
        assert_eq!(parsed().len(), FILES.len());
    }

    #[test]
    fn every_key_the_views_ask_for_exists() {
        let en = english();
        let mut missing = Vec::new();
        for (path, code) in rust_code() {
            for key in asked_keys(&code) {
                if !exists(&en, &key) {
                    missing.push(format!("{}: \"{key}\" is not in en.json", path.display()));
                }
            }
        }
        assert!(missing.is_empty(), "{missing:#?}");
    }

    #[test]
    fn every_english_string_is_used() {
        let mut uses = Uses::default();
        for (_, code) in rust_code() {
            uses.scan(&code, RUST_QUOTES);
        }
        let mut unused: Vec<String> =
            english().into_keys().filter(|key| !key.starts_with("_meta.") && !uses.has(key)).collect();
        unused.sort();
        assert!(unused.is_empty(), "in en.json but not used anywhere: {unused:#?}");
    }

    #[test]
    fn every_translation_keeps_englishs_placeholders_tags_and_plural_sets() {
        let en = english();
        let mut problems = plural_problems(&en);
        let mut paths = Vec::new();
        let translation = |path: &Path| {
            path.extension().is_some_and(|ext| ext == "json") && path.file_name().is_some_and(|name| name != "en.json")
        };
        files_under(&languages_folder(), &translation, &mut paths);
        for path in paths {
            let (strings, errors) = strings_of(&load(&path));
            let found = errors.into_iter().chain(translation_problems(&en, &strings)).chain(plural_problems(&strings));
            problems.extend(found.map(|problem| format!("{}: {problem}", path.display())));
        }
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn the_checks_catch_a_broken_translation() {
        let en = strings_of(&json!({
            "a": { "open": "Open {game}", "pending_other": "Press <key>{key}</key>" },
            "files_one": "{count} file",
            "files_other": "{count} files",
        }))
        .0;
        let (fr, errors) = strings_of(&json!({
            "a": { "open": "Ouvrir {jeu}", "pending_few": "Appuyez <b>{key}</b>", "list": [1] },
            "files_one": "{count} fichier",
            "gone": "x",
        }));
        assert_eq!(errors, ["a.list: value must be text or a group of keys, not [1]"]);
        assert_eq!(
            translation_problems(&en, &fr),
            [
                "_meta.name is missing",
                "a.open: {jeu} is not a placeholder in English",
                "a.pending_few: <b> is not a tag in English",
                "a.pending_few: <key> is missing",
                "gone: not in en.json",
            ]
        );
        assert_eq!(
            plural_problems(&fr),
            ["a.pending: has plural forms but no a.pending_other", "files: has plural forms but no files_other"]
        );
        assert!(plural_problems(&en).is_empty());
    }

    #[test]
    fn the_usage_scan_reads_literals_prefixes_and_asked_keys() {
        let mut uses = Uses::default();
        uses.scan(r#"let a = t("common.close"); format!("mods.tabs.{tab}"); "Open {game}""#, RUST_QUOTES);
        uses.scan(r#"x = t("home.play"); y = format!("app.jobDone.title.{kind}"); z = "ui.tip""#, RUST_QUOTES);
        assert!(uses.has("common.close") && uses.has("home.play") && uses.has("ui.tip"));
        assert!(uses.has("mods.tabs.browse") && uses.has("app.jobDone.title.install"));
        assert!(uses.has("games.genshin.name") && !uses.has("common.open"));
        uses.scan(r#""files""#, RUST_QUOTES);
        assert!(uses.has("files_one") && uses.has("files_other"));
        let code = r#"tv( "format.hm", &[]); i18n::rich("a.b", v); fmt("not.this"); t(&format!("x.{y}")); t(key)"#;
        assert_eq!(asked_keys(code), ["format.hm", "a.b"]);
    }

    // ------------ The Table ------------
    // Lookups, pieces, the field menu's words and the language setting on the shipped strings.

    #[test]
    fn looks_strings_up_in_the_shipped_table() {
        assert_eq!(t("common.cancel"), "Cancel");
        assert_eq!(tv("setup.status.picked", &[("count", Arg::Number(3.0))]), "3 games selected");
        assert_eq!(tv("format.hm", &[("h", Arg::Number(2.0)), ("m", Arg::Number(5.0))]), "2h 5m");
        assert_eq!(t("format.nope"), "format.nope");
        assert!(has("setup.status.picked") && has("common.cancel") && !has("format.nope"));
        assert_eq!(languages().first().map(|language| language.code.clone()).as_deref(), Some("en"));
    }

    #[test]
    fn rich_strings_come_back_in_pieces() {
        assert_eq!(
            rich("overlay.captures.stopRecording", &[]),
            [Piece::Text("Stop recording · ".into()), Piece::Timer]
        );
        let pending = rich("overlay.mods.pending", &[("count", Arg::Number(2.0)), ("key", Arg::Text("F8".into()))]);
        assert_eq!(pending.first(), Some(&Piece::Text("2 changes saved. Press ".into())));
        assert_eq!(pending.get(1), Some(&Piece::Chip("F8".into())));
        assert!(matches!(pending.get(2), Some(Piece::Text(rest)) if rest.starts_with(" in the game")));
        assert_eq!(rich("common.cancel", &[]), [Piece::Text("Cancel".into())]);
    }

    #[test]
    fn the_field_menu_words_come_from_the_table() {
        let words = menu_words();
        assert_eq!(
            [words.cut.as_str(), words.copy.as_str(), words.paste.as_str(), words.select_all.as_str()],
            ["Cut", "Copy", "Paste", "Select all"]
        );
    }

    #[test]
    fn the_language_setting_moves_the_format_locale() {
        set_language("en");
        assert_eq!(active_language(), "en");
        assert_eq!(format_locale().as_deref(), Some("en"));
        assert_eq!(text_language(), "en");
        assert!(set_language(SYSTEM_LANGUAGE));
        assert!(!set_language(SYSTEM_LANGUAGE));
        assert_eq!(format_locale(), None);
        assert_eq!(active_language(), "en");
        assert!(set_language("en"));
        assert!(set_language("xx-not-shipped"));
        assert_eq!(format_locale(), None);
    }

    #[test]
    fn reads_the_systems_display_languages() {
        assert!(system_languages().iter().all(|tag| !tag.is_empty() && !tag.contains('\0')));
    }
}
