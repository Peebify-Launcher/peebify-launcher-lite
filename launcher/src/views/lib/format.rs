// ------------ Formatting ------------
// Turns raw numbers into text people can read: file sizes, speeds, time left, durations, relative times like "5m ago",
// and dates, times and numbers in the language's locale (Windows' own regional format while following the system).

use chrono::{DateTime, Datelike, FixedOffset, Local, TimeZone, Timelike, Utc};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::Globalization::{
    GetDateFormatEx, GetLocaleInfoEx, GetNumberFormatEx, GetTimeFormatEx, ResolveLocaleName, DATE_SHORTDATE,
    ENUM_DATE_FORMATS_FLAGS, LOCALE_ILZERO, LOCALE_INEGNUMBER, LOCALE_NOUSEROVERRIDE, LOCALE_RETURN_NUMBER,
    LOCALE_SDECIMAL, LOCALE_SGROUPING, LOCALE_SLONGDATE, LOCALE_SNAME, LOCALE_STHOUSAND, LOCALE_STIMEFORMAT, NUMBERFMTW,
    TIME_FORMAT_FLAGS, TIME_NOSECONDS,
};

use super::hooks::pinned;
use super::i18n::{format_locale, t, tv, Arg};
use super::translator::number_text;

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

// ------------ Tests ------------
// format.test.ts case by case, then the locale formats with the locale pinned so the machine's settings do not matter.

#[cfg(test)]
mod tests {
    use super::*;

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
}
