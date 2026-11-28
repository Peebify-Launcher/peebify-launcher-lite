// ------------ Inline Formatting ------------
// Discord-style marks inside one line of release notes, read into a small tree: **bold**, __underline__, *italics*,
// ~~strikethrough~~, `code` and [links](https://…), with backslash escapes. Discord's custom emoji codes are dropped.

use std::ops::Range;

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

// Tells whether a character can be part of a placeholder or tag name.
fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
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

// ------------ Tests ------------
// inlineFormat.test.ts: marks, nesting, arrows and snake_case, links, escapes, custom emoji and lone marks, then the
// laid-out string with its spans.

#[cfg(test)]
mod tests {
    use super::*;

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
}
