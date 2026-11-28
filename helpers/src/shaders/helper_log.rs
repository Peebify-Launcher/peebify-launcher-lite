// ------------ Recorder Logs ------------
// The recorder helper's and DLL's text logs beside the recording, their names and the lines the launcher looks for: one
// capped writer of stamped lines with the user folder masked, and readers for the last failure and each line's message.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG_NAME: &str = "recorder-helper.log";
pub const LOG_LIMIT: usize = 256 * 1024;
pub const FAILED_PREFIX: &str = "failed: ";
pub const DLL_LOG_NAME: &str = "recorder.log";
pub const DLL_LOG_OLDER: &str = "recorder.old.log";
pub const DLL_LOG_MARK: &str = "---- recorder started";
pub const EARLY_ROOTS_LINE: &str = " pipelines left out because their root signature was made before recording";
pub const NO_PIPELINES_LINE: &str = "hooked, root signatures seen but no pipelines: the game builds them another way";
pub const PIPELINES_AFTER_ALL_LINE: &str = "the game made its first pipeline after all";
pub const LIMIT_REACHED_LINE: &str = " MB limit, so nothing new is saved";
pub const DLL_LOG_KEPT: u64 = LOG_LIMIT as u64 / 2;
pub const PROFILE_TOKEN: &str = "%USERPROFILE%";

const RESERVE: usize = 160;
const LIMIT_LINE: &str = "the log reached its size limit, so later lines are not kept";
const STAMP_SHAPE: &[u8; 24] = b"0000-00-00T00:00:00.000Z";
const MIN_PROFILE: usize = 4;

static PROFILES: OnceLock<Vec<String>> = OnceLock::new();

// Returns the helper log path that sits beside the recording.
pub fn log_path_for(recording: &Path) -> PathBuf {
    recording.with_file_name(LOG_NAME)
}

// Formats Unix milliseconds as an ISO UTC time with milliseconds.
pub fn timestamp(unix_millis: u64) -> String {
    let days = (unix_millis / 86_400_000) as i64;
    let in_day = unix_millis % 86_400_000;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    )
}

// Returns the current time in Unix milliseconds, or zero when the clock is before 1970.
fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

// ------------ Masking The User Folder ------------
// The Windows user folder, in any case and either separator, JSON-escaped, as a file URL or by its 8.3 name, is written
// as %USERPROFILE% where the whole name ends. An elevated helper is told the launcher's folder, as its own can differ.

// Returns the user folder and its short 8.3 form to mask, or nothing when it is too short.
fn folder_forms(folder: &str) -> Vec<String> {
    let folder = folder.trim().trim_end_matches(['\\', '/']);
    if folder.chars().count() < MIN_PROFILE {
        return Vec::new();
    }
    let mut forms = vec![folder.to_string()];
    if let Some(short) = short_name(folder) {
        let short = short.trim_end_matches(['\\', '/']).to_string();
        if short.chars().count() >= MIN_PROFILE && !short.eq_ignore_ascii_case(folder) {
            forms.push(short);
        }
    }
    forms
}

// Returns the folder's short 8.3 name from Windows, or none when it has none.
#[cfg(windows)]
fn short_name(folder: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = std::ffi::OsStr::new(folder).encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 1024];
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    (length > 0 && length < buffer.len()).then(|| String::from_utf16_lossy(&buffer[..length]))
}

// Returns none, since short 8.3 names exist only on Windows.
#[cfg(not(windows))]
fn short_name(_folder: &str) -> Option<String> {
    None
}

// Returns the masking forms of this process's own user folder.
fn own_forms() -> Vec<String> {
    std::env::var("USERPROFILE").map(|folder| folder_forms(&folder)).unwrap_or_default()
}

// Sets the launcher's user folder to mask, alongside this process's own, once per run.
pub fn use_profile(folder: &str) {
    let mut forms = folder_forms(folder);
    for own in own_forms() {
        if !forms.iter().any(|form| form.eq_ignore_ascii_case(&own)) {
            forms.push(own);
        }
    }
    let _ = PROFILES.set(forms);
}

// Replaces the folder with the profile token, ignoring case, only where the whole name ends.
fn replace_folder(text: &str, folder: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let needle = folder.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let start = from + found;
        let end = start + needle.len();
        let whole = text[end..].chars().next().is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '~')));
        out.push_str(&text[from..start]);
        out.push_str(if whole { PROFILE_TOKEN } else { &text[start..end] });
        from = end;
    }
    out.push_str(&text[from..]);
    out
}

// Masks each given folder in its plain, escaped, forward-slash and file URL forms.
pub fn mask_with(text: &str, folders: &[String]) -> String {
    let mut out = text.to_string();
    for folder in folders {
        let escaped = folder.replace('\\', "\\\\");
        let forward = folder.replace('\\', "/");
        out = replace_folder(&out, &escaped);
        out = replace_folder(&out, folder);
        if forward != *folder {
            out = replace_folder(&out, &forward);
        }
        let url = forward.replace(' ', "%20");
        if url != forward {
            out = replace_folder(&out, &url);
        }
    }
    out
}

// Masks the user folder in text, using this process's own folder unless one was set.
pub fn mask(text: &str) -> String {
    mask_with(text, PROFILES.get_or_init(own_forms))
}

// ------------ Lines ------------
// A line is the UTC time, a space and the message with control characters flattened. The readers take a message
// whether or not its line starts with a time, so the DLL's older lines still read.

// Builds one masked log line with its time stamp and control characters flattened.
pub fn format_line(unix_millis: u64, text: &str) -> String {
    let flat: String = mask(text).chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("{} {}\n", timestamp(unix_millis), flat.trim_end())
}

// Tells whether a word has the exact shape of a log time stamp.
fn is_timestamp(word: &str) -> bool {
    word.len() == STAMP_SHAPE.len()
        && word.bytes().zip(STAMP_SHAPE).all(|(byte, shape)| match shape {
            b'0' => byte.is_ascii_digit(),
            _ => byte == *shape,
        })
}

// Returns a log line's message, with its time stamp removed when it has one.
pub fn message_of(line: &str) -> &str {
    match line.split_once(' ') {
        Some((stamp, rest)) if is_timestamp(stamp) => rest,
        _ => line,
    }
}

// Returns the message of the last failed line in the log, or none when there is none.
pub fn failure_of(log: &str) -> Option<String> {
    log.lines().rev().find_map(|line| {
        let message = message_of(line).strip_prefix(FAILED_PREFIX)?.trim();
        (!message.is_empty()).then(|| message.to_string())
    })
}

// ------------ The Line Writer ------------
// One writer for both logs. Its cap counts from what the sink already held, and when a line would pass it, a single
// line says so and nothing more is written.
pub struct LineLog<W: Write> {
    sink: W,
    written: usize,
    limit: usize,
    full: bool,
}

impl<W: Write> LineLog<W> {
    // Starts a capped writer, counting what the sink already holds toward the limit.
    pub fn new(sink: W, written: usize, limit: usize) -> Self {
        Self { sink, written, limit, full: false }
    }

    // Writes a stamped line, or one final limit line and nothing more once the cap is reached.
    pub fn write_at(&mut self, unix_millis: u64, text: &str) {
        if self.full {
            return;
        }
        let line = format_line(unix_millis, text);
        if self.written + line.len() + RESERVE > self.limit {
            self.full = true;
            let last = format_line(unix_millis, LIMIT_LINE);
            let _ = self.sink.write_all(last.as_bytes());
            let _ = self.sink.flush();
            return;
        }
        if self.sink.write_all(line.as_bytes()).is_ok() {
            self.written += line.len();
            let _ = self.sink.flush();
        }
    }

    // Writes a line stamped with the current time.
    pub fn write(&mut self, text: &str) {
        self.write_at(now_millis(), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(list: &[&str]) -> Vec<String> {
        list.iter().map(|folder| folder.to_string()).collect()
    }

    #[test]
    fn timestamps_are_utc_with_milliseconds() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp(951_782_400_000 + 86_399_999), "2000-02-29T23:59:59.999Z");
        assert_eq!(timestamp(1_792_278_328_123), "2026-10-17T23:05:28.123Z");
    }

    #[test]
    fn a_line_is_one_timestamped_row_with_no_control_characters() {
        assert_eq!(format_line(0, "game found\r\n"), "1970-01-01T00:00:00.000Z game found\n");
        assert_eq!(format_line(0, "two\nlines"), "1970-01-01T00:00:00.000Z two lines\n");
    }

    #[test]
    fn the_user_folder_is_masked_in_every_form_a_path_takes() {
        let home = folders(&[r"C:\Users\Alice Wonder", r"C:\Users\ALICEW~1"]);
        let masked = |text: &str| mask_with(text, &home);
        assert_eq!(masked(r"out C:\Users\Alice Wonder\AppData\x.pack"), r"out %USERPROFILE%\AppData\x.pack");
        assert_eq!(masked("out c:/users/alice wonder/AppData"), "out %USERPROFILE%/AppData");
        assert_eq!(masked(r#"{"message":"C:\\Users\\Alice Wonder\\x"}"#), r#"{"message":"%USERPROFILE%\\x"}"#);
        assert_eq!(masked("file:///C:/Users/Alice%20Wonder/x and file:///c:/USERS/alice wonder/y"), "file:///%USERPROFILE%/x and file:///%USERPROFILE%/y");
        assert_eq!(masked(r"\\?\C:\Users\Alice Wonder\Games"), r"\\?\%USERPROFILE%\Games");
        assert_eq!(masked(r"short C:\Users\ALICEW~1\AppData"), r"short %USERPROFILE%\AppData");
        assert_eq!(masked(r"end C:\Users\Alice Wonder"), "end %USERPROFILE%");
        assert_eq!(masked(r"C:\Users\Alice Wonder2\x C:\Users\Alice Wonder.old\y"), r"C:\Users\Alice Wonder2\x C:\Users\Alice Wonder.old\y");
        assert_eq!(masked(r"D:\Games\Wuthering Waves\Client.exe"), r"D:\Games\Wuthering Waves\Client.exe");
        assert_eq!(masked("Alice Wonder started the game"), "Alice Wonder started the game", "a bare name is left alone");
        assert_eq!(mask_with(r"é C:\Users\Jörg\Spiele é", &folders(&[r"C:\Users\Jörg"])), r"é %USERPROFILE%\Spiele é");
    }

    #[test]
    fn a_folder_too_short_to_be_a_profile_masks_nothing() {
        assert!(folder_forms("C:\\").is_empty());
        assert!(folder_forms("  ").is_empty());
        assert_eq!(folder_forms("C:\\Users\\Peebify Missing Folder\\")[0], "C:\\Users\\Peebify Missing Folder");
    }

    #[test]
    fn a_message_is_read_with_or_without_its_time() {
        assert_eq!(message_of("2026-10-17T23:05:28.123Z hooked Direct3D 11"), "hooked Direct3D 11");
        assert_eq!(message_of("hooked Direct3D 11"), "hooked Direct3D 11");
        assert_eq!(message_of("7 new entries saved, 7 in the recording"), "7 new entries saved, 7 in the recording");
        assert_eq!(message_of("2026-10-17 23:05:28 hooked"), "2026-10-17 23:05:28 hooked");
        assert_eq!(message_of(""), "");
    }

    #[test]
    fn the_last_failure_line_is_the_one_reported() {
        let log = "2026-10-17T23:05:28.123Z helper started\n\
                   2026-10-17T23:05:29.000Z failed: first problem\n\
                   2026-10-17T23:05:30.000Z game found\n\
                   2026-10-17T23:05:31.000Z failed: second problem\n\
                   2026-10-17T23:05:32.000Z helper finished\n";
        assert_eq!(failure_of(log).as_deref(), Some("second problem"));
        assert_eq!(failure_of("2026-10-17T23:05:28.123Z helper started\n"), None);
        assert_eq!(failure_of("2026-10-17T23:05:28.123Z failed: \n"), None);
        assert_eq!(failure_of(""), None);
        assert_eq!(failure_of("failed: written before lines had times\n").as_deref(), Some("written before lines had times"));
    }

    #[test]
    fn a_log_stops_at_its_limit_and_says_so_once() {
        let mut log = LineLog::new(Vec::new(), 0, 600);
        for number in 0..100 {
            log.write_at(0, &format!("step {number}\u{7}"));
        }
        assert!(log.full);
        let text = String::from_utf8(log.sink).unwrap();
        assert!(text.len() <= 600);
        assert_eq!(text.matches("size limit").count(), 1);
        assert!(text.lines().next().unwrap().ends_with("step 0"), "control characters are flattened and trimmed");
        assert!(!text.contains('\u{7}'));
    }

    #[test]
    fn the_cap_counts_what_the_sink_already_held() {
        let mut log = LineLog::new(Vec::new(), 500, 600);
        log.write_at(0, "first");
        assert!(log.full, "a line past the cap of a nearly full file is not written");
        let text = String::from_utf8(log.sink).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("size limit"));
    }

    #[test]
    fn the_log_sits_beside_the_recording() {
        let recording = Path::new("data").join("shaders").join("endfield").join("recording.pack");
        assert_eq!(log_path_for(&recording), recording.with_file_name("recorder-helper.log"));
    }
}
