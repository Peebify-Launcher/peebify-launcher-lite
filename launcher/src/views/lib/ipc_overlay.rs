// ------------ Overlay Bridge ------------
// Typed calls and readers for the overlay: its shortcuts, audio tracks and capture folder, its status, and the
// screenshots and clips it took.

use std::collections::HashMap;

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::i18n::t;
use super::ipc::{num, parse, rec, str_or_null, string};
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};

// ------------ Overlay ------------
// Overlay shortcuts and audio tracks named from the UI's own strings, the overlay's config and status, capture
// support, and the capture folder.

const HOTKEY_LABELS: [(&str, &str); 3] = [
    ("overlayHotkey", "overlay.hotkeys.open"),
    ("overlayShotHotkey", "overlay.hotkeys.screenshot"),
    ("overlayRecHotkey", "overlay.hotkeys.record"),
];

const TRACK_LABELS: [(&str, &str); 4] = [
    ("desktop", "overlay.tracks.desktop"),
    ("mic", "overlay.tracks.mic"),
    ("game", "overlay.tracks.game"),
    ("discord", "overlay.tracks.discord"),
];

const CAPTURE_TRACK_LABELS: [(&str, &str); 4] = [
    ("desktop", "overlay.tracks.desktop"),
    ("mic", "overlay.tracks.mic"),
    ("game", "overlay.tracks.gameOnly"),
    ("discord", "overlay.tracks.discordOnly"),
];

// Names a known option from the UI's own strings, else keeps the label the backend sent.
fn option_label(labels: &[(&str, &str)], id: &str, label: &str) -> String {
    labels.iter().find(|(known, _)| *known == id).map_or_else(|| label.to_string(), |(_, key)| t(key))
}

// Names an overlay shortcut from the UI's own strings, else keeps the backend's label.
pub fn hotkey_label(id: &str, label: &str) -> String {
    option_label(&HOTKEY_LABELS, id, label)
}

// Names an overlay audio track from the UI's own strings, else keeps the backend's label.
pub fn audio_track_label(id: &str, label: &str) -> String {
    option_label(&TRACK_LABELS, id, label)
}

// Names an audio track as the captures tab shows it, else keeps the backend's label.
pub fn capture_track_label(id: &str, label: &str) -> String {
    option_label(&CAPTURE_TRACK_LABELS, id, label)
}

const PER_APP_TRACKS: [&str; 2] = ["game", "discord"];

// Turns one audio track on or off, dropping the desktop track and per-app tracks for each other.
pub fn toggled_audio_tracks(selected: &[String], id: &str) -> Vec<String> {
    if selected.iter().any(|track| track == id) {
        return selected.iter().filter(|track| *track != id).cloned().collect();
    }
    let next = selected.iter().cloned().chain(std::iter::once(id.to_string()));
    if id == "desktop" {
        return next.filter(|track| !PER_APP_TRACKS.contains(&track.as_str())).collect();
    }
    if PER_APP_TRACKS.contains(&id) {
        return next.filter(|track| track != "desktop").collect();
    }
    next.collect()
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayHotkey {
    pub id: String,
    pub label: String,
    pub accelerator: String,
    pub default: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayAudioTrack {
    pub id: String,
    pub label: String,
    pub available: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayRecEstimate {
    pub bits_per_pixel: HashMap<String, f64>,
    pub modern_codec_factor: f64,
    pub min_bps: f64,
    pub max_bps: f64,
    pub audio_bps: f64,
    pub source_width: f64,
    pub source_height: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayConfig {
    pub hotkeys: Vec<OverlayHotkey>,
    pub audio_tracks: Vec<OverlayAudioTrack>,
    pub selected_audio_tracks: Vec<String>,
    pub per_app_audio: bool,
    pub capture_folder: String,
    pub capture_folder_is_default: bool,
    pub launch_action: String,
    pub rec_estimate: Option<OverlayRecEstimate>,
}

// Reads the overlay's shortcuts, audio tracks and capture folder, or none when the read fails.
pub fn get_overlay_config(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayConfig>) + 'static,
) {
    rpc::read(cx, "get-overlay-config", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotkeySaved {
    pub ok: bool,
    pub warning: Option<String>,
    pub error: Option<String>,
}

// Saves an overlay shortcut and hands back whether it took, with any warning or error.
pub fn set_overlay_hotkey(
    cx: &mut Cx<'_>,
    id: &str,
    accelerator: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HotkeySaved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.changeShortcut");
    rpc::action(cx, label, "set-overlay-hotkey", vec![json!(id), json!(accelerator)], move |cx, screens, reply| {
        let warning = reply.get::<String>("warning");
        then(cx, screens, HotkeySaved { ok: reply.ok(), warning, error: reply.error() });
    });
}

// Pauses or resumes the overlay's shortcuts, ignoring the reply.
pub fn suspend_overlay_hotkeys(cx: &mut Cx<'_>, on: bool) {
    rpc::read(cx, "suspend-overlay-hotkeys", vec![json!(on)], |_, _, _| {});
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HudFeedback {
    pub event: Option<String>,
    pub payload: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayStatus {
    pub state: Option<String>,
    pub error: Option<String>,
    pub unregistered: Vec<String>,
    pub invalid: Vec<String>,
    pub window_error: Option<String>,
    pub game_id: Option<String>,
    pub session_started_ms: Option<f64>,
    pub recording: bool,
    pub recording_since_ms: Option<f64>,
    pub hud_feedback: Option<HudFeedback>,
}

// Reads an overlay status payload, or none when it is not an object.
pub fn overlay_status(p: &Value) -> Option<OverlayStatus> {
    p.is_object().then(|| parse(p))
}

// Reads the overlay's current status, handing the caller none when the read fails.
pub fn get_overlay_status(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayStatus>) + 'static,
) {
    rpc::read(cx, "get-overlay-status", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| overlay_status(reply.value())));
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSupport {
    pub supported: bool,
    pub recording_supported: bool,
}

// Reads whether captures work, treating recording as supported unless told otherwise.
pub fn capture_support(raw: Option<&Value>) -> CaptureSupport {
    let flag = |name: &str| raw.and_then(|raw| raw.get(name));
    CaptureSupport {
        supported: flag("supported") == Some(&Value::Bool(true)),
        recording_supported: flag("recordingSupported") != Some(&Value::Bool(false)),
    }
}

// Reads whether screenshots and recording are supported and hands the answer to the caller.
pub fn get_capture_support(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureSupport) + 'static) {
    rpc::read(cx, "overlay-capture-status", vec![], move |cx, screens, reply| {
        then(cx, screens, capture_support(reply.as_ref().map(Reply::value)));
    });
}

// Closes the in-game overlay without reporting a failure.
pub fn close_overlay(cx: &mut Cx<'_>) {
    rpc::action(cx, None, "overlay-toggle", vec![json!("close")], |_, _, _| {});
}

// Picks a new capture folder or resets it to the default, handing back the folder now in use.
fn capture_folder(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = vec![if pick { json!("pick") } else { Value::Null }];
    rpc::action(cx, Some(label), "set-overlay-capture-folder", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get("path")));
    });
}

// Lets the player choose a new capture folder and hands back the folder now in use.
pub fn choose_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.changeCapturesFolder", true, then);
}

// Puts the capture folder back to the default and hands back the folder now in use.
pub fn reset_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.resetCapturesFolder", false, then);
}

// Opens the folder screenshots and clips are saved in.
pub fn open_capture_folder(cx: &mut Cx<'_>) {
    rpc::action(cx, Some("actions.failed.openCapturesFolder"), "open-capture-folder", vec![], |_, _, _| {});
}

// ------------ Captures ------------
// Listing, revealing, copying, marking as favourite and deleting screenshots and clips, and the events that say the
// list changed.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    #[default]
    Screenshot,
    Clip,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaItem {
    pub path: String,
    pub kind: MediaKind,
    pub game_id: Option<String>,
    pub name: String,
    pub size_bytes: f64,
    pub taken_at: f64,
    pub thumb_path: Option<String>,
    pub favourite: bool,
    pub duration_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureList {
    pub ok: bool,
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub error: Option<String>,
}

// Reads one screenshot or clip, or none when it has no path, defaulting the other fields.
pub fn as_media_item(raw: &Value) -> Option<MediaItem> {
    let m = rec(raw)?;
    let path = m.get("path")?.as_str()?;
    let field = |name: &str| m.get(name).unwrap_or(&Value::Null);
    let taken_at = field("takenAt").as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    Some(MediaItem {
        path: path.to_string(),
        kind: if field("kind").as_str() == Some("clip") { MediaKind::Clip } else { MediaKind::Screenshot },
        game_id: str_or_null(field("gameId")),
        name: string(field("name")),
        size_bytes: num(field("sizeBytes"), 0.0),
        taken_at: taken_at.map_or(0.0, |at| at.timestamp_millis() as f64),
        thumb_path: str_or_null(field("thumbPath")),
        favourite: field("favourite").as_bool() == Some(true),
        duration_ms: field("durationMs").as_f64().filter(|ms| *ms > 0.0),
    })
}

// Reads the capture list into its items and folder, or keeps the error when it failed.
pub fn capture_list(reply: Result<Reply, String>) -> CaptureList {
    match reply {
        Err(error) => CaptureList { ok: false, error: Some(error), ..CaptureList::default() },
        Ok(reply) => {
            let captures = reply.value().get("captures").and_then(Value::as_array).into_iter().flatten();
            CaptureList {
                ok: true,
                items: captures.filter_map(as_media_item).collect(),
                folder: string(&reply.value()["folder"]),
                error: None,
            }
        }
    }
}

// Lists the screenshots and clips in the capture folder and hands them to the caller.
pub fn list_captures(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureList) + 'static) {
    rpc::call(cx, "overlay-list-captures", vec![], move |cx, screens, reply| {
        then(cx, screens, capture_list(reply.checked("ipc.captures.readFailed")));
    });
}

// Tells whether a changed settings key is the capture folder.
fn is_capture_folder_key(key: &Value) -> bool {
    matches!(key.as_str(), Some("overlayCaptureFolder" | "behavior.overlayCaptureFolder"))
}

// Tells whether an event means the capture list should be read again.
pub fn captures_changed(name: &str, payload: &Value) -> bool {
    match name {
        "overlay-capture" | "overlay-record-stopped" | "overlay-capture-deleted" => true,
        "settings-changed" => payload.get("key").is_some_and(is_capture_folder_key),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureDone {
    pub ok: bool,
    pub error: Option<String>,
}

// Deletes one capture and tells the caller whether it worked, with the error if not.
pub fn delete_capture(
    cx: &mut Cx<'_>,
    path: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    rpc::call(cx, "overlay-delete-capture", vec![json!(path)], move |cx, screens, reply| {
        let done = match reply.checked("ipc.captures.deleteFailed") {
            Ok(_) => CaptureDone { ok: true, error: None },
            Err(error) => CaptureDone { ok: false, error: Some(error) },
        };
        then(cx, screens, done);
    });
}

// Runs a command on one capture, reporting a failure unless asked to stay quiet.
fn capture_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    path: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    rpc::action(cx, (!quiet).then_some(label), channel, vec![json!(path)], move |cx, screens, reply| {
        then(cx, screens, CaptureDone { ok: !reply.failed(), error: reply.error() });
    });
}

// Shows one capture in its folder, reporting a failure unless asked to stay quiet.
pub fn reveal_capture(
    cx: &mut Cx<'_>,
    path: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    capture_action(cx, "actions.failed.showInFolder", "overlay-reveal-capture", path, quiet, then);
}

// Marks captures as favourites or clears the mark, and tells the caller whether it worked.
pub fn set_favourite(
    cx: &mut Cx<'_>,
    paths: &[String],
    on: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(paths), json!(on)];
    rpc::action(cx, Some("actions.failed.favourite"), "overlay-set-favourite", args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Copies the captures to the clipboard and tells the caller whether it worked.
pub fn copy_captures(cx: &mut Cx<'_>, paths: &[String], then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    rpc::action(
        cx,
        Some("actions.failed.copy"),
        "overlay-copy-captures",
        vec![json!(paths)],
        move |cx, screens, reply| {
            then(cx, screens, reply.ok());
        },
    );
}

// ------------ Tests ------------
// Every overlay shortcut and audio track the backend lists is named from the UI's own strings, the track rules, and
// the capture readers.

#[cfg(test)]
mod tests {
    use super::*;

    const HOTKEYS: [(&str, &str); 3] = [
        ("overlayHotkey", "Open the overlay"),
        ("overlayShotHotkey", "Screenshot"),
        ("overlayRecHotkey", "Start or stop recording"),
    ];

    const TRACKS: [(&str, &str); 4] =
        [("desktop", "Desktop"), ("mic", "Microphone"), ("game", "Game"), ("discord", "Discord")];

    const CAPTURE_TRACKS: [(&str, &str); 4] =
        [("desktop", "Desktop"), ("mic", "Microphone"), ("game", "Game only"), ("discord", "Discord only")];

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn names_every_overlay_shortcut_from_the_uis_strings() {
        for (id, text) in HOTKEYS {
            assert_eq!(hotkey_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_shortcut_it_does_not_know() {
        assert_eq!(hotkey_label("overlayNewHotkey", "Something new"), "Something new");
    }

    #[test]
    fn names_every_audio_track_from_the_uis_strings() {
        for (id, text) in TRACKS {
            assert_eq!(audio_track_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_track_it_does_not_know() {
        assert_eq!(audio_track_label("constructor", "Something new"), "Something new");
    }

    #[test]
    fn names_every_audio_track_on_the_captures_tab_from_the_uis_strings() {
        for (id, text) in CAPTURE_TRACKS {
            assert_eq!(capture_track_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_capture_track_it_does_not_know() {
        assert_eq!(capture_track_label("constructor", "Something new"), "Something new");
    }

    #[test]
    fn the_desktop_track_and_the_per_app_tracks_exclude_each_other() {
        assert_eq!(toggled_audio_tracks(&owned(&["game", "mic", "discord"]), "desktop"), owned(&["mic", "desktop"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "game"), owned(&["mic", "game"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop"]), "mic"), owned(&["desktop", "mic"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "desktop"), owned(&["mic"]));
    }

    #[test]
    fn overlay_readers_take_their_defaults() {
        let config: OverlayConfig =
            parse(&json!({ "hotkeys": [{ "id": "overlayHotkey", "accelerator": "Alt+Z" }], "perAppAudio": true }));
        assert_eq!(config.hotkeys[0].accelerator, "Alt+Z");
        assert!(config.per_app_audio && config.rec_estimate.is_none());
        assert_eq!(overlay_status(&Value::Null), None);
        let status =
            overlay_status(&json!({ "state": "ready", "recording": true, "hudFeedback": { "event": "shot" } }))
                .unwrap();
        assert_eq!((status.state.as_deref(), status.recording), (Some("ready"), true));
        assert_eq!(status.hud_feedback.and_then(|feedback| feedback.event).as_deref(), Some("shot"));
        assert_eq!(capture_support(None), CaptureSupport { supported: false, recording_supported: true });
        let support = capture_support(Some(&json!({ "supported": true, "recordingSupported": false })));
        assert_eq!(support, CaptureSupport { supported: true, recording_supported: false });
    }

    #[test]
    fn capture_items_need_a_path_and_read_their_time_as_ms() {
        assert_eq!(as_media_item(&json!({ "kind": "clip" })), None);
        assert_eq!(as_media_item(&json!("C:/a.png")), None);
        let item = as_media_item(&json!({
            "path": "C:/Shots/a.mp4", "kind": "clip", "gameId": "", "name": 4, "sizeBytes": "big",
            "takenAt": "2026-03-15T09:00:00Z", "thumbPath": "C:/t.jpg", "favourite": true, "durationMs": 42_000,
        }))
        .unwrap();
        assert_eq!((item.kind, item.game_id, item.name.as_str(), item.size_bytes), (MediaKind::Clip, None, "", 0.0));
        assert_eq!(item.taken_at, 1_773_565_200_000.0);
        assert_eq!(item.thumb_path.as_deref(), Some("C:/t.jpg"));
        assert_eq!((item.favourite, item.duration_ms), (true, Some(42_000.0)));
        let shot = as_media_item(&json!({ "path": "C:/b.png", "takenAt": "soon", "durationMs": 0 })).unwrap();
        assert_eq!((shot.kind, shot.taken_at), (MediaKind::Screenshot, 0.0));
        assert_eq!((shot.favourite, shot.duration_ms), (false, None));
    }

    #[test]
    fn the_capture_list_keeps_its_items_or_its_error() {
        let reply =
            Reply::new(json!({ "success": true, "captures": [{ "path": "C:/a.png" }, {}], "folder": "C:/Shots" }));
        let list = capture_list(Ok(reply));
        assert_eq!((list.ok, list.items.len(), list.folder.as_str()), (true, 1, "C:/Shots"));
        let failed = capture_list(Err("Disk unplugged.".to_string()));
        assert_eq!((failed.ok, failed.error.as_deref()), (false, Some("Disk unplugged.")));
    }

    #[test]
    fn the_capture_list_refreshes_on_new_and_deleted_captures_and_a_new_folder() {
        for name in ["overlay-capture", "overlay-record-stopped", "overlay-capture-deleted"] {
            assert!(captures_changed(name, &Value::Null));
        }
        assert!(captures_changed("settings-changed", &json!({ "key": "overlayCaptureFolder" })));
        assert!(captures_changed("settings-changed", &json!({ "key": "behavior.overlayCaptureFolder" })));
        assert!(!captures_changed("settings-changed", &json!({ "key": "language" })));
        assert!(!captures_changed("settings-changed", &Value::Null));
        assert!(!captures_changed("overlay-record-started", &Value::Null));
    }
}
