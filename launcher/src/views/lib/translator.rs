// ------------ Translator ------------
// Looks strings up in language files: the chosen language, falling back to English, with plurals and {placeholders}.
// views/lib/i18n.rs holds the launcher's one table, built from every file in views/languages.

use std::cmp::Ordering;
use std::collections::HashMap;

use serde_json::Value;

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

// ------------ Tests ------------
// translator.test.ts and languages.test.ts: plurals, the English fallback, {placeholders}, the system language pick,
// the language list, the format locale and the change signal, then the shipped strings themselves.

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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
        let text = include_str!("../languages/en.json");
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
}
