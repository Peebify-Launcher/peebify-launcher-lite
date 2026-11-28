// ------------ Game Overlay ------------
// Runs the in-game overlay: its hotkeys, capture folder, audio tracks and clip recording settings.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::process::Child;

use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::host::App;
use super::{arg_str, err_response, ok_with};

pub(crate) mod capture;
pub(crate) mod hud;
mod hud_rules;
mod manager;
pub(crate) mod recorder;
mod windows;
#[cfg(test)]
mod tests;

pub(super) use manager::{get_overlay_status, overlay_record, overlay_toggle, suspend_overlay_hotkeys};
pub(super) use windows::{client_rect, game_hwnd, hud_failed, hud_ready, is_exclusive_fullscreen, Rect};
pub(crate) use manager::OverlayManager;
pub(crate) use windows::{drawer_failed, drawer_hwnd, drawer_ready, DRAWER_LABEL};
use windows::drawer_is_open;

const HELPER_EXIT_WAIT: Duration = Duration::from_secs(5);
const FEEDBACK_HOLD_MS: i64 = 5_000;

pub const AUDIO_TRACKS: &[(&str, &str, bool)] = &[
    ("desktop", "Desktop", false),
    ("mic", "Microphone", false),
    ("game", "Game only", true),
    ("discord", "Discord only", true),
];

pub const HOTKEYS: &[(&str, &str, &str)] = &[
    ("overlayHotkey", "Open the overlay", "Alt+P"),
    ("overlayShotHotkey", "Screenshot", "Alt+S"),
    ("overlayRecHotkey", "Start or stop recording", "Alt+R"),
];

// Returns the saved shortcut for an overlay hotkey, or its default when none is saved.
fn hotkey_text(read: impl Fn(&str) -> Value, key: &str, default: &str) -> String {
    let stored = read(&format!("behavior.{key}"));
    let text = stored.as_str().filter(|s| !s.is_empty());
    text.unwrap_or(default).to_string()
}

const BARE_KEY_WARNING: &str = "A key on its own does not reach the overlay while a game that runs as administrator is in front, and every supported game does. Combine it with Alt, Ctrl or Shift to be safe.";

const DEFAULT_AUDIO_TRACKS: &str = "desktop,mic";

// Tells whether this Windows build can capture one app's audio on its own track.
pub fn supports_per_app_audio() -> bool {
    let build: u32 = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .ok()
        .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber").ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    build >= 20348
}

// Returns the default capture folder, a Peebify folder inside the user's Videos.
pub fn default_capture_dir() -> PathBuf {
    crate::backend::system::host::videos_dir()
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Videos")
        })
        .join("Peebify")
}

// Returns the folder screenshots and clips are saved to.
pub fn capture_dir(app: &App) -> PathBuf {
    capture_dir_in(&app.backend().config)
}

// Returns the chosen capture folder from the config, or the default one when none is set.
fn capture_dir_in(config: &crate::backend::system::config::LauncherConfig) -> PathBuf {
    let configured = config.get("behavior.overlayCaptureFolder");
    match configured.as_str().filter(|s| !s.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_capture_dir(),
    }
}

// Reads a comma separated setting as a list, using the fallback when it is not set.
fn csv_setting(app: &App, key: &str, fallback: &str) -> Vec<String> {
    let raw = app.backend().config.get(key);
    let text = raw.as_str().unwrap_or(fallback);
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// Returns the overlay's hotkeys, audio tracks, capture folder and recording estimate for the page.
pub(super) async fn get_overlay_config(app: &App) -> Result<Value, String> {
    let config = &app.backend().config;

    let hotkeys: Vec<Value> = HOTKEYS
        .iter()
        .map(|(key, label, default)| {
            json!({
                "id": key,
                "label": label,
                "accelerator": hotkey_text(|k| config.get(k), key, default),
                "default": default,
            })
        })
        .collect();

    let per_app_audio = supports_per_app_audio();
    let tracks: Vec<Value> = AUDIO_TRACKS
        .iter()
        .map(|(id, label, needs_win11)| {
            json!({
                "id": id,
                "label": label,
                "available": !needs_win11 || per_app_audio,
            })
        })
        .collect();

    let folder = capture_dir(app);
    Ok(ok_with(json!({
        "hotkeys": hotkeys,
        "audioTracks": tracks,
        "selectedAudioTracks": csv_setting(app, "behavior.overlayAudioTracks", DEFAULT_AUDIO_TRACKS),
        "perAppAudio": per_app_audio,
        "captureFolder": folder.to_string_lossy(),
        "captureFolderIsDefault": folder == default_capture_dir(),
        "launchAction": config.get("behavior.launchAction"),
        "recEstimate": rec_estimate(),
    })))
}

// Returns the recorder's bitrate model with the game window's size, or the screen's when no game runs.
fn rec_estimate() -> Value {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let (width, height) = game_hwnd()
        .and_then(client_rect)
        .map(|rect| (rect.width, rect.height))
        .unwrap_or_else(|| unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) });
    let mut model = recorder::bitrate_model();
    model["sourceWidth"] = json!(width.max(0));
    model["sourceHeight"] = json!(height.max(0));
    model
}

// Saves a new overlay shortcut, refusing ones that are invalid or already used elsewhere.
pub(super) async fn set_overlay_hotkey(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(id) = arg_str(args, 0) else {
        return Ok(err_response("No hotkey was specified."));
    };
    let Some((key, _, default)) = HOTKEYS.iter().find(|(k, _, _)| *k == id) else {
        return Ok(err_response("That isn't an overlay hotkey."));
    };

    let accelerator = arg_str(args, 1).unwrap_or(default).trim().to_string();
    let Some(parsed) = parse_accelerator(&accelerator) else {
        return Ok(err_response(
            "That shortcut won't work. Use a function key, or a modifier plus another key.",
        ));
    };
    let warning = (!accelerator.contains('+')).then_some(BARE_KEY_WARNING);

    let clash = HOTKEYS.iter().find_map(|(other, label, other_default)| {
        if other == key {
            return None;
        }
        let config = &app.backend().config;
        let current = hotkey_text(|k| config.get(k), other, other_default);
        (parse_accelerator(&current) == Some(parsed)).then_some(label)
    });
    if let Some(label) = clash {
        return Ok(err_response(format!(
            "\"{label}\" already uses that shortcut."
        )));
    }
    let loader =
        crate::backend::mods::xxmi::loader_key_using(&app.backend().config, |text| same_key(text, &accelerator));
    if let Some((label, game)) = loader {
        return Ok(err_response(format!("The mod loader's \"{label}\" for {game} already uses that shortcut.")));
    }

    app.backend().config.set(
        &format!("behavior.{key}"),
        Value::String(accelerator.clone()),
    );
    log::info!("overlay: {key} bound to {accelerator}");
    app.backend().overlay.publish_hotkeys();
    let _ = app.emit("settings-changed", json!({ "key": key, "value": accelerator }));
    Ok(ok_with(
        json!({ "id": key, "accelerator": accelerator, "warning": warning }),
    ))
}

// Lets the player pick the capture folder, or resets it to the default when given none.
pub(super) async fn set_overlay_capture_folder(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let state = app.backend();

    if args.first() == Some(&Value::Null) || args.first().and_then(Value::as_str) == Some("") {
        let default_dir = default_capture_dir();
        state.config.set(
            "behavior.overlayCaptureFolder",
            Value::String(String::new()),
        );
        let _ = app.emit("settings-changed", json!({ "key": "overlayCaptureFolder" }));
        return Ok(ok_with(json!({
            "path": default_dir.to_string_lossy(),
            "isDefault": true,
        })));
    }

    let owner = if drawer_is_open() {
        DRAWER_LABEL
    } else {
        "main"
    };
    let picked = crate::backend::system::fs_util::dialog::pick_folder(
        Pick {
            title: "Choose where captures are saved".into(),
            owner,
            ..Pick::default()
        },
    )
    .await?;
    let Some(path) = picked.as_deref() else {
        return Ok(json!({ "success": false, "cancelled": true }));
    };

    state.config.set(
        "behavior.overlayCaptureFolder",
        Value::String(path.to_string()),
    );
    log::info!("overlay: captures will be saved to {path}");
    let _ = app.emit("settings-changed", json!({ "key": "overlayCaptureFolder" }));
    Ok(ok_with(json!({ "path": path, "isDefault": false })))
}

// Closes the overlay drawer and brings the launcher window to the front.
pub(super) async fn open_launcher(app: &App) -> Result<Value, String> {
    let state = app.backend();
    state.overlay.close_drawer(false);
    state.window.show_window();
    Ok(super::ok_response())
}

// Opens the capture folder in Explorer, creating it first if needed.
pub(super) async fn open_capture_folder(app: &App) -> Result<Value, String> {
    let dir = capture_dir(app);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Ok(err_response(format!("Could not open that folder: {e}")));
    }
    crate::backend::system::fs_util::dialog::open_folder(&dir)?;
    Ok(super::ok_response())
}

#[derive(Debug, Default, PartialEq)]
struct HotkeyReport {
    registered: Vec<String>,
    unregistered: Vec<String>,
    invalid: Vec<String>,
}

impl HotkeyReport {
    // Formats which hotkeys were registered, not registered or invalid for the log.
    fn describe(&self) -> String {
        let list = |keys: &[String]| {
            if keys.is_empty() {
                "none".to_string()
            } else {
                keys.join(", ")
            }
        };
        let mut text = format!(
            "hotkeys registered: {}; not registered: {}",
            list(&self.registered),
            list(&self.unregistered)
        );
        if !self.invalid.is_empty() {
            text.push_str(&format!("; invalid: {}", list(&self.invalid)));
        }
        text
    }
}

// Sorts the overlay hotkeys into registered, not registered and invalid from the helper's bits.
fn hotkey_report(stored: impl Fn(&str) -> Value, bits: u32) -> HotkeyReport {
    let mut report = HotkeyReport::default();
    for (index, (key, _, default)) in HOTKEYS.iter().enumerate() {
        let text = hotkey_text(&stored, key, default);
        if parse_accelerator(&text).is_none() {
            report.invalid.push(text);
        } else if bits & (1 << index) != 0 {
            report.registered.push(text);
        } else {
            report.unregistered.push(text);
        }
    }
    report
}

// Waits a few seconds for the previous overlay helper to exit, then ends it.
async fn retire_helper(mut child: Child) {
    let deadline = Instant::now() + HELPER_EXIT_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                log::info!("overlay: the previous helper has exited ({status})");
                return;
            }
            Ok(None) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(None) => {
                log::warn!(
                    "overlay: the previous helper did not exit within {}s, so it is being ended",
                    HELPER_EXIT_WAIT.as_secs()
                );
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                return;
            }
            Err(e) => {
                log::warn!("overlay: could not check on the previous helper ({e})");
                return;
            }
        }
    }
}

// Returns when a process started in Unix milliseconds, or nothing when it cannot be opened.
fn process_started_ms(pid: u32) -> Option<i64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    if pid == 0 {
        return None;
    }
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let timed = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let timed = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(handle);
        timed
    };
    let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    (timed && ticks != 0).then(|| (ticks / 10_000) as i64 - UNIX_EPOCH_MS)
}

// Tells whether two shortcut texts name the same key combination.
fn same_key(one: &str, other: &str) -> bool {
    parse_accelerator(one).is_some_and(|key| parse_accelerator(other) == Some(key))
}

// Returns the label of the overlay hotkey that already uses the shortcut, if any.
pub(super) fn hotkey_using(
    config: &crate::backend::system::config::LauncherConfig,
    accelerator: &str,
) -> Option<&'static str> {
    HOTKEYS
        .iter()
        .find(|(key, _, default)| same_key(&hotkey_text(|k| config.get(k), key, default), accelerator))
        .map(|(_, label, _)| *label)
}

// Parses a shortcut into modifier flags and a key code, allowing bare keys only for function keys.
fn parse_accelerator(text: &str) -> Option<(u32, u32)> {
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_WIN: u32 = 0x0008;

    let mut modifiers = 0u32;
    let mut key: Option<u32> = None;

    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" => modifiers |= MOD_CONTROL,
            "alt" => modifiers |= MOD_ALT,
            "shift" => modifiers |= MOD_SHIFT,
            "win" => modifiers |= MOD_WIN,
            other => {
                if key.is_some() {
                    return None;
                }
                key = virtual_key(other);
            }
        }
    }

    let vk = key?;
    let bare_ok = (0x70..=0x87).contains(&vk);
    (modifiers != 0 || bare_ok).then_some((modifiers, vk))
}

// Returns the Windows key code of a lower case key name, or nothing for keys it does not know.
fn virtual_key(lowercase: &str) -> Option<u32> {
    if let Some(number) = lowercase.strip_prefix('f') {
        if let Ok(n) = number.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    let mut chars = lowercase.chars();
    let (first, rest) = (chars.next()?, chars.next());
    if rest.is_some() {
        return match lowercase {
            "space" => Some(0x20),
            "tab" => Some(0x09),
            "insert" => Some(0x2D),
            "delete" => Some(0x2E),
            "home" => Some(0x24),
            "end" => Some(0x23),
            "pageup" => Some(0x21),
            "pagedown" => Some(0x22),
            "arrowleft" => Some(0x25),
            "arrowup" => Some(0x26),
            "arrowright" => Some(0x27),
            "arrowdown" => Some(0x28),
            "enter" => Some(0x0D),
            "backspace" => Some(0x08),
            _ => None,
        };
    }
    match first {
        'a'..='z' => Some(first.to_ascii_uppercase() as u32),
        '0'..='9' => Some(first as u32),
        _ => None,
    }
}

// ------------ Discord Audio Clients ------------
// Finds which Discord apps are running (stable, PTB, Canary, Development) so the recorder can capture Discord's
// voice audio, and answers the overlay with that list.

pub const AUDIO_CLIENTS: &[(&str, &str)] = &[
    ("discord.exe", "Discord"),
    ("discordptb.exe", "Discord PTB"),
    ("discordcanary.exe", "Discord Canary"),
    ("discorddevelopment.exe", "Discord Development"),
];

// Lists each running Discord app with its label and the pid of its top process.
pub fn running_audio_clients() -> Vec<(String, String, u32)> {
    let processes = crate::backend::system::process_utils::snapshot_with_parents();
    let mut out: Vec<(String, String, u32)> = Vec::new();

    for (executable, label) in AUDIO_CLIENTS {
        let mine: Vec<(u32, u32)> = processes
            .iter()
            .filter(|(name, _, _)| name == executable)
            .map(|(_, pid, parent)| (*pid, *parent))
            .collect();
        if mine.is_empty() {
            continue;
        }
        let owned: Vec<u32> = mine.iter().map(|(pid, _)| *pid).collect();
        let root = mine
            .iter()
            .find(|(_, parent)| !owned.contains(parent))
            .map(|(pid, _)| *pid)
            .unwrap_or(mine[0].0);
        out.push(((*executable).to_string(), (*label).to_string(), root));
    }
    out
}

// Answers the overlay with the running Discord apps it can record voice audio from.
pub(in crate::backend) async fn list_audio_clients() -> Result<Value, String> {
    let clients: Vec<Value> = running_audio_clients()
        .into_iter()
        .map(|(id, label, pid)| json!({ "id": id, "label": label, "pid": pid }))
        .collect();
    Ok(crate::backend::ok_with(json!({ "clients": clients })))
}

// ------------ Recording ------------
// The clip recorder: started on first use, toggled by the hotkey or the drawer with the resolution, codec, folder and
// audio track settings, and refused with the reason the readout shows.

impl OverlayManager {
    // Returns the clip recorder, starting it on first use.
    fn recorder(&self) -> &recorder::RecorderHandle {
        self.recorder
            .get_or_init(|| recorder::start(self.app.clone()))
    }

    // Tells whether a clip is being recorded right now.
    pub fn is_recording(&self) -> bool {
        self.recorder.get().is_some_and(|r| r.status.is_recording())
    }

    // Stops the recording and waits up to the timeout, giving true when no recorder ever started.
    pub fn stop_recording_and_wait(&self, timeout: Duration) -> bool {
        self.recorder
            .get()
            .is_none_or(|recorder| recorder.stop_and_wait(timeout))
    }

    // Returns the file the current recording is being written to, or nothing when idle.
    pub fn active_recording_path(&self) -> Option<PathBuf> {
        let recorder = self.recorder.get()?;
        (!recorder.status.is_idle())
            .then(|| recorder.status.active_path())
            .flatten()
    }

    // Builds the recorder settings from the saved resolution, codec, frame rate, quality and folder.
    fn rec_settings(&self) -> recorder::RecSettings {
        let config = self.config();
        let number = |key: &str, fallback: u32| {
            config
                .get(&format!("behavior.{key}"))
                .as_str()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(fallback)
        };
        let (audio, warnings) = self.audio_sources();
        recorder::RecSettings {
            height: match config.get("behavior.overlayRecRes").as_str() {
                Some("720") => 720,
                Some("1080") => 1080,
                Some("1440") => 1440,
                _ => 0,
            },
            codec: config
                .get("behavior.overlayRecCodec")
                .as_str()
                .unwrap_or("h264")
                .to_string(),
            fps: number("overlayRecFps", 60).clamp(24, 240),
            quality: config
                .get("behavior.overlayRecQuality")
                .as_str()
                .unwrap_or("balanced")
                .to_string(),
            directory: capture_dir(&self.app),
            audio,
            warnings,
        }
    }

    // Returns the audio sources to record from the chosen tracks, with warnings for ones left out.
    fn audio_sources(&self) -> (Vec<recorder::AudioSource>, Vec<String>) {
        use recorder::AudioSource;
        use recorder::audio::SourceKind;

        let chosen = csv_setting(
            &self.app,
            "behavior.overlayAudioTracks",
            DEFAULT_AUDIO_TRACKS,
        );
        let mut sources = Vec::new();
        let mut warnings = Vec::new();
        let source = |kind: SourceKind, name: &str| AudioSource {
            kind,
            name: name.to_string(),
        };
        let desktop = chosen.iter().any(|t| t == "desktop");

        if desktop {
            sources.push(source(SourceKind::Desktop, "desktop"));
        }
        if chosen.iter().any(|t| t == "mic") {
            sources.push(source(SourceKind::Microphone, "microphone"));
        }

        if desktop {
            if chosen.iter().any(|t| t == "game" || t == "discord") {
                log::info!(
                    "recorder: desktop audio already carries the game and Discord, so those tracks are not captured separately"
                );
            }
            return (sources, warnings);
        }

        if !supports_per_app_audio() {
            if chosen.iter().any(|t| t == "game" || t == "discord") {
                log::warn!(
                    "recorder: this build of Windows cannot capture one app's audio, so the game and Discord tracks are skipped"
                );
                warnings.push(
                    "No game or Discord audio in this clip: this version of Windows cannot capture one app's audio."
                        .to_string(),
                );
            }
            return (sources, warnings);
        }

        if chosen.iter().any(|t| t == "game") {
            match self.game_pid() {
                0 => {
                    log::warn!("recorder: no game process to capture audio from");
                    warnings.push(
                        "No game audio in this clip: the game process was not found.".to_string(),
                    );
                }
                pid => sources.push(source(SourceKind::Process(pid), "game")),
            }
        }

        if chosen.iter().any(|t| t == "discord") {
            let wanted = csv_setting(&self.app, "behavior.overlayAudioDiscord", "");
            let running = running_audio_clients();
            if running.is_empty() {
                log::warn!("recorder: no Discord client is running, so its audio is not captured");
                warnings.push("No Discord audio in this clip: Discord is not running.".to_string());
            }
            let chosen_client = |id: &String| wanted.is_empty() || wanted.contains(id);
            let take_all = !running.is_empty() && !running.iter().any(|(id, _, _)| chosen_client(id));
            if take_all {
                log::warn!(
                    "recorder: none of the chosen Discord clients ({}) is running, so every running Discord client is captured instead",
                    wanted.join(", ")
                );
            }
            for (id, label, pid) in running {
                if take_all || chosen_client(&id) {
                    log::info!("recorder: capturing audio from {label} (pid {pid})");
                    sources.push(source(SourceKind::Process(pid), &label));
                }
            }
        }

        (sources, warnings)
    }

    // Starts or stops a clip, refusing with a reason when recording cannot start.
    pub fn toggle_recording(&self) -> Result<(), String> {
        let idle = self.recorder.get().is_none_or(|r| r.status.toggle_starts());
        if idle && !recorder::recording_supported() {
            return self.refuse_recording(
                "Recording needs Windows Media Foundation. Install the Media Feature Pack from Optional features.",
            );
        }
        let hwnd = match game_hwnd() {
            Some(hwnd) => hwnd as i64,
            None if idle => return self.refuse_recording("No game is running."),
            None => 0,
        };
        let game_id = self.capture_game_id();
        let settings = self.rec_settings();
        self.recorder().toggle(hwnd, &game_id, settings);
        Ok(())
    }

    // Tells the overlay why recording was refused and returns that reason as an error.
    fn refuse_recording(&self, error: &str) -> Result<(), String> {
        let _ = self.app.emit("overlay-record-failed", json!({ "error": error }));
        Err(error.to_string())
    }

    // Returns when the current recording started in milliseconds, or zero when not recording.
    pub(in crate::backend) fn recording_since_ms(&self) -> u64 {
        self.recorder
            .get()
            .filter(|r| r.status.is_recording())
            .map(|r| r.status.started_ms())
            .unwrap_or(0)
    }
}
