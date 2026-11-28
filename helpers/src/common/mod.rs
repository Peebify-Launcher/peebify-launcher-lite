// ------------ Common Helpers ------------
// What several helpers share: wide strings for Windows calls, JSON text escaping for the lines they print, and the
// one-line result the elevated GPU tool leaves for the launcher.

pub mod errbuf;

#[cfg(windows)]
pub mod cmdline;
#[cfg(windows)]
pub mod process;
#[cfg(windows)]
pub mod section;

// Turns the text into a zero-terminated wide string for Windows calls.
pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(core::iter::once(0)).collect()
}

// Escapes quotes, backslashes and control characters so the text fits inside a JSON string.
pub fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

// Builds the one-line JSON result with the ok flag and the escaped message.
pub fn result_line(ok: bool, message: &str) -> String {
    format!(r#"{{"ok":{ok},"message":"{}"}}"#, json_escape(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_line_escapes_quotes_backslashes_and_control_characters() {
        assert_eq!(result_line(true, ""), r#"{"ok":true,"message":""}"#);
        assert_eq!(
            result_line(false, "say \"hi\" in C:\\x\n\tnow\u{1}"),
            r#"{"ok":false,"message":"say \"hi\" in C:\\x\u000a\u0009now\u0001"}"#
        );
        assert_eq!(result_line(false, "caf\u{e9}"), "{\"ok\":false,\"message\":\"caf\u{e9}\"}");
        assert!(!result_line(false, "one\r\ntwo").contains(['\r', '\n']));
    }
}
