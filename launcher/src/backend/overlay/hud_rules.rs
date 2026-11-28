// ------------ Readout Rules ------------
// The game readout's pure half: event decoding, every toast rule, the clock text, the settings rule, the look
// constants, the box arithmetic and its strings.

use serde_json::Value;
use std::time::Duration;

use crate::views::lib::i18n::{t, tv, Arg};

// ------------ Events ------------
// The capture feedback events as the web readout reads them, the mod loader's and FPS unlocker's failures, and what
// each one does to the toast and the badge.

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Feedback {
    Captured { file: Option<String> },
    CaptureFailed { error: Option<String> },
    RecordStarted { warnings: Vec<String> },
    RecordStopped { file: Option<String>, duration_ms: f64, reason: Option<String> },
    RecordFailed { error: Option<String> },
    ModsFailed,
    FpsFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Info,
    Warning,
    Error,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Step {
    pub toast: Option<(String, Tone)>,
    pub badge: Option<bool>,
}

// Reads an overlay event into readout feedback, or nothing for events the readout ignores.
pub(crate) fn decode(event: &str, payload: &Value) -> Option<Feedback> {
    let field = |name: &str| payload.get(name).filter(|value| !value.is_null());
    Some(match event {
        "overlay-capture" => Feedback::Captured { file: file_name(field("path")) },
        "overlay-capture-failed" => Feedback::CaptureFailed { error: field("error").map(text_of) },
        "overlay-record-started" => Feedback::RecordStarted {
            warnings: match payload.get("audioWarnings") {
                Some(Value::Array(items)) => items.iter().map(text_of).collect(),
                _ => Vec::new(),
            },
        },
        "overlay-record-stopped" => Feedback::RecordStopped {
            file: file_name(field("path")),
            duration_ms: field("durationMs").map_or(0.0, number_of),
            reason: field("reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.is_empty())
                .map(str::to_string),
        },
        "overlay-record-failed" => Feedback::RecordFailed { error: field("error").map(text_of) },
        "mods-load-failed" => Feedback::ModsFailed,
        "fps-unlock-status" if field("state").and_then(Value::as_str) == Some("failed") => Feedback::FpsFailed,
        _ => return None,
    })
}

// Decides the toast and badge change for feedback, leaving out info toasts when they are off.
pub(crate) fn step(feedback: &Feedback, info_toasts: bool) -> Step {
    let (toast, badge) = match feedback {
        Feedback::Captured { file } => {
            let text = match file {
                Some(name) => tv("hud.savedFile", &[("name", arg(name))]),
                None => t("hud.screenshotSaved"),
            };
            ((text, Tone::Info), None)
        }
        Feedback::CaptureFailed { error } => {
            let text = error.clone().unwrap_or_else(|| t("hud.screenshotFailed"));
            ((text, Tone::Error), None)
        }
        Feedback::RecordStarted { warnings } if !warnings.is_empty() => {
            let text = tv("hud.recordingStartedWarnings", &[("warnings", arg(&warnings.join(" ")))]);
            ((text, Tone::Warning), Some(true))
        }
        Feedback::RecordStarted { .. } => ((t("hud.recordingStarted"), Tone::Info), Some(true)),
        Feedback::RecordStopped { file, duration_ms, reason } => {
            let length = arg(&clock(*duration_ms));
            let saved = match file {
                Some(name) => tv("hud.clipSaved", &[("name", arg(name)), ("length", length)]),
                None => tv("hud.recordingSaved", &[("length", length)]),
            };
            let text = match reason {
                Some(reason) => tv("hud.withReason", &[("reason", arg(reason)), ("saved", Arg::Text(saved))]),
                None => saved,
            };
            ((text, Tone::Info), Some(false))
        }
        Feedback::RecordFailed { error } => {
            let text = error.clone().unwrap_or_else(|| t("hud.recordingFailed"));
            ((text, Tone::Error), Some(false))
        }
        Feedback::ModsFailed => ((t("hud.modsFailed"), Tone::Warning), None),
        Feedback::FpsFailed => ((t("hud.fpsFailed"), Tone::Warning), None),
    };
    Step {
        toast: Some(toast).filter(|(_, tone)| info_toasts || *tone != Tone::Info),
        badge,
    }
}

// Tells whether info toasts are on, treating a missing or empty setting as on.
pub(crate) fn info_toasts_on(setting: &Value) -> bool {
    match setting {
        Value::Null => true,
        Value::Bool(on) => *on,
        Value::String(text) => text.is_empty() || text == "true",
        _ => false,
    }
}

// Returns the last part of a path value as a file name, or nothing when it is empty.
fn file_name(path: Option<&Value>) -> Option<String> {
    let path = path.map(text_of).unwrap_or_default();
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    (!name.is_empty()).then(|| name.to_string())
}

// Turns a JSON value into text the way a script would, so payloads read the same.
fn text_of(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(on) => on.to_string(),
        Value::Number(number) => number.as_f64().map_or_else(|| number.to_string(), |n| n.to_string()),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { text_of(item) })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

// Turns a JSON value into a number the way a script would, giving NaN for what is not one.
fn number_of(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(on) => f64::from(u8::from(*on)),
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) if text.trim().is_empty() => 0.0,
        Value::String(text) => text.trim().parse().unwrap_or(f64::NAN),
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

// ------------ Times ------------
// How long a toast stays, what is left of one seen late, how long one from before the window is replayed.
// Reduced motion drops the toast's rise and the dot's pulse, never the fades.

const TRACKER_HOLD_MS: u64 = 5_000;

pub(crate) const FADE_MS: u32 = 160;
pub(crate) const PULSE_LEG_MS: u32 = 800;
pub(crate) const PULSE_LOW: f32 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Leg {
    pub from: f32,
    pub to: f32,
    pub into: Duration,
    pub next: Duration,
}

// Formats milliseconds as minutes and seconds, rounding to the nearest second.
pub(crate) fn clock(ms: f64) -> String {
    let rounded = (ms / 1000.0 + 0.5).floor();
    let seconds = if rounded.is_finite() && rounded > 0.0 { rounded as u64 } else { 0 };
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

// Builds the badge's recording text from the time since the start.
pub(crate) fn badge_text(since_start_ms: f64) -> String {
    tv("hud.rec", &[("time", arg(&clock(since_start_ms)))])
}

// Returns how long a toast of the tone stays, longer for warnings and errors.
pub(crate) fn dwell(tone: Tone) -> Duration {
    Duration::from_millis(match tone {
        Tone::Info => 2_200,
        Tone::Warning | Tone::Error => 4_500,
    })
}

// Returns how long a toast seen late still stays, or nothing when its time is already over.
pub(crate) fn time_on_screen(tone: Tone, late: Duration) -> Option<Duration> {
    dwell(tone).checked_sub(late).filter(|left| !left.is_zero())
}

// Tells whether a toast from before the window is recent enough to replay.
pub(crate) fn replayed(late: Duration) -> bool {
    late <= Duration::from_millis(TRACKER_HOLD_MS)
}

// Tells whether the badge fades in, which it does only after its first show of a session.
pub(crate) fn badge_fades_in(shown_before: bool) -> bool {
    shown_before
}

// Returns how far the toast rises as it fades, none under reduced motion.
pub(crate) fn toast_rise(reduced: bool) -> f32 {
    if reduced { 0.0 } else { TOAST_RISE }
}

// Tells whether the badge's dot pulses, which it never does under reduced motion.
pub(crate) fn pulses(reduced: bool) -> bool {
    !reduced
}

// Returns the dot's current pulse leg, how far into it and how long until the next.
pub(crate) fn pulse_leg(since_start: Duration) -> Leg {
    let leg = Duration::from_millis(u64::from(PULSE_LEG_MS));
    let count = since_start.as_nanos() / leg.as_nanos();
    let into = Duration::from_nanos((since_start.as_nanos() % leg.as_nanos()) as u64);
    let (from, to) = if count % 2 == 0 { (1.0, PULSE_LOW) } else { (PULSE_LOW, 1.0) };
    Leg { from, to, into, next: leg - into }
}

// ------------ Look ------------
// Every value of hud.css, in CSS px: the two boxes, the tones, the dot, the font stacks and the curves.

pub(crate) type Rgba = (u8, u8, u8, f32);

pub(crate) struct Look {
    pub inset: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub radius: f32,
    pub border: f32,
    pub border_color: Rgba,
    pub fill: Rgba,
    pub text: Rgba,
    pub fonts: &'static [&'static str],
    pub size: f32,
}

pub(crate) const TEXT_FONTS: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];
pub(crate) const MONO_FONTS: &[&str] = &["Cascadia Mono", "Consolas"];
pub(crate) const TEXT_WEIGHT: u16 = 400;

pub(crate) const EASE: [f32; 4] = [0.25, 0.1, 0.25, 1.0];
pub(crate) const EASE_IN_OUT: [f32; 4] = [0.42, 0.0, 0.58, 1.0];

pub(crate) const TOAST: Look = Look {
    inset: 42.0,
    pad_x: 16.0,
    pad_y: 9.0,
    radius: 10.0,
    border: 1.0,
    border_color: (255, 255, 255, 0.1),
    fill: (10, 10, 14, 0.92),
    text: (255, 255, 255, 0.9),
    fonts: TEXT_FONTS,
    size: 13.0,
};
pub(crate) const TOAST_SHADOW: (f32, f32, f32, f32, Rgba) = (0.0, 10.0, 30.0, -10.0, (0, 0, 0, 0.8));
pub(crate) const TOAST_LINE_HEIGHT: f32 = 1.35;
const TOAST_RISE: f32 = 6.0;
const TOAST_FIT_SHARE: f32 = 0.5;
const TOAST_MAX_SHARE: f32 = 0.6;

pub(crate) const BADGE: Look = Look {
    inset: 18.0,
    pad_x: 11.0,
    pad_y: 5.0,
    radius: 8.0,
    border: 1.0,
    border_color: (239, 68, 68, 0.4),
    fill: (10, 10, 14, 0.85),
    text: (252, 165, 165, 1.0),
    fonts: MONO_FONTS,
    size: 12.0,
};
pub(crate) const BADGE_TRACKING_EM: f32 = 0.02;
pub(crate) const DOT_SIZE: f32 = 7.0;
pub(crate) const DOT_GAP: f32 = 7.0;
pub(crate) const DOT_COLOR: Rgba = (239, 68, 68, 1.0);

// Returns the border and text colours of a toast for its tone.
pub(crate) fn toast_colors(tone: Tone) -> (Rgba, Rgba) {
    match tone {
        Tone::Info => (TOAST.border_color, TOAST.text),
        Tone::Warning => ((245, 158, 11, 0.45), (252, 211, 77, 1.0)),
        Tone::Error => ((239, 68, 68, 0.45), (252, 165, 165, 1.0)),
    }
}

// ------------ Boxes ------------
// Where the toast and the badge sit in a client area of CSS px. A box comes back in client coordinates, and what
// is inside it relative to the box.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

// Returns the width a toast's text wraps at, fitting half the client and never past most of it.
pub(crate) fn toast_wrap(one_line: f32, min_width: f32, client_w: f32) -> f32 {
    let frame = 2.0 * (TOAST.border + TOAST.pad_x);
    let fit = min_width.max(one_line.min(TOAST_FIT_SHARE * client_w - frame));
    fit.min(TOAST_MAX_SHARE * client_w - frame).max(0.0)
}

// Places the toast centred near the bottom of the client and its text inside it.
pub(crate) fn toast_layout(wrap: f32, lines: u32, client_w: f32, client_h: f32) -> (Area, Area) {
    let left = TOAST.border + TOAST.pad_x;
    let top = TOAST.border + TOAST.pad_y;
    let text_h = lines as f32 * TOAST.size * TOAST_LINE_HEIGHT;
    let w = wrap + 2.0 * left;
    let h = text_h + 2.0 * top;
    let frame = Area { x: client_w / 2.0 - w / 2.0, y: client_h - TOAST.inset - h, w, h };
    (frame, Area { x: left, y: top, w: wrap, h: text_h })
}

// Moves the toast's box to its centre and returns the shift that puts it back, for the fade's anchor.
pub(crate) fn toast_anchor(frame: Area) -> (Area, f32) {
    (Area { x: frame.x + frame.w / 2.0, ..frame }, -frame.w / 2.0)
}

// Places the badge in the bottom right corner with its dot and text inside it.
pub(crate) fn badge_layout(text_w: f32, text_h: f32, client_w: f32, client_h: f32) -> (Area, Area, Area) {
    let left = BADGE.border + BADGE.pad_x;
    let top = BADGE.border + BADGE.pad_y;
    let inner = text_h.max(DOT_SIZE);
    let w = text_w + DOT_SIZE + DOT_GAP + 2.0 * left;
    let h = inner + 2.0 * top;
    let frame = Area { x: client_w - BADGE.inset - w, y: client_h - BADGE.inset - h, w, h };
    let dot = Area { x: left, y: top + (inner - DOT_SIZE) / 2.0, w: DOT_SIZE, h: DOT_SIZE };
    let text = Area { x: left + DOT_SIZE + DOT_GAP, y: top + (inner - text_h) / 2.0, w: text_w, h: text_h };
    (frame, dot, text)
}

// ------------ Strings ------------
// The ten hud.* strings come from the launcher's one string table in the active language, each time one is shown.
// A value goes in as written and is never filled again.

// Wraps a value as plain text for a string, so it is never filled in again.
fn arg(value: &str) -> Arg {
    Arg::Text(value.to_string())
}

// ------------ Tests ------------
// Every rule against the payload shapes and the web readout's values (hud.css, main.ts and the hud strings), pinned
// here as numbers, plus the backend lines the readout depends on.

#[cfg(test)]
mod tests;
