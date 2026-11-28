// ------------ Overlay Captures ------------
// The overlay's Capture section: the left card takes a screenshot, starts and stops a recording and puts the
// microphone in clips or takes it out; the right card holds the captures (overlay_capture_library.rs).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::TextLook;
use peebify_ui::Color;

use super::overlay_app::{PanelProps, Room};
use super::overlay_capture_library::{self as library, CaptureLibrary};
use super::overlay_chrome::{heading, press_row, row, row_title, tile, title, wrapped, wrapping, ACTION_PAD};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{Toggle, ToggleProps};
use crate::views::components::ui::panels::{pulse, BoxProps, GroupBox};
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{activated, flow, label, plant_icon, plate, pressable, Icon, Ink};
use crate::views::lib::format::fmt_duration;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::hotkeys::{Keys, KeysProps};
use crate::views::lib::i18n::{rich, t, Piece};
use crate::views::lib::icons::{ALERT_TRIANGLE, CAMERA, CIRCLE_DOT, MIC, X};
use crate::views::lib::ipc_overlay::{get_capture_support, get_overlay_status, toggled_audio_tracks, CaptureSupport};
use crate::views::lib::rpc;
use crate::views::store::overlay_store::{self, RecordPhase};
use crate::views::store::{customization_store, media_store, settings_store, Changed, Stores};
use crate::views::theme::{self, white, AMBER, DANGER_SOFT, RADIUS_SMALL, RADIUS_UI, RED, WARNING};

const PENDING_TIMEOUT: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(1);
const TRACKS_DEFAULT: &str = "desktop,mic";
const SHOT_KEY: &str = "overlayShotHotkey";
const REC_KEY: &str = "overlayRecHotkey";
const MIC_TRACK: &str = "mic";
const FAINT: Color = white(0.55);
const TILE_INK: Color = white(0.7);

// Returns the store changes the Capture section redraws on.
pub fn reads() -> Changed {
    Changed::OVERLAY | Changed::SETTINGS | Changed::LANGUAGE | library::reads()
}

// ------------ Rules ------------
// The comma list the audio tracks setting keeps, the record row's words and its clock, as the web had them.

// Splits a comma list into its trimmed, non-empty parts.
pub fn csv(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

// Returns the audio tracks chosen in the settings, desktop and microphone by default.
fn selected_tracks(stores: &Stores) -> Vec<String> {
    csv(stores.settings.values.get("overlayAudioTracks").map_or(TRACKS_DEFAULT, String::as_str))
}

// Rounds half up the way JavaScript's Math.round does.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

// Returns how long a recording has run as a clock, 0:00 when it has not started.
pub fn elapsed(since: f64, now: f64) -> String {
    let tick = if since > 0.0 { js_round((now - since) / 1000.0).max(0.0) } else { 0.0 };
    let shown = fmt_duration(Some(tick * 1000.0));
    if shown.is_empty() {
        "0:00".to_string()
    } else {
        shown
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Starting,
    Stopping,
}

// Returns the record row's words: starting, saving, stop with the clock, or start.
pub fn record_words(pending: Option<Pending>, recording: bool, clock: &str) -> String {
    match (pending, recording) {
        (Some(Pending::Starting), _) => t("overlay.captures.starting"),
        (Some(Pending::Stopping), _) => t("overlay.captures.saving"),
        (None, true) => rich("overlay.captures.stopRecording", &[])
            .into_iter()
            .map(|piece| match piece {
                Piece::Timer => clock.to_string(),
                Piece::Text(words) | Piece::Chip(words) | Piece::ScreenReaderOnly(words) => words,
            })
            .collect(),
        (None, false) => t("overlay.captures.startRecording"),
    }
}

// ------------ Small Pieces ------------
// What the section keeps from the backend's replies until its next update, and a cache that sets a text or a slot's
// display only when it changes.

#[derive(Default)]
struct Inbox {
    support: Option<CaptureSupport>,
    shot: Option<Option<String>>,
    record: Option<String>,
    reopened: bool,
}

type Shared = Rc<RefCell<Inbox>>;

// Writes a backend reply into the section's inbox and marks the overlay changed so it is read.
fn post(cx: &mut Cx, inbox: &Shared, write: impl FnOnce(&mut Inbox)) {
    if let Ok(mut kept) = inbox.try_borrow_mut() {
        write(&mut kept);
    }
    cx.stores.changed.insert(Changed::OVERLAY);
}

#[derive(Default)]
struct Said {
    texts: Vec<(NodeId, TextLook)>,
    shown: Vec<(NodeId, bool)>,
}

impl Said {
    // Sets a node's text only when it differs from what was set last.
    fn put(&mut self, scene: &mut Scene, node: NodeId, look: TextLook) {
        match self.texts.iter_mut().find(|(at, _)| *at == node) {
            Some((_, kept)) if *kept == look => return,
            Some((_, kept)) => *kept = look.clone(),
            None => self.texts.push((node, look.clone())),
        }
        scene.set_content(node, Content::Text(look));
    }

    // Shows or hides a node only when that differs from what was set last.
    fn show(&mut self, scene: &mut Scene, node: NodeId, on: bool, style: Style) {
        match self.shown.iter_mut().find(|(at, _)| *at == node) {
            Some((_, kept)) if *kept == on => return,
            Some((_, kept)) => *kept = on,
            None => self.shown.push((node, on)),
        }
        let display = if on { Display::Flex } else { Display::None };
        scene.set_style(node, Style { display, ..style });
    }
}

// Returns a column style with the given gap between children.
fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Returns a style that lets the node shrink below its text's width.
fn narrow() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// ------------ The Notice ------------
// The section's one notice under its rows, red for an error or amber with a warning mark, until it is dismissed or
// replaced.

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub text: String,
    pub warning: bool,
}

// Returns the colour with its opacity replaced.
fn tinted(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

// Returns the notice's dismiss button props, tinted in the notice's tone.
fn dismiss_props(tone: Color) -> IconButtonProps {
    let look = IconLook {
        side: 26.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.08),
        ink: Ink { rest: tinted(tone, 0.7), hover: tone },
        press_scale: None,
    };
    let icon = Some(Icon { shape: X, size: 14.0, spin: false });
    IconButtonProps { label: t("common.dismiss"), tip: Some(String::new()), icon, look, ..IconButtonProps::default() }
}

// Plants a notice, amber with a warning mark or red for an error, and returns it with its dismiss button.
fn plant_notice(cx: &mut Cx, parent: NodeId, notice: &Notice) -> Option<(NodeId, IconButton)> {
    let (tone, ink) = if notice.warning { (AMBER, WARNING) } else { (RED, DANGER_SOFT) };
    let scene = cx.scene()?;
    let node = scene.add(parent, Content::Box(plate(tinted(tone, 0.08), Some((tinted(tone, 0.3), false)), RADIUS_UI)));
    let padding = Edges { top: 12.0, right: 14.0, bottom: 12.0, left: 14.0 };
    scene.set_style(node, Style { align: Align::Start, gap: (12.0, 0.0), padding, ..flow() });
    let role = if notice.warning { Role::Status } else { Role::Alert };
    scene.set_access(node, Access::new(role, &notice.text));
    if notice.warning {
        let glyph = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 16.0, spin: false }, ink);
        let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(glyph, Style { size: (Dim::Px(16.0), Dim::Px(16.0)), margin, shrink: 0.0, ..flow() });
    }
    let words = wrapping(scene, node, wrapped(&notice.text, 12.5, ink));
    scene.set_style(words, Style { grow: 1.0, shrink: 1.0, ..narrow() });
    let edge = scene.add(node, Content::Group);
    let margin = Edges { top: Dim::Px(-4.0), right: Dim::Px(-6.0), bottom: Dim::Px(-4.0), left: Dim::Px(0.0) };
    scene.set_style(edge, Style { margin, shrink: 0.0, ..flow() });
    Some((node, IconButton::plant(cx, edge, dismiss_props(ink))))
}

// ------------ Action Rows ------------
// A row that is a button: its icon tile, what pressing it does, and its shortcut as key caps at the right. While a
// recording runs its words turn red and its mark pulses; a row that is waiting is held back.

struct ActionRow {
    node: NodeId,
    icon: NodeId,
    title: NodeId,
    keys_at: NodeId,
    keys: Option<Keys>,
    said: Option<(String, bool)>,
    enabled: bool,
    pulsing: bool,
}

impl ActionRow {
    // Plants a pressable action row with its icon tile, title and room for shortcut key caps.
    fn plant(scene: &mut Scene, parent: NodeId, first: bool, shape: &'static [&'static str], tint: Color) -> ActionRow {
        let node = row(scene, parent, first, ACTION_PAD);
        press_row(scene, node, first);
        let icon = tile(scene, node, shape, tint);
        let title = row_title(scene, node);
        let keys_at = scene.add(node, Content::Group);
        scene.set_style(keys_at, Style { shrink: 0.0, ..flow() });
        scene.set_input(keys_at, Input { hit: Hit::None, ..Input::default() });
        ActionRow { node, icon, title, keys_at, keys: None, said: None, enabled: true, pulsing: false }
    }

    // Sets the row's words, red while recording, and its shortcut caps, redrawing only what changed.
    fn dress(&mut self, cx: &mut Cx, words: &str, red: bool, accelerator: &str) {
        match (accelerator.is_empty(), self.keys.as_mut()) {
            (true, Some(_)) => {
                if let Some(gone) = self.keys.take() {
                    gone.remove(cx);
                }
            }
            (false, Some(shown)) => shown.set(cx, KeysProps { accelerator: accelerator.to_string(), compact: true }),
            (false, None) => {
                let props = KeysProps { accelerator: accelerator.to_string(), compact: true };
                self.keys = Some(Keys::plant(cx, self.keys_at, props));
            }
            (true, None) => {}
        }
        let said = (words.to_string(), red);
        if self.said.as_ref() == Some(&said) {
            return;
        }
        if let Some(scene) = cx.scene() {
            let color = if red { DANGER_SOFT } else { white(1.0) };
            scene.set_content(self.title, Content::Text(label(words, theme::sans(14.0, 500), color)));
            scene.set_access(self.node, Access::new(Role::Button, words));
        }
        self.said = Some(said);
    }

    // Holds the row back or lets it be pressed again, dimming it while held.
    fn enable(&mut self, scene: &mut Scene, on: bool) {
        if self.enabled == on {
            return;
        }
        self.enabled = on;
        scene.set_input(self.node, Input { disabled: false, inert: !on, ..pressable(Focus::Stop, !on) });
        scene.set(self.node, Property::Opacity, if on { 1.0 } else { 0.6 });
    }

    // Starts or stops the pulse of the row's icon.
    fn pulse(&mut self, scene: &mut Scene, on: bool) {
        if self.pulsing == on {
            return;
        }
        self.pulsing = on;
        scene.stop(self.icon, Property::Opacity);
        scene.set(self.icon, Property::Opacity, 1.0);
        if on {
            pulse(scene, self.icon);
        }
    }

    // Tells whether the row was activated by the event while it can be pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.enabled && activated(cx, self.node, event)
    }
}

// ------------ The Section ------------

pub struct OverlayCaptures {
    title: NodeId,
    note: NodeId,
    main: NodeId,
    shot: ActionRow,
    record: ActionRow,
    foundation: NodeId,
    mic_title: NodeId,
    mic: Toggle,
    notice_at: NodeId,
    notice: Option<(Notice, NodeId, IconButton)>,
    told: Option<Notice>,
    library: CaptureLibrary,
    said: Said,
    inbox: Shared,
    support: Option<CaptureSupport>,
    shooting: bool,
    pending: Option<Pending>,
    pending_timer: Option<(u32, Pending)>,
    tick: Option<u32>,
    phase: RecordPhase,
    opened: bool,
}

impl OverlayCaptures {
    // Plants the Capture section's rows, microphone switch, notice slot and library, then loads its data.
    pub fn plant(cx: &mut Cx, room: Room, props: &PanelProps) -> Result<OverlayCaptures, String> {
        let gone = || "the overlay's scene is gone".to_string();
        let card = room.left;
        let scene = cx.scene().ok_or_else(gone)?;
        let title = heading(scene, card.head);
        let note = wrapping(scene, card.body, wrapped("", 13.0, FAINT));
        let main = scene.add(card.body, Content::Group);
        scene.set_style(main, column(14.0));
        let actions = GroupBox::plant(cx, main, BoxProps::default()).node;
        let scene = cx.scene().ok_or_else(gone)?;
        let shot = ActionRow::plant(scene, actions, true, CAMERA, TILE_INK);
        let record = ActionRow::plant(scene, actions, false, CIRCLE_DOT, DANGER_SOFT);
        let foundation = wrapping(scene, main, wrapped("", 12.0, FAINT));
        let audio = GroupBox::plant(cx, main, BoxProps::default()).node;
        let scene = cx.scene().ok_or_else(gone)?;
        let mic_row = row(scene, audio, true, ACTION_PAD);
        tile(scene, mic_row, MIC, TILE_INK);
        let mic_title = row_title(scene, mic_row);
        let notice_at = scene.add(card.body, Content::Group);
        scene.set_style(notice_at, Style { display: Display::None, ..column(0.0) });
        let mic = Toggle::plant(cx, mic_row, ToggleProps::default());
        let library = CaptureLibrary::plant(cx, room.right, props).ok_or_else(gone)?;
        let mut captures = OverlayCaptures {
            title,
            note,
            main,
            shot,
            record,
            foundation,
            mic_title,
            mic,
            notice_at,
            notice: None,
            told: None,
            library,
            said: Said::default(),
            inbox: Rc::default(),
            support: None,
            shooting: false,
            pending: None,
            pending_timer: None,
            tick: None,
            phase: cx.stores.overlay.record.clone(),
            opened: cx.stores.overlay.shown,
        };
        let inbox = captures.inbox.clone();
        get_capture_support(cx, move |cx, _, support| post(cx, &inbox, |kept| kept.support = Some(support)));
        media_store::load(cx);
        overlay_store::reload_config(cx);
        overlay_store::reload_status(cx);
        customization_store::hydrate(cx, |_, _| {});
        captures.dress(cx);
        Ok(captures)
    }

    // Hands new props on to the capture library.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        self.library.set(cx, props);
    }

    // Takes backend replies and store changes, then redraws the section.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        self.drain(cx);
        self.follow_open(cx);
        self.follow_record(cx);
        if let Some(text) = self.library.update(cx, changed) {
            self.tell(cx, Some(Notice { text, warning: false }));
        }
        self.dress(cx);
    }

    // Removes the capture library and the notice's dismiss button.
    pub fn remove(mut self, cx: &mut Cx) {
        self.library.remove(cx);
        if let Some((_, _, dismiss)) = self.notice.take() {
            dismiss.remove(cx);
        }
    }

    // ------------ Following The Backend ------------
    // A recording that began while the overlay was closed clears what the section was waiting for.
    // Each record event moves the record row and may leave a notice: audio warnings, a stop reason or a failure.

    // Applies the replies kept in the inbox: support, screenshot and record results, a reopened recording.
    fn drain(&mut self, cx: &mut Cx) {
        let inbox = match self.inbox.try_borrow_mut() {
            Ok(mut inbox) => std::mem::take(&mut *inbox),
            Err(_) => return,
        };
        if let Some(support) = inbox.support {
            self.support = Some(support);
        }
        if let Some(failed) = inbox.shot {
            self.shooting = false;
            if let Some(text) = failed {
                self.tell(cx, Some(Notice { text, warning: false }));
            }
        }
        if let Some(text) = inbox.record {
            self.pending = None;
            self.tell(cx, Some(Notice { text, warning: false }));
        }
        if inbox.reopened {
            self.tell(cx, None);
            self.pending = None;
        }
    }

    // Reloads captures, config and icons when the overlay opens and checks for a recording begun meanwhile.
    fn follow_open(&mut self, cx: &mut Cx) {
        let shown = cx.stores.overlay.shown;
        if shown == self.opened {
            return;
        }
        self.opened = shown;
        if !shown {
            return;
        }
        media_store::load(cx);
        overlay_store::reload_config(cx);
        customization_store::hydrate(cx, |_, _| {});
        let seen = cx.stores.overlay.status.as_ref().and_then(|status| status.recording_since_ms);
        let inbox = self.inbox.clone();
        get_overlay_status(cx, move |cx, _, status| {
            let fresh = status.as_ref().is_some_and(|status| status.recording && status.recording_since_ms != seen);
            overlay_store::set_status(cx.stores, status);
            if fresh {
                post(cx, &inbox, |kept| kept.reopened = true);
            }
        });
    }

    // Follows the record phase, leaving warnings or errors as a notice and reading the status again.
    fn follow_record(&mut self, cx: &mut Cx) {
        let phase = cx.stores.overlay.record.clone();
        if phase == self.phase {
            return;
        }
        self.phase = phase.clone();
        match phase {
            RecordPhase::Starting => {
                self.pending = Some(Pending::Starting);
                return;
            }
            RecordPhase::Recording { audio_warnings } => {
                let text = audio_warnings.join(" ");
                self.tell(cx, (!audio_warnings.is_empty()).then_some(Notice { text, warning: true }));
            }
            RecordPhase::Idle { reason: Some(text) } => self.tell(cx, Some(Notice { text, warning: true })),
            RecordPhase::Failed(text) => self.tell(cx, Some(Notice { text, warning: false })),
            RecordPhase::Idle { reason: None } => {}
        }
        self.pending = None;
        overlay_store::reload_status(cx);
    }

    // Tells whether a recording runs and since when, zero when unknown.
    fn recording(cx: &Cx) -> (bool, f64) {
        let status = cx.stores.overlay.status.as_ref();
        let recording = status.is_some_and(|status| status.recording);
        (recording, status.and_then(|status| status.recording_since_ms).unwrap_or(0.0))
    }

    // Starts or drops the waiting timeout and the clock's one second tick as the state needs.
    fn arm(&mut self, cx: &mut Cx, recording: bool, since: f64) {
        match (self.pending, self.pending_timer) {
            (Some(now), kept) if kept.is_none_or(|(_, was)| was != now) => {
                self.pending_timer = Some((cx.timer(PENDING_TIMEOUT), now));
            }
            (None, Some(_)) => self.pending_timer = None,
            _ => {}
        }
        match (recording && since > 0.0, self.tick) {
            (true, None) => self.tick = Some(cx.timer(TICK)),
            (false, Some(_)) => self.tick = None,
            _ => {}
        }
    }

    // Replaces the section's notice, or clears it when given nothing.
    fn tell(&mut self, cx: &mut Cx, notice: Option<Notice>) {
        self.told = notice;
        if self.notice.as_ref().map(|(notice, _, _)| notice) == self.told.as_ref() {
            return;
        }
        if let Some((_, node, dismiss)) = self.notice.take() {
            dismiss.remove(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(node);
            }
        }
        let planted =
            self.told.clone().and_then(|told| plant_notice(cx, self.notice_at, &told).map(|(node, x)| (told, node, x)));
        let display = if planted.is_some() { Display::Flex } else { Display::None };
        if let Some(scene) = cx.scene() {
            scene.set_style(self.notice_at, Style { display, ..column(0.0) });
        }
        self.notice = planted;
    }

    // ------------ Drawing ------------
    // Everything is worked out again from the stores and drawn where it changed; with no capture support only the
    // line saying so shows.

    // Redraws the rows, shortcuts, microphone switch and support lines from the stores.
    fn dress(&mut self, cx: &mut Cx) {
        let (recording, since) = Self::recording(cx);
        self.arm(cx, recording, since);
        let config = cx.stores.overlay.config.clone().unwrap_or_default();
        let accelerator = |id: &str| {
            config.hotkeys.iter().find(|hotkey| hotkey.id == id).map_or_else(String::new, |hotkey| hotkey.accelerator.clone())
        };
        let (shot_keys, rec_keys) = (accelerator(SHOT_KEY), accelerator(REC_KEY));
        let support = self.support.unwrap_or(CaptureSupport { supported: true, recording_supported: true });
        let unsupported = self.support.is_some_and(|support| !support.supported);
        let mic_on = selected_tracks(cx.stores).iter().any(|track| track == MIC_TRACK);
        let mic_usable = config.audio_tracks.iter().find(|track| track.id == MIC_TRACK).is_none_or(|track| track.available);
        let mic_words = t("overlay.captures.micInClips");
        let aria = Some(mic_words.clone());
        self.mic.set(cx, ToggleProps { checked: mic_on, disabled: !mic_usable, aria, compact: false });
        let shooting = if self.shooting { "overlay.captures.takingScreenshot" } else { "overlay.captures.takeScreenshot" };
        self.shot.dress(cx, &t(shooting), false, &shot_keys);
        let words = record_words(self.pending, recording, &elapsed(since, now_ms()));
        self.record.dress(cx, &words, recording, &rec_keys);
        let Some(scene) = cx.scene() else {
            return;
        };
        title(scene, self.title, &t("overlay.app.capture"));
        self.shot.enable(scene, !self.shooting);
        self.record.enable(scene, self.pending.is_none() && (support.recording_supported || recording));
        self.record.pulse(scene, recording);
        let said = &mut self.said;
        said.put(scene, self.note, wrapped(&t("overlay.captures.unsupported"), 13.0, FAINT));
        said.show(scene, self.note, unsupported, narrow());
        said.show(scene, self.main, !unsupported, column(14.0));
        said.put(scene, self.foundation, wrapped(&t("overlay.captures.needsMediaFoundation"), 12.0, FAINT));
        said.show(scene, self.foundation, !support.recording_supported, narrow());
        said.put(scene, self.mic_title, label(&mic_words, theme::sans(14.0, 500), white(1.0)));
    }

    // ------------ Input ------------
    // The captures card and its viewer hear every event first. The rows start their work and wait for the backend;
    // the microphone switch adds the microphone to the audio tracks setting or takes it out.

    // Handles the library, timers, notice, rows and microphone switch, telling whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.library.event(cx, event) {
            return true;
        }
        if let Event::Timer(id) = event {
            return self.timed(cx, *id);
        }
        if self.notice.as_mut().is_some_and(|(_, _, dismiss)| dismiss.event(cx, event).is_some()) {
            self.tell(cx, None);
            return true;
        }
        if self.shot.event(cx, event) {
            self.screenshot(cx);
            return true;
        }
        if self.record.event(cx, event) {
            self.toggle_recording(cx);
            return true;
        }
        if self.mic.event(cx, event).is_some() {
            let next = toggled_audio_tracks(&selected_tracks(cx.stores), MIC_TRACK).join(",");
            settings_store::set(cx, "overlayAudioTracks", &next);
            return true;
        }
        false
    }

    // Handles the waiting timeout and the clock tick, telling whether the timer was one of them.
    fn timed(&mut self, cx: &mut Cx, id: u32) -> bool {
        if self.pending_timer.is_some_and(|(timer, _)| timer == id) {
            (self.pending, self.pending_timer) = (None, None);
            overlay_store::reload_status(cx);
            self.dress(cx);
            return true;
        }
        if self.tick == Some(id) {
            self.tick = None;
            self.dress(cx);
            return true;
        }
        false
    }

    // Takes a screenshot through the backend, ignored while one is being taken.
    fn screenshot(&mut self, cx: &mut Cx) {
        if self.shooting {
            return;
        }
        self.shooting = true;
        self.tell(cx, None);
        self.dress(cx);
        let inbox = self.inbox.clone();
        rpc::call(cx, "overlay-screenshot", Vec::new(), move |cx, _, reply| {
            let failed = reply.failed().then(|| reply.error_or("overlay.captures.screenshotFailed"));
            post(cx, &inbox, |kept| kept.shot = Some(failed));
        });
    }

    // Starts or stops a recording through the backend, ignored while one is pending.
    fn toggle_recording(&mut self, cx: &mut Cx) {
        if self.pending.is_some() {
            return;
        }
        let (recording, _) = Self::recording(cx);
        self.pending = Some(if recording { Pending::Stopping } else { Pending::Starting });
        self.dress(cx);
        let inbox = self.inbox.clone();
        rpc::call(cx, "overlay-record", Vec::new(), move |cx, _, reply| {
            if reply.failed() {
                let text = reply.error_or("overlay.captures.recordingStartFailed");
                post(cx, &inbox, |kept| kept.record = Some(text));
            }
        });
    }
}

// ------------ Tests ------------
// The comma lists, the record row's words and the elapsed clock, each as the web worked them out.

#[cfg(test)]
mod tests;
