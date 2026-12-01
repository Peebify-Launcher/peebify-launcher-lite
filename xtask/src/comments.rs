// ------------ Comment Checker ------------
// Checks every Rust file in the workspace, or in the folder it is given, against the comment rule and lists what
// breaks it (cargo xtask comments [<folder>]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

const KINDS: [&str; 8] = ["noHeader", "longBlock", "missing", "multi", "doc", "trailing", "inBody", "crlf"];
const SKIPPED_DIRS: [&str; 2] = ["target", "dist"];
const CRATE_ROOTS: [&str; 4] = ["lib.rs", "main.rs", "mod.rs", "build.rs"];
const NOT_MACROS: [&str; 12] =
    ["if", "while", "match", "return", "in", "else", "let", "mut", "break", "loop", "yield", "as"];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Ident,
    Punct,
    Literal,
}

struct Token {
    kind: Kind,
    text: String,
    line: usize,
    end: usize,
}

struct Comment {
    line: usize,
    end: usize,
    text: String,
    block: bool,
    trailing: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Blank,
    Code,
    Attr,
    Comment,
    Header,
}

#[derive(Clone, Copy, Default)]
struct Frame {
    body: bool,
    test: bool,
    mac: bool,
    opened: Option<usize>,
}

struct FnItem {
    line: usize,
    name: String,
    checked: bool,
    nested: bool,
}

#[derive(Default)]
struct Parsed {
    fns: Vec<FnItem>,
    bodies: Vec<(usize, usize)>,
    attrs: Vec<bool>,
    test_mods: Vec<String>,
    preamble: usize,
}

struct Violation {
    line: usize,
    kind: &'static str,
    reason: String,
}

#[derive(Default)]
struct Report {
    violations: Vec<Violation>,
    body_notes: usize,
    test_mods: Vec<String>,
}

impl Token {
    // Tells whether this is the given word or punctuation, never a literal that happens to read the same.
    fn is(&self, text: &str) -> bool {
        self.kind != Kind::Literal && self.text == text
    }
}

impl Report {
    // Adds one problem of the given kind at a line.
    fn add(&mut self, line: usize, kind: &'static str, reason: String) {
        self.violations.push(Violation { line, kind, reason });
    }
}

// ------------ Command ------------

// Checks the Rust files of the workspace or a given folder, prints each problem and a count per kind, and fails on any.
pub fn main(args: &[String]) {
    let root = match args {
        [] => crate::repo_root(),
        [folder] if !folder.starts_with('-') => folder_root(folder),
        _ => crate::fail("comments", "usage: cargo xtask comments [<folder>]"),
    };
    let mut checked = Vec::new();
    let mut declared = HashSet::new();
    for path in rust_files(&root) {
        let rel = crate::rel(&root, &path);
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| crate::fail("comments", &format!("{rel} could not be read: {e}")));
        let report = check(&src, is_test_path(&rel));
        declared.extend(report.test_mods.iter().flat_map(|name| test_module_files(&path, name)));
        checked.push((path, rel, src, report));
    }
    let mut counts = [0usize; KINDS.len()];
    let mut notes = 0;
    for (path, rel, src, report) in &checked {
        let rechecked = (declared.contains(path) && !is_test_path(rel)).then(|| check(src, true));
        let report = rechecked.as_ref().unwrap_or(report);
        for v in &report.violations {
            println!("{rel}:{}: {}: {}", v.line, v.kind, v.reason);
            counts[KINDS.iter().position(|k| *k == v.kind).unwrap_or(0)] += 1;
        }
        notes += report.body_notes;
    }
    println!("[comments] {} files checked", checked.len());
    for (kind, count) in KINDS.iter().zip(counts) {
        println!("  {kind:<10} {count}");
    }
    println!("  {:<10} {notes} single comment lines inside function bodies, allowed (not a failure)", "bodyNotes");
    let total: usize = counts.iter().sum();
    if total > 0 {
        crate::fail("comments", &format!("{total} problems"));
    }
    println!("[comments] no problems");
}

// Returns the folder to check, failing when the path is not a folder.
fn folder_root(folder: &str) -> PathBuf {
    let path = PathBuf::from(folder);
    if !path.is_dir() {
        crate::fail("comments", &format!("{folder} is not a folder"));
    }
    path
}

// Lists the folder's Rust files in path order, leaving out build output, dist and hidden folders.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return files };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() && !name.starts_with('.') && !SKIPPED_DIRS.contains(&name.as_str()) {
            files.extend(rust_files(&path));
        } else if kind.is_file() && name.ends_with(".rs") {
            files.push(path);
        }
    }
    files.sort();
    files
}

// Tells whether a file holds only tests, by its name or a tests folder on its repo-relative path.
fn is_test_path(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    parts.last() == Some(&"tests.rs") || parts[..parts.len() - 1].contains(&"tests")
}

// Returns the two files a `mod name;` line in this file can point to.
fn test_module_files(file: &Path, name: &str) -> [PathBuf; 2] {
    let file_name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let in_bin = file.parent().and_then(Path::file_name).is_some_and(|n| n == "bin");
    let dir = match file.parent() {
        Some(parent) if in_bin || CRATE_ROOTS.contains(&file_name.as_str()) => parent.to_path_buf(),
        _ => file.with_extension(""),
    };
    [dir.join(format!("{name}.rs")), dir.join(name).join("mod.rs")]
}

// ------------ Checks ------------

// Checks one file's source against the comment rule, treating every function in it as a test when told to.
fn check(src: &str, file_test: bool) -> Report {
    let text = src.strip_prefix('\u{feff}').unwrap_or(src).replace("\r\n", "\n");
    let (tokens, comments) = lex(&text);
    let parsed = parse(&tokens, file_test);
    let lines = line_kinds(&text, &tokens, &comments, &parsed.attrs);
    let mut report = Report { test_mods: parsed.test_mods, ..Default::default() };
    if src.contains("\r\n") {
        report.add(1, "crlf", "the file has CRLF line endings".into());
    }
    for c in &comments {
        if let Some(what) = doc_kind(c) {
            report.add(c.line, "doc", format!("{what}; use a plain // line"));
        }
        if c.trailing {
            report.add(c.line, "trailing", "a comment after code on the same line".into());
        }
    }
    let claimed = check_functions(&lines, &parsed.fns, &mut report);
    check_headers(&lines, &claimed, parsed.preamble, &mut report);
    check_bodies(&lines, &parsed.bodies, &mut report);
    report.violations.sort_by_key(|v| v.line);
    report
}

// Names the kind of doc or block comment this is, or nothing for a plain // line.
fn doc_kind(c: &Comment) -> Option<&'static str> {
    let t = c.text.as_str();
    if c.block {
        return Some(match t {
            _ if t.starts_with("/*!") => "a /*! */ doc comment",
            _ if t.starts_with("/**") && !t.starts_with("/***") && !t.starts_with("/**/") => "a /** */ doc comment",
            _ => "a block comment",
        });
    }
    if t.starts_with("//!") {
        Some("a //! doc comment")
    } else if t.starts_with("///") && !t.starts_with("////") {
        Some("a /// doc comment")
    } else {
        None
    }
}

// Tells whether a comment line is a `// ------------ Title ------------` header.
fn is_header(text: &str) -> bool {
    let Some(rest) = text.trim_end().strip_prefix("// ") else { return false };
    let title = rest.trim_start_matches('-');
    let inner = title.trim_end_matches('-');
    let (lead, tail) = (rest.len() - title.len(), title.len() - inner.len());
    lead >= 3 && tail >= 3 && inner.starts_with(' ') && inner.ends_with(' ') && !inner.trim().is_empty()
}

// Reports each checked function without exactly one comment line above it, and returns the lines functions claim.
fn check_functions(lines: &[Line], fns: &[FnItem], report: &mut Report) -> HashSet<usize> {
    let mut claimed = HashSet::new();
    for f in fns.iter().filter(|f| !f.nested) {
        let mut above = Vec::new();
        let mut under_header = false;
        let mut l = f.line - 1;
        while l > 0 {
            match lines[l] {
                Line::Attr => {}
                Line::Comment => above.push(l),
                Line::Header => {
                    under_header = true;
                    break;
                }
                Line::Blank | Line::Code => break,
            }
            l -= 1;
        }
        if under_header {
            above.truncate(1);
        }
        if f.checked {
            match above.len() {
                0 => report.add(f.line, "missing", format!("fn {} has no comment line above it", f.name)),
                1 => {}
                n => report.add(
                    f.line,
                    "multi",
                    format!("fn {} has {n} comment lines above it; merge them into one", f.name),
                ),
            }
        }
        claimed.extend(above);
    }
    claimed
}

// Reports a file not opening with a titled header and description (after any inner attributes) and long sections.
fn check_headers(lines: &[Line], claimed: &HashSet<usize>, preamble: usize, report: &mut Report) {
    let first = if preamble == 0 || lines.get(1) == Some(&Line::Header) {
        1
    } else {
        (preamble + 1..lines.len()).find(|l| lines[*l] != Line::Blank).unwrap_or(1)
    };
    if lines.get(first) != Some(&Line::Header) {
        report.add(
            first,
            "noHeader",
            "the file does not start with a `// ------------ Title ------------` line".into(),
        );
    }
    for l in (1..lines.len()).filter(|l| lines[*l] == Line::Header) {
        let n = (l + 1..lines.len()).take_while(|k| lines[*k] == Line::Comment && !claimed.contains(k)).count();
        match (l == first, n) {
            (true, 0) => report.add(l, "noHeader", "the title has no description line under it".into()),
            (true, 3..) => report.add(l, "noHeader", format!("the title has {n} description lines; the most is two")),
            (false, 3..) => {
                report.add(l, "longBlock", format!("the section header has {n} description lines; the most is two"))
            }
            _ => {}
        }
    }
}

// Reports runs of two or more comment lines inside function bodies and counts the single lines as notes.
fn check_bodies(lines: &[Line], bodies: &[(usize, usize)], report: &mut Report) {
    let mut inside = vec![false; lines.len()];
    for &(open, close) in bodies {
        if close > open + 1 {
            inside[open + 1..close].fill(true);
        }
    }
    let mut l = 1;
    while l < lines.len() {
        let run =
            (l..lines.len()).take_while(|k| inside[*k] && matches!(lines[*k], Line::Comment | Line::Header)).count();
        match run {
            0 => {}
            1 => report.body_notes += 1,
            n => report.add(l, "inBody", format!("{n} comment lines in a row inside a function body; the most is one")),
        }
        l += run.max(1);
    }
}

// Sorts each line, numbered from one, into blank, code, attribute, comment or section header.
fn line_kinds(text: &str, tokens: &[Token], comments: &[Comment], attrs: &[bool]) -> Vec<Line> {
    let mut lines = vec![Line::Blank; text.matches('\n').count() + 2];
    for (token, _) in tokens.iter().zip(attrs).filter(|(_, attr)| **attr) {
        lines[token.line..=token.end].fill(Line::Attr);
    }
    for (token, _) in tokens.iter().zip(attrs).filter(|(_, attr)| !**attr) {
        lines[token.line..=token.end].fill(Line::Code);
    }
    for c in comments {
        for l in c.line..=c.end {
            if lines[l] == Line::Blank {
                lines[l] = if !c.block && is_header(&c.text) { Line::Header } else { Line::Comment };
            }
        }
    }
    lines
}

// ------------ Parser ------------

// Walks the tokens to find each function, its body, the attributes and the test modules, tracking what encloses them.
fn parse(tokens: &[Token], file_test: bool) -> Parsed {
    let mut parsed = Parsed { attrs: vec![false; tokens.len()], ..Default::default() };
    let mut stack: Vec<Frame> = Vec::new();
    let mut pending_test: Option<usize> = None;
    let mut pending_fn: Option<(usize, bool)> = None;
    let mut pending_macro = false;
    let mut i = 0;
    while i < tokens.len() {
        let token = &tokens[i];
        let outer = stack.last().copied().unwrap_or_default();
        if token.is("#") {
            if let Some((open, close)) = attribute_span(tokens, i) {
                if open == i + 2 && parsed.attrs[..i].iter().all(|a| *a) {
                    parsed.preamble = tokens[close].end;
                }
                parsed.attrs[i..=close].fill(true);
                if open == i + 1 && is_test_attribute(&tokens[open + 1..close]) {
                    pending_test = Some(stack.len());
                }
                i = close + 1;
                continue;
            }
        }
        match (token.kind, token.text.as_str()) {
            (Kind::Punct, "{" | "(" | "[") => {
                let mut frame = Frame { mac: outer.mac || pending_macro, opened: None, ..outer };
                if token.is("{") {
                    if let Some((_, test)) = pending_fn.filter(|(depth, _)| *depth == stack.len()) {
                        pending_fn = None;
                        frame.body = true;
                        frame.test |= test;
                        frame.opened = Some(token.line);
                    } else if pending_test.take().is_some() {
                        frame.test = true;
                    }
                }
                pending_macro = false;
                stack.push(frame);
            }
            (Kind::Punct, "}" | ")" | "]") => {
                if let Some(Frame { opened: Some(line), .. }) = stack.pop() {
                    parsed.bodies.push((line, token.line));
                }
                if pending_test.is_some_and(|depth| depth > stack.len()) {
                    pending_test = None;
                }
            }
            (Kind::Punct, ";") => {
                if pending_fn.is_some_and(|(depth, _)| depth == stack.len()) {
                    pending_fn = None;
                }
                if pending_test.take().is_some()
                    && i >= 2
                    && tokens[i - 2].is("mod")
                    && tokens[i - 1].kind == Kind::Ident
                {
                    parsed.test_mods.push(tokens[i - 1].text.clone());
                }
            }
            (Kind::Ident, "fn") if !outer.mac && tokens.get(i + 1).is_some_and(|n| n.kind == Kind::Ident) => {
                let test = file_test || outer.test || pending_test.take().is_some();
                let name = tokens[i + 1].text.clone();
                parsed.fns.push(FnItem { line: token.line, name, checked: !test && !outer.body, nested: outer.body });
                pending_fn = Some((stack.len(), test));
            }
            (Kind::Ident, _) if opens_macro(tokens, i) => pending_macro = true,
            _ => {}
        }
        i += 1;
    }
    parsed
}

// Returns where an attribute's brackets open and close, for a `#[...]` or `#![...]` starting at this token.
fn attribute_span(tokens: &[Token], i: usize) -> Option<(usize, usize)> {
    let open = if tokens.get(i + 1)?.is("!") { i + 2 } else { i + 1 };
    if !tokens.get(open)?.is("[") {
        return None;
    }
    let mut depth = 0usize;
    for (k, t) in tokens.iter().enumerate().skip(open) {
        if t.is("[") || t.is("(") || t.is("{") {
            depth += 1;
        } else if t.is("]") || t.is(")") || t.is("}") {
            depth -= 1;
            if depth == 0 {
                return Some((open, k));
            }
        }
    }
    None
}

// Tells whether an attribute marks a test: #[test], #[tokio::test] or a cfg that needs the test build.
fn is_test_attribute(inner: &[Token]) -> bool {
    let path_len = inner.iter().take_while(|t| t.kind == Kind::Ident || t.is(":")).count();
    let path: Vec<&str> = inner[..path_len].iter().filter(|t| t.kind == Kind::Ident).map(|t| t.text.as_str()).collect();
    let rest = &inner[path_len..];
    match path.as_slice() {
        ["cfg"] => rest.iter().any(|t| t.is("test")) && !rest.iter().any(|t| t.is("not")),
        [.., "test"] => true,
        _ => false,
    }
}

// Tells whether the word at this token starts a macro call or a macro_rules definition.
fn opens_macro(tokens: &[Token], i: usize) -> bool {
    let opener = |k: usize| tokens.get(i + k).is_some_and(|t| t.is("{") || t.is("(") || t.is("["));
    let bang = tokens.get(i + 1).is_some_and(|t| t.is("!"));
    bang && !NOT_MACROS.contains(&tokens[i].text.as_str()) && (opener(2) || tokens[i].is("macro_rules") && opener(3))
}

// ------------ Lexer ------------

// Splits source into tokens and comments, stepping over string, raw string and char literals whole.
fn lex(text: &str) -> (Vec<Token>, Vec<Comment>) {
    let c: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut comments = Vec::new();
    let mut line = 1;
    let mut last_token_line = 0;
    let mut i = 0;
    while i < c.len() {
        let (start, start_line) = (i, line);
        let ch = c[i];
        if ch == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && matches!(c.get(i + 1), Some('/' | '*')) {
            let block = c[i + 1] == '*';
            i = if block { block_comment_end(&c, i, &mut line) } else { line_end(&c, i) };
            let text = c[start..i].iter().collect();
            comments.push(Comment {
                line: start_line,
                end: line,
                text,
                block,
                trailing: last_token_line == start_line,
            });
            continue;
        }
        let kind = if ch == '"' {
            i = string_end(&c, i + 1, &mut line);
            Kind::Literal
        } else if ch == '\'' {
            i = quote_end(&c, i);
            Kind::Literal
        } else if is_word(ch) && !ch.is_ascii_digit() {
            i = word_end(&c, i);
            let word: String = c[start..i].iter().collect();
            if matches!(word.as_str(), "r" | "br" | "cr") && raw_string_starts(&c, i) {
                i = raw_string_end(&c, i, &mut line);
                Kind::Literal
            } else {
                if word == "r" && c.get(i) == Some(&'#') && c.get(i + 1).is_some_and(|n| is_word(*n)) {
                    i = word_end(&c, i + 1);
                }
                Kind::Ident
            }
        } else if ch.is_ascii_digit() {
            i = number_end(&c, i);
            Kind::Literal
        } else {
            i += 1;
            Kind::Punct
        };
        tokens.push(Token { kind, text: c[start..i].iter().collect(), line: start_line, end: line });
        last_token_line = line;
    }
    (tokens, comments)
}

// Tells whether a char can be part of a word: letters, digits and underscores.
fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

// Returns the index just past the word starting here.
fn word_end(c: &[char], mut i: usize) -> usize {
    while i < c.len() && is_word(c[i]) {
        i += 1;
    }
    i
}

// Returns the index just past a number, taking in a decimal point only when a digit follows it.
fn number_end(c: &[char], i: usize) -> usize {
    let mut i = word_end(c, i);
    while c.get(i) == Some(&'.') && c.get(i + 1).is_some_and(char::is_ascii_digit) {
        i = word_end(c, i + 1);
    }
    i
}

// Returns the index of the newline that ends this line, or the end of the text.
fn line_end(c: &[char], mut i: usize) -> usize {
    while i < c.len() && c[i] != '\n' {
        i += 1;
    }
    i
}

// Returns the index just past a block comment, counting its nested comments and its lines.
fn block_comment_end(c: &[char], mut i: usize, line: &mut usize) -> usize {
    let mut depth = 0usize;
    while i < c.len() {
        if c[i] == '/' && c.get(i + 1) == Some(&'*') {
            depth += 1;
            i += 2;
        } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            *line += usize::from(c[i] == '\n');
            i += 1;
        }
    }
    i
}

// Returns the index just past a quoted string whose opening quote is just before `i`, honouring escapes.
fn string_end(c: &[char], mut i: usize, line: &mut usize) -> usize {
    while i < c.len() {
        match c[i] {
            '\\' => {
                *line += usize::from(c.get(i + 1) == Some(&'\n'));
                i += 2;
            }
            '"' => return i + 1,
            ch => {
                *line += usize::from(ch == '\n');
                i += 1;
            }
        }
    }
    i
}

// Tells whether a raw string's hashes and opening quote follow its `r`, `br` or `cr` prefix.
fn raw_string_starts(c: &[char], mut i: usize) -> bool {
    while c.get(i) == Some(&'#') {
        i += 1;
    }
    c.get(i) == Some(&'"')
}

// Returns the index just past a raw string whose hashes start at `i`, ending at a quote with as many hashes.
fn raw_string_end(c: &[char], mut i: usize, line: &mut usize) -> usize {
    let hashes = c[i..].iter().take_while(|ch| **ch == '#').count();
    i += hashes + 1;
    while i < c.len() {
        if c[i] == '"' && c[i + 1..].iter().take(hashes).filter(|ch| **ch == '#').count() == hashes {
            return i + 1 + hashes;
        }
        *line += usize::from(c[i] == '\n');
        i += 1;
    }
    i
}

// Returns the index just past a char literal, or past a lifetime or label when the quote starts one.
fn quote_end(c: &[char], i: usize) -> usize {
    if c.get(i + 1) == Some(&'\\') {
        let close = (i + 3..c.len()).find(|k| c[*k] == '\'' || c[*k] == '\n').unwrap_or(c.len());
        return (close + 1).min(c.len());
    }
    if c.get(i + 2) == Some(&'\'') {
        return i + 3;
    }
    word_end(c, i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(lines: &[&str]) -> Vec<&'static str> {
        check(&lines.join("\n"), false).violations.iter().map(|v| v.kind).collect()
    }

    fn file(body: &[&str]) -> Vec<String> {
        let mut lines = vec![
            "// ------------ Sample ------------".to_string(),
            "// A file for the checker's tests.".into(),
            "".into(),
        ];
        lines.extend(body.iter().map(|l| l.to_string()));
        lines
    }

    fn file_kinds(body: &[&str]) -> Vec<&'static str> {
        kinds(&file(body).iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn a_clean_file_passes() {
        let found = file_kinds(&[
            "// Returns one.",
            "#[inline]",
            "#[allow(",
            "    dead_code",
            ")]",
            "pub fn one() -> u32 {",
            "    1",
            "}",
        ]);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn functions_need_exactly_one_line() {
        assert_eq!(file_kinds(&["fn a() {}"]), ["missing"]);
        assert_eq!(file_kinds(&["// Does a.", "// And more.", "fn a() {}"]), ["multi"]);
        assert_eq!(file_kinds(&["// Does a.", "", "fn a() {}"]), ["missing"]);
        assert_eq!(file_kinds(&["// Does a.", "fn a() {}", "fn b() {}"]), ["missing"]);
    }

    #[test]
    fn traits_impls_and_foreign_functions_count() {
        let found = file_kinds(&[
            "trait T {",
            "    fn a(&self);",
            "}",
            "impl S {",
            "    fn b(&self) {}",
            "}",
            "extern \"system\" {",
            "    fn C();",
            "}",
        ]);
        assert_eq!(found, ["missing", "missing", "missing"]);
    }

    #[test]
    fn fn_pointer_types_are_not_functions() {
        assert!(file_kinds(&["type F = fn(u8) -> u8;", "struct S { f: unsafe extern \"C\" fn() }"]).is_empty());
    }

    #[test]
    fn tests_nested_functions_closures_and_macros_need_no_line() {
        let found = file_kinds(&[
            "// Runs.",
            "fn run() {",
            "    fn inner() {}",
            "    let add = |a: u8| a + 1;",
            "}",
            "macro_rules! make {",
            "    () => { fn made() {} };",
            "}",
            "#[test]",
            "fn alone() {}",
            "#[cfg(test)]",
            "mod tests {",
            "    fn helper() {}",
            "    #[tokio::test(flavor = \"multi_thread\")]",
            "    async fn works() {}",
            "}",
        ]);
        assert!(found.is_empty(), "{found:?}");
        assert!(check("fn a() {}", true).violations.iter().all(|v| v.kind != "missing"));
    }

    #[test]
    fn cfg_not_test_is_not_a_test() {
        assert_eq!(file_kinds(&["#[cfg(not(test))]", "fn a() {}"]), ["missing"]);
    }

    #[test]
    fn literals_hide_comment_marks_and_braces() {
        let found = file_kinds(&[
            "// Returns text.",
            "fn text() -> Vec<&'static str> {",
            "    let a = \"// not a comment { \\\" }\";",
            "    let b = r#\"// raw \" } { \"#;",
            "    let c = b\"// bytes {\";",
            "    let d = ['{', '\"', '\\'', '\\u{7b}'];",
            "    'outer: loop { break 'outer; }",
            "    vec![a, b]",
            "}",
            "fn after() {}",
        ]);
        assert_eq!(found, ["missing"]);
    }

    #[test]
    fn multi_line_strings_keep_the_line_count() {
        let found = file_kinds(&[
            "// Returns text.",
            "fn text() -> &'static str {",
            "    \"a",
            "// b",
            "c\"",
            "}",
            "fn x() {}",
        ]);
        assert_eq!(found, ["missing"]);
    }

    #[test]
    fn doc_block_and_trailing_comments_are_reported() {
        let found = file_kinds(&[
            "/// Doc.",
            "fn a() {}",
            "//! Inner.",
            "/* block */",
            "/** Doc. */",
            "const X: u8 = 1; // why",
        ]);
        assert_eq!(found, ["doc", "doc", "doc", "doc", "trailing"]);
    }

    #[test]
    fn one_body_line_is_a_note_and_two_fail() {
        let report = check(
            &file(&[
                "// Runs.",
                "fn run() {",
                "    // A driver quirk.",
                "    go();",
                "    // One.",
                "    // Two.",
                "}",
            ])
            .join("\n"),
            false,
        );
        let found: Vec<_> = report.violations.iter().map(|v| (v.kind, v.line)).collect();
        assert_eq!(found, [("inBody", 8)]);
        assert_eq!(report.body_notes, 1);
    }

    #[test]
    fn headers_are_checked() {
        assert_eq!(kinds(&["fn a() {}"]), ["missing", "noHeader"]);
        assert_eq!(kinds(&["// ------------ T ------------", "", "use x;"]), ["noHeader"]);
        assert_eq!(kinds(&["// ------------ T ------------", "// 1.", "// 2.", "// 3."]), ["noHeader"]);
        assert_eq!(
            file_kinds(&["// ------------ Part ------------", "// 1.", "// 2.", "// 3.", "", "use x;"]),
            ["longBlock"]
        );
        assert!(
            file_kinds(&["// ------------ Part ------------", "// Says what.", "// Does a.", "fn a() {}"]).is_empty()
        );
        assert!(file_kinds(&["// ------------ Part ------------", "", "// Does a.", "fn a() {}"]).is_empty());
    }

    #[test]
    fn inner_attributes_may_come_before_the_header() {
        let found = kinds(&[
            "#![windows_subsystem = \"windows\"]",
            "#![allow(",
            "    unused",
            ")]",
            "",
            "// ------------ T ------------",
            "// D.",
        ]);
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(kinds(&["#[derive(Debug)]", "", "// ------------ T ------------", "// D."]), ["noHeader"]);
        assert!(kinds(&["// ------------ T ------------", "// D.", "", "#![allow(unused)]"]).is_empty());
    }

    #[test]
    fn crlf_is_reported_once() {
        let found = check("// ------------ T ------------\r\n// D.\r\n\r\n// Does a.\r\nfn a() {}\r\n", false);
        assert_eq!(found.violations.iter().map(|v| v.kind).collect::<Vec<_>>(), ["crlf"]);
    }

    #[test]
    fn out_of_line_test_modules_are_found() {
        let report = check(
            &file(&["#[cfg(test)]", "mod testing;", "#[cfg(test)]", "mod tests;", "mod real;"]).join("\n"),
            false,
        );
        assert_eq!(report.test_mods, ["testing", "tests"]);
        assert!(
            is_test_path("ui/text/tests.rs") && is_test_path("helpers/tests/run.rs") && !is_test_path("ui/tests_x.rs")
        );
    }
}
