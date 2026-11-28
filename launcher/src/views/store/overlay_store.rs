// ------------ Overlay Store ------------
// The overlay's status and config, each game's loader settings, the recording phase and whether the drawer shows.
// It is filled from the overlay events and from reads made when the backend says something changed.

use std::collections::HashMap;

use serde_json::Value;

use super::{Changed, Stores};
use crate::views::app::Cx;
use crate::views::data::games::GameId;
use crate::views::lib::i18n::t;
use crate::views::lib::ipc::strings;
use crate::views::lib::ipc_mods::{get_loader_settings, LoaderSetting};
use crate::views::lib::ipc_overlay::{get_overlay_config, get_overlay_status, OverlayConfig, OverlayStatus};

#[derive(Clone, Debug, PartialEq)]
pub enum RecordPhase {
    Idle { reason: Option<String> },
    Starting,
    Recording { audio_warnings: Vec<String> },
    Failed(String),
}

impl Default for RecordPhase {
    // Starts idle with no reason given.
    fn default() -> RecordPhase {
        RecordPhase::Idle { reason: None }
    }
}

// Returns the recording phase an overlay record event moves to, or nothing for other events.
pub fn record_phase(name: &str, payload: &Value) -> Option<RecordPhase> {
    Some(match name {
        "overlay-record-starting" => RecordPhase::Starting,
        "overlay-record-started" => {
            RecordPhase::Recording { audio_warnings: payload.get("audioWarnings").map(strings).unwrap_or_default() }
        }
        "overlay-record-stopped" => {
            let reason = payload.get("reason").and_then(Value::as_str).filter(|reason| !reason.is_empty());
            RecordPhase::Idle { reason: reason.map(str::to_string) }
        }
        "overlay-record-cancelled" => RecordPhase::Idle { reason: None },
        "overlay-record-failed" => RecordPhase::Failed(
            payload
                .get("error")
                .and_then(Value::as_str)
                .map_or_else(|| t("overlay.captures.recordingFailed"), str::to_string),
        ),
        _ => return None,
    })
}

#[derive(Default)]
pub struct OverlayStore {
    pub status: Option<OverlayStatus>,
    pub config: Option<OverlayConfig>,
    pub loader: HashMap<GameId, Vec<LoaderSetting>>,
    pub record: RecordPhase,
    pub shown: bool,
}

// ------------ Changes ------------
// The events land here: a record event moves the phase, opening and closing the drawer flips `shown`, and the status,
// config and loader settings are read again when the backend says they changed.

// Marks the given change bit only when something actually changed.
fn mark(stores: &mut Stores, bit: Changed, changed: bool) {
    if changed {
        stores.changed.insert(bit);
    }
}

// Sets the recording phase, marking the overlay changed only when it differs.
pub fn set_record(stores: &mut Stores, phase: RecordPhase) {
    let changed = stores.overlay.record != phase;
    stores.overlay.record = phase;
    mark(stores, Changed::OVERLAY, changed);
}

// Moves the recording phase when the event is a record event and ignores the rest.
pub fn record_event(stores: &mut Stores, name: &str, payload: &Value) {
    if let Some(phase) = record_phase(name, payload) {
        set_record(stores, phase);
    }
}

// Records whether the drawer is showing, marking the overlay changed only when it flips.
pub fn set_shown(stores: &mut Stores, shown: bool) {
    let changed = stores.overlay.shown != shown;
    stores.overlay.shown = shown;
    mark(stores, Changed::OVERLAY, changed);
}

// Stores the overlay status, marking the overlay changed only when it differs.
pub fn set_status(stores: &mut Stores, status: Option<OverlayStatus>) {
    let changed = stores.overlay.status != status;
    stores.overlay.status = status;
    mark(stores, Changed::OVERLAY, changed);
}

// Stores a newly read overlay config, keeping the old one when the read failed.
pub fn set_config(stores: &mut Stores, config: Option<OverlayConfig>) {
    let changed = config.is_some() && stores.overlay.config != config;
    if changed {
        stores.overlay.config = config;
    }
    mark(stores, Changed::OVERLAY, changed);
}

// Stores a game's loader settings, marking the loader bit only when they differ.
pub fn set_loader(stores: &mut Stores, id: GameId, rows: Vec<LoaderSetting>) {
    let changed = stores.overlay.loader.get(&id) != Some(&rows);
    stores.overlay.loader.insert(id, rows);
    mark(stores, Changed::LOADER, changed);
}

// Reads the overlay status from the backend again.
pub fn reload_status(cx: &mut Cx<'_>) {
    get_overlay_status(cx, |cx, _, status| set_status(cx.stores, status));
}

// Reads the overlay config from the backend again.
pub fn reload_config(cx: &mut Cx<'_>) {
    get_overlay_config(cx, |cx, _, config| set_config(cx.stores, config));
}

// Reads a game's loader settings again, filed under the game the backend answered for.
pub fn reload_loader(cx: &mut Cx<'_>, id: GameId) {
    get_loader_settings(cx, Some(id), move |cx, _, read| {
        let game = read.game_id.as_deref().and_then(|game| game.parse::<GameId>().ok()).unwrap_or(id);
        set_loader(cx.stores, game, read.rows);
    });
}

// ------------ Tests ------------
// The record phase each event moves to, with the reason a stop gave, and writes mark their bit only when they change
// something.

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_record_event_moves_the_phase() {
        let phase = |name: &str, payload: Value| record_phase(name, &payload);
        assert_eq!(phase("overlay-record-starting", json!({ "gameId": "wuwa" })), Some(RecordPhase::Starting));
        let warned = phase("overlay-record-started", json!({ "path": "a.mp4", "audioWarnings": ["Mic missing."] }));
        assert_eq!(warned, Some(RecordPhase::Recording { audio_warnings: vec!["Mic missing.".to_string()] }));
        assert_eq!(
            phase("overlay-record-started", Value::Null),
            Some(RecordPhase::Recording { audio_warnings: Vec::new() })
        );
        assert_eq!(phase("overlay-record-stopped", json!({ "reason": null })), Some(RecordPhase::default()));
        assert_eq!(phase("overlay-record-stopped", json!({ "reason": "" })), Some(RecordPhase::default()));
        assert_eq!(
            phase("overlay-record-stopped", json!({ "path": "a.mp4", "reason": "The disk is full." })),
            Some(RecordPhase::Idle { reason: Some("The disk is full.".to_string()) })
        );
        assert_eq!(phase("overlay-record-cancelled", json!({ "reason": "ignored" })), Some(RecordPhase::default()));
        assert_eq!(
            phase("overlay-record-failed", json!({ "error": "Encoder lost." })),
            Some(RecordPhase::Failed("Encoder lost.".to_string()))
        );
        assert_eq!(
            phase("overlay-record-failed", Value::Null),
            Some(RecordPhase::Failed(t("overlay.captures.recordingFailed")))
        );
        assert_eq!(phase("overlay-capture", Value::Null), None);
    }

    #[test]
    fn writes_mark_their_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_shown(&mut stores, false);
        record_event(&mut stores, "overlay-record-stopped", &Value::Null);
        set_config(&mut stores, None);
        assert!(!stores.changed.meets(Changed::OVERLAY));
        set_shown(&mut stores, true);
        assert!(stores.changed.meets(Changed::OVERLAY));
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(stores.changed.meets(Changed::LOADER));
        stores.changed.clear();
        set_loader(&mut stores, GameId::Wuwa, Vec::new());
        assert!(!stores.changed.meets(Changed::LOADER));
    }
}
