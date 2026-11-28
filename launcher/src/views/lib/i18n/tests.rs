// ------------ Strings Tests ------------
// The table and its pieces, then the key check: every key the views ask for exists, every English string is used, and
// each translation keeps English's placeholders, tags and plural sets.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;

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
// The views' code above its tests, the launcher's lib.rs and the HUD's two files.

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
    assert!(paths.len() >= 30, "the views folder was not found");
    paths.push(src().join("lib.rs"));
    paths.push(src().join("backend").join("overlay").join("hud.rs"));
    paths.push(src().join("backend").join("overlay").join("hud_rules.rs"));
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
