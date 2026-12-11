// ------------ Clip Recorder ------------
// Records the game window to an MP4 for the overlay's clip button, with sound mixed in from WASAPI.
// Frames come from Windows Graphics Capture through a Media Foundation encoder. Only runs on Windows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};

use serde_json::json;
use windows::Win32::Foundation::{HMODULE as WHMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorOutputView, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
    D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVGOPSize, ICodecAPI, IMF2DBuffer2, IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFByteStream, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader, MF2DBuffer_LockFlags_Read,
    MFMediaType_Video,
    MFTranscodeContainerType_MPEG4, MF_BYTESTREAM_CONTENT_TYPE, MF_SOURCE_READER_ANY_STREAM, MF_TRANSCODE_CONTAINERTYPE,
    MFNominalRange_16_235, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_RGB32,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, IStream, COINIT_MULTITHREADED, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::{VARIANT, VT_UI4};
use windows::core::{Interface, GUID, HRESULT, PCWSTR};

use crate::backend::overlay::capture::Region;
use crate::backend::overlay::recorder_session::Session;
use crate::backend::system::host::App;

pub(super) const RING: usize = 6;
pub(super) const REGION_CHECK: std::time::Duration = std::time::Duration::from_secs(1);
pub(super) const SLEEP_GAP_100NS: u64 = 50_000_000;
pub(super) const AUDIO_CHUNK_FRAMES: usize = super::recorder_session::SAMPLE_RATE as usize;
const AUDIO_LEAD_SECONDS: u64 = 5;
pub(super) const AUDIO_READY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

const STATE_IDLE: u8 = 0;
const STATE_STARTING: u8 = 1;
const STATE_RECORDING: u8 = 2;
const STATE_STOPPING: u8 = 3;

pub struct RecorderStatus {
    state: AtomicU8,
    started_ms: AtomicU64,
    replaying: std::sync::atomic::AtomicBool,
    active: parking_lot::Mutex<Option<PathBuf>>,
}

impl RecorderStatus {
    // Creates the status in the idle state with no active clip.
    fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_IDLE),
            started_ms: AtomicU64::new(0),
            replaying: std::sync::atomic::AtomicBool::new(false),
            active: parking_lot::Mutex::new(None),
        }
    }

    // Tells whether a clip is being recorded right now.
    pub fn is_recording(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_RECORDING
    }

    // Tells whether the recorder is idle, neither starting, recording nor stopping.
    pub fn is_idle(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_IDLE
    }

    // Tells whether a toggle would start a new clip rather than stop the current one.
    pub fn toggle_starts(&self) -> bool {
        matches!(
            self.state.load(Ordering::Acquire),
            STATE_IDLE | STATE_STOPPING
        )
    }

    // Returns the final path of the clip being recorded, or nothing when none is running.
    pub fn active_path(&self) -> Option<PathBuf> {
        self.active.lock().clone()
    }

    // Returns when the current clip started, in milliseconds since the epoch.
    pub fn started_ms(&self) -> u64 {
        self.started_ms.load(Ordering::Relaxed)
    }

    // Tells whether the replay buffer is keeping the last half minute right now.
    pub fn is_replaying(&self) -> bool {
        self.replaying.load(Ordering::Acquire)
    }
}

pub struct AudioSource {
    pub kind: super::recorder_session::SourceKind,
    pub name: String,
}

pub struct RecSettings {
    pub height: u32,
    pub fps: u32,
    pub quality: String,
    pub directory: PathBuf,
    pub audio: Vec<AudioSource>,
    pub warnings: Vec<String>,
    pub codec: String,
}

// Tells whether this machine can record, which needs Media Foundation to be present.
pub(super) fn recording_supported() -> bool {
    ready()
}

// Builds the warning shown when a chosen audio source is missing from the clip.
pub(super) fn audio_warning(name: &str, error: &str) -> String {
    format!("No {name} audio in this clip: {error}")
}

// ------------ Recorder Thread ------------
// The overlay drives the recorder thread through a RecorderHandle. An armed instant replay keeps the thread running
// between clips; otherwise it ends after an idle minute and starts again on the next toggle.
const IDLE_EXIT: std::time::Duration = std::time::Duration::from_secs(60);

pub(super) enum Command {
    Toggle {
        hwnd: i64,
        game_id: String,
        settings: RecSettings,
    },
    Stop,
    Shutdown,
    Replay {
        hwnd: i64,
        game_id: String,
        settings: RecSettings,
    },
    ReplayOff,
    SaveReplay,
}

pub(super) struct Armed {
    hwnd: i64,
    game_id: String,
    settings: RecSettings,
}

type Slot = Arc<parking_lot::Mutex<Option<Sender<Command>>>>;

pub struct RecorderHandle {
    app: App,
    tx: Slot,
    pub status: Arc<RecorderStatus>,
}

impl RecorderHandle {
    // Starts or stops a clip, starting the recorder thread again when it has ended.
    pub fn toggle(&self, hwnd: i64, game_id: &str, settings: RecSettings) {
        self.deliver(Command::Toggle { hwnd, game_id: game_id.to_string(), settings });
    }

    // Keeps the last half minute of the game window in memory, starting the recorder thread when needed.
    pub fn arm_replay(&self, hwnd: i64, game_id: &str, settings: RecSettings) {
        self.deliver(Command::Replay { hwnd, game_id: game_id.to_string(), settings });
    }

    // Stops the replay buffer and lets its memory go.
    pub fn disarm_replay(&self) {
        self.send(Command::ReplayOff);
    }

    // Asks the replay buffer to save what it holds as a clip.
    pub fn save_replay(&self) {
        self.send(Command::SaveReplay);
    }

    // Hands a command to the recorder thread, starting a fresh thread when none is running.
    fn deliver(&self, command: Command) {
        let mut tx = self.tx.lock();
        let command = match tx.as_ref() {
            Some(sender) => match sender.send(command) {
                Ok(()) => return,
                Err(std::sync::mpsc::SendError(command)) => command,
            },
            None => command,
        };
        self.start_with(&mut tx, command);
    }

    // Starts a fresh recorder thread and hands it the command.
    fn start_with(&self, tx: &mut Option<Sender<Command>>, command: Command) {
        *tx = spawn_thread(self.app.clone(), Arc::clone(&self.tx), Arc::clone(&self.status));
        if let Some(sender) = tx.as_ref() {
            let _ = sender.send(command);
        }
    }

    // Sends a command to the recorder thread, doing nothing when no thread is running.
    fn send(&self, command: Command) {
        if let Some(sender) = self.tx.lock().as_ref() {
            let _ = sender.send(command);
        }
    }

    // Asks the recorder to stop the current clip.
    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    // Stops the clip and blocks until the recorder is idle, returning false on timeout.
    pub fn stop_and_wait(&self, timeout: std::time::Duration) -> bool {
        if self.status.is_idle() {
            return true;
        }
        self.stop();
        let deadline = std::time::Instant::now() + timeout;
        while !self.status.is_idle() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        true
    }
}

impl Drop for RecorderHandle {
    // Tells the recorder thread to shut down when the handle goes away.
    fn drop(&mut self) {
        self.send(Command::Shutdown);
    }
}

// Creates the recorder handle without starting its thread until the first toggle.
pub fn start(app: App) -> RecorderHandle {
    RecorderHandle { app, tx: Arc::new(parking_lot::Mutex::new(None)), status: Arc::new(RecorderStatus::new()) }
}

// Starts the recorder thread with COM set up, returning its command sender or nothing on failure.
fn spawn_thread(app: App, slot: Slot, status: Arc<RecorderStatus>) -> Option<Sender<Command>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("overlay-recorder".into())
        .spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if ready() {
                run(&app, &rx, &status, &slot);
            } else {
                log::warn!("recorder: Media Foundation is not present, recording is unavailable");
            }
            unsafe { CoUninitialize() };
        });
    match spawned {
        Ok(_) => Some(tx),
        Err(e) => {
            log::error!("recorder: could not start its thread: {e}");
            None
        }
    }
}

// Runs the recorder thread's loop: clips on toggle, the replay buffer while armed, ending after a minute idle.
fn run(app: &App, rx: &Receiver<Command>, status: &Arc<RecorderStatus>, slot: &Slot) {
    use std::sync::mpsc::RecvTimeoutError;
    let _ = unsafe { start_up() };
    let mut queue = std::collections::VecDeque::new();
    let mut armed: Option<Armed> = None;
    loop {
        if queue.is_empty() {
            if let Some(arm) = armed.as_ref() {
                if !replay(app, rx, status, arm, &mut queue) {
                    armed = None;
                }
                continue;
            }
        }
        let command = match queue.pop_front() {
            Some(command) => Ok(command),
            None => rx.recv_timeout(IDLE_EXIT),
        };
        match command {
            Ok(Command::Toggle {
                hwnd,
                game_id,
                settings,
            }) => {
                status.state.store(STATE_STARTING, Ordering::Release);
                let _ = app.emit("overlay-record-starting", json!({ "gameId": game_id }));
                let begun = Session::begin(hwnd, &game_id, &settings, None);
                let (cancelled, shutdown) = pending_while_starting(rx, &mut queue);
                match begun {
                    Ok(session) if cancelled || shutdown => {
                        abandon(app, status, session, &game_id)
                    }
                    Ok(session) => record(app, rx, status, session, &game_id, &mut queue),
                    Err(e) => {
                        status.state.store(STATE_IDLE, Ordering::Release);
                        log::warn!("recorder: could not start ({e})");
                        let _ = app.emit(
                            "overlay-record-failed",
                            json!({ "gameId": game_id, "error": e }),
                        );
                    }
                }
                if shutdown {
                    break;
                }
            }
            Ok(Command::Replay { hwnd, game_id, settings }) => armed = Some(Armed { hwnd, game_id, settings }),
            Ok(Command::ReplayOff) => armed = None,
            Ok(Command::SaveReplay) => {
                let _ = app.emit("overlay-replay-failed", json!({ "error": REPLAY_OFF }));
            }
            Ok(Command::Stop) => {}
            Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let mut held = slot.lock();
                match rx.try_recv() {
                    Ok(command) => queue.push_back(command),
                    Err(_) => {
                        *held = None;
                        log::debug!("recorder: idle for a minute, so its thread ends until the next clip");
                        break;
                    }
                }
            }
        }
    }
    unsafe { shut_down() };
}

const REPLAY_OFF: &str = "Instant replay is off for this game.";

// Keeps the replay buffer running until a command needs the thread, telling whether replay stays armed.
fn replay(
    app: &App,
    rx: &Receiver<Command>,
    status: &Arc<RecorderStatus>,
    arm: &Armed,
    queue: &mut std::collections::VecDeque<Command>,
) -> bool {
    let mut session = match Session::begin(arm.hwnd, &arm.game_id, &arm.settings, Some(app)) {
        Ok(session) => session,
        Err(e) => {
            log::warn!("recorder: instant replay could not start ({e})");
            let error = format!("Instant replay could not start. {e}");
            let _ = app.emit("overlay-replay-failed", json!({ "gameId": arm.game_id, "error": error }));
            return false;
        }
    };
    status.replaying.store(true, Ordering::Release);
    log::info!("recorder: instant replay on, {}", session.describe());
    let outcome = session.pump(app, rx, queue);
    let closed = session.window_closed();
    let _ = session.finish();
    drop(session);
    status.replaying.store(false, Ordering::Release);
    match outcome {
        Ok(reason) => {
            if let Some(reason) = reason.filter(|_| queue.is_empty()) {
                log::info!("recorder: instant replay restarts ({reason})");
            }
            !closed
        }
        Err(e) => {
            log::warn!("recorder: instant replay stopped ({e})");
            false
        }
    }
}

// Drains commands sent while a clip started, keeping replay ones for later, and tells if it was cancelled or shut down.
fn pending_while_starting(
    rx: &Receiver<Command>,
    queue: &mut std::collections::VecDeque<Command>,
) -> (bool, bool) {
    use std::sync::mpsc::TryRecvError;
    let mut cancelled = false;
    loop {
        match rx.try_recv() {
            Ok(Command::Toggle { .. }) | Ok(Command::Stop) => cancelled = true,
            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return (cancelled, true),
            Ok(command) => queue.push_back(command),
            Err(TryRecvError::Empty) => return (cancelled, false),
        }
    }
}

// Ends a clip that was toggled again while starting and deletes its files.
fn abandon(app: &App, status: &Arc<RecorderStatus>, mut session: Session, game_id: &str) {
    status.state.store(STATE_STOPPING, Ordering::Release);
    let _ = session.finish();
    let partial = session.partial.clone();
    let thumb = session.thumb.clone();
    drop(session);
    discard(&partial);
    discard(&thumb);
    status.state.store(STATE_IDLE, Ordering::Release);
    log::info!("recorder: cancelled, it was toggled again while starting");
    let _ = app.emit("overlay-record-cancelled", json!({ "gameId": game_id }));
}

// Records one clip until stopped, then saves it under its final name and tells the overlay.
fn record(
    app: &App,
    rx: &Receiver<Command>,
    status: &Arc<RecorderStatus>,
    mut session: Session,
    game_id: &str,
    queue: &mut std::collections::VecDeque<Command>,
) {
    *status.active.lock() = Some(session.path.clone());
    status.state.store(STATE_RECORDING, Ordering::Release);
    status.started_ms.store(crate::backend::now_ms().max(0) as u64, Ordering::Relaxed);
    log::info!("recorder: recording {}", session.describe());
    for warning in &session.warnings {
        log::warn!("recorder: {warning}");
    }
    let _ = app.emit(
        "overlay-record-started",
        json!({
            "path": session.path.to_string_lossy(),
            "audioWarnings": session.warnings,
        }),
    );

    let outcome = session.pump(app, rx, queue);
    status.state.store(STATE_STOPPING, Ordering::Release);
    let finished = session.finish();
    let path = session.path.clone();
    let partial = session.partial.clone();
    let thumb = session.thumb.clone();
    let root = thumb.parent().and_then(Path::parent).map(Path::to_path_buf);
    let stats = session.frame_stats();
    drop(session);

    let saved = match finished {
        Ok(duration) => match crate::backend::system::fs_util::finalize_replace(&partial, &path) {
            Ok(()) => Ok((duration, path)),
            Err(e) => {
                log::warn!("recorder: {e}");
                rescue_clip(&partial, &path, &thumb, game_id)
                    .map(|saved| (duration, saved))
                    .map_err(|e| (e, true))
            }
        },
        Err(e) => {
            discard(&partial);
            discard(&thumb);
            Err((e, false))
        }
    };
    status.state.store(STATE_IDLE, Ordering::Release);
    status.active.lock().take();

    match saved {
        Ok((duration, path)) => {
            let reason = match outcome {
                Ok(reason) => reason,
                Err(e) => {
                    log::warn!("recorder: {e}");
                    Some(format!(
                        "Recording stopped early ({e}). The clip was saved up to that point."
                    ))
                }
            };
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            log::info!(
                "recorder: saved {} ({:.1}s, {:.1} MB, {stats})",
                path.display(),
                duration as f64 / 1000.0,
                size as f64 / 1_000_000.0
            );
            let _ = app.emit(
                "overlay-record-stopped",
                json!({
                    "path": path.to_string_lossy(),
                    "durationMs": duration,
                    "reason": reason,
                    "item": root.and_then(|root| super::capture::capture_entry(&root, &path, Some(duration))),
                }),
            );
            super::capture::keep_clips(app);
        }
        Err((e, kept)) => {
            if kept {
                log::warn!("recorder: the clip was kept under its temporary name ({e})");
                if let Err(write) = &outcome {
                    log::warn!("recorder: {write}");
                }
            } else {
                log::warn!("recorder: the clip was discarded ({e})");
            }
            let error = match outcome {
                Err(write) if !kept => {
                    log::warn!("recorder: {write}");
                    format!("Recording failed ({write}). Nothing was saved.")
                }
                _ => e,
            };
            let _ = app.emit(
                "overlay-record-failed",
                json!({ "gameId": game_id, "error": error }),
            );
        }
    }
}

// Deletes a file, quietly ignoring one that is already gone.
pub(super) fn discard(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::debug!("recorder: could not remove {}: {e}", path.display()),
    }
}

// Tells whether an error text says Windows denied access.
pub(super) fn denied_by_windows(error: &str) -> bool {
    error.contains(&windows::Win32::Foundation::E_ACCESSDENIED.to_string())
}

// ------------ Partial Clip Recovery ------------
// Clips are written to a .partial file first and only renamed once they finish. These
// helpers name those files and rescue or clean up the ones a crash left behind.

// Returns the temporary file name a clip is written to for one encoder attempt.
pub(super) fn partial_path(path: &Path, attempt: usize) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{attempt}.partial"));
    path.with_file_name(name)
}

// Tells whether a file name looks like a clip's temporary partial file.
fn is_partial_name(name: &str) -> bool {
    name.ends_with(".partial") && name.contains(".mp4.")
}

const FINISHED_SUFFIX: &str = ".finished";

// Returns the marker file that says a partial clip finished but could not be renamed.
fn finished_marker(partial: &Path) -> PathBuf {
    let mut name = partial.file_name().unwrap_or_default().to_os_string();
    name.push(FINISHED_SUFFIX);
    partial.with_file_name(name)
}

// Returns the clip name a partial file was meant to get, or nothing when it does not match.
fn intended_name(partial_name: &str) -> Option<&str> {
    let stem = partial_name.strip_suffix(".partial")?;
    let (name, attempt) = stem.rsplit_once('.')?;
    (attempt.parse::<usize>().is_ok() && name.ends_with(".mp4")).then_some(name)
}

// Renames a clip's thumbnail to match the clip's new name, its captures folder read from where the thumbnail sits.
fn move_thumb(thumb: &Path, clip: &Path) {
    let Some(root) = thumb.parent().and_then(Path::parent) else {
        return;
    };
    let target = super::capture::thumb_path(root, clip);
    if target != thumb && thumb.is_file() {
        if let Err(e) = std::fs::rename(thumb, &target) {
            log::debug!("recorder: could not move the thumbnail: {e}");
        }
    }
}

// Saves a finished clip under a fresh name when its own name was taken, else marks it finished.
fn rescue_clip(
    partial: &Path,
    path: &Path,
    thumb: &Path,
    game_id: &str,
) -> Result<PathBuf, String> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let fresh = super::capture::capture_path(directory, game_id, "mp4");
    match crate::backend::system::fs_util::finalize_replace(partial, &fresh) {
        Ok(()) => {
            log::info!("recorder: saved the clip as {} instead", fresh.display());
            move_thumb(thumb, &fresh);
            return Ok(fresh);
        }
        Err(e) => log::warn!("recorder: {e}"),
    }
    if let Err(e) = std::fs::write(finished_marker(partial), b"") {
        log::warn!(
            "recorder: could not mark {} as finished: {e}",
            partial.display()
        );
    }
    Err(format!(
        "The clip was recorded, but Peebify could not give it its final name. It is saved as {}.",
        partial.display()
    ))
}

// Tells whether an MP4 file has its moov box, which means it was finalized.
fn has_moov(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    let mut offset = 0u64;
    for _ in 0..64 {
        if offset.saturating_add(8) > len || file.seek(SeekFrom::Start(offset)).is_err() {
            return false;
        }
        let mut header = [0u8; 8];
        if file.read_exact(&mut header).is_err() {
            return false;
        }
        if &header[4..] == b"moov" {
            return true;
        }
        let size = match u32::from_be_bytes([header[0], header[1], header[2], header[3]]) {
            0 => return false,
            1 => {
                let mut large = [0u8; 8];
                if file.read_exact(&mut large).is_err() {
                    return false;
                }
                u64::from_be_bytes(large)
            }
            size => u64::from(size),
        };
        if size < 8 {
            return false;
        }
        offset = offset.saturating_add(size);
    }
    false
}

// Renames finished partial clips a crash left behind and deletes unfinished ones.
pub(super) fn sweep_partials(directory: &Path, root: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(partial_name) = name.strip_suffix(FINISHED_SUFFIX) {
            if is_partial_name(partial_name) && !directory.join(partial_name).exists() {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        if !is_partial_name(&name) {
            continue;
        }
        let partial = entry.path();
        let marker = finished_marker(&partial);
        if marker.is_file() || has_moov(&partial) {
            let Some(intended) = intended_name(&name) else {
                log::warn!("recorder: kept {name}, a finished clip with an unexpected name");
                continue;
            };
            let target = super::capture::unique_path(directory, intended);
            match std::fs::rename(&partial, &target) {
                Ok(()) => {
                    log::info!("recorder: recovered {name} as {}", target.display());
                    let _ = std::fs::remove_file(&marker);
                    move_thumb(
                        &super::capture::thumb_path(root, &directory.join(intended)),
                        &target,
                    );
                }
                Err(e) => log::warn!(
                    "recorder: kept {name}, a finished clip that could not be renamed: {e}"
                ),
            }
            continue;
        }
        match std::fs::remove_file(&partial) {
            Ok(()) => {
                log::info!("recorder: removed {name}, left by a recording that never finished")
            }
            Err(e) => log::debug!("recorder: could not remove {name}: {e}"),
        }
    }
}

// Tells whether a Windows error means the disk is full.
pub(super) fn is_disk_full(e: &windows::core::Error) -> bool {
    matches!(e.code().0 as u32, 0x8007_0070 | 0x8007_0027)
}

// Converts a clock time into the number of audio frames since the clip's origin.
pub(super) fn frames_since(qpc_100ns: u64, origin: u64) -> u64 {
    qpc_100ns.saturating_sub(origin) * super::recorder_session::SAMPLE_RATE as u64 / 10_000_000
}

// Returns how many audio frames to write by now, kept a little behind live and capped ahead.
pub(super) fn audio_target(elapsed: u64, written: u64, flush: bool, cap: Option<u64>) -> u64 {
    let rate = super::recorder_session::SAMPLE_RATE as u64;
    let wanted = if flush {
        elapsed
    } else {
        elapsed.saturating_sub(rate / 4)
    };
    let wanted = cap.map_or(wanted, |cap| wanted.min(cap));
    wanted.min(written + rate * AUDIO_LEAD_SECONDS)
}

// Returns the rectangle that fits the source into the output with black bars, keeping its shape.
fn letterbox(source: (u32, u32), output: (u32, u32)) -> RECT {
    let (sw, sh) = (source.0.max(1) as u64, source.1.max(1) as u64);
    let (ow, oh) = (output.0 as u64, output.1 as u64);
    let (mut width, mut height) = if sw * oh > ow * sh {
        (ow, (ow * sh / sw).min(oh))
    } else {
        ((oh * sw / sh).min(ow), oh)
    };
    if ow - width <= 2 {
        width = ow;
    }
    if oh - height <= 2 {
        height = oh;
    }
    let left = (ow - width) / 2;
    let top = (oh - height) / 2;
    RECT {
        left: left as i32,
        top: top as i32,
        right: (left + width) as i32,
        bottom: (top + height) as i32,
    }
}

// Reads the performance counter in 100 nanosecond units, the clock the capture frames use.
pub(super) fn now_qpc_100ns() -> u64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let mut frequency = 0i64;
    let mut counter = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut frequency);
        let _ = QueryPerformanceCounter(&mut counter);
    }
    if frequency <= 0 {
        return 0;
    }
    (counter as i128 * 10_000_000 / frequency as i128) as u64
}

pub(super) struct Discard(pub(super) Option<PathBuf>);

impl Drop for Discard {
    // Deletes the pending file unless it was cleared first.
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            discard(&path);
        }
    }
}

type Converter = (
    ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessor,
    Vec<ID3D11VideoProcessorOutputView>,
);

// Returns the part of the captured window that is the game's client area.
pub(super) fn crop_region(hwnd: i64, source: (u32, u32)) -> Region {
    let wanted = super::capture::client_region(HWND(hwnd as *mut core::ffi::c_void));
    super::capture::visible_region(wanted, source.0, source.1)
}

// Works out the game area to crop and the output size for a wanted height.
pub(super) fn plan_frame(
    source: (u32, u32),
    client: Option<Region>,
    wanted_height: u32,
) -> (Region, (u32, u32)) {
    let region = super::capture::visible_region(client, source.0, source.1);
    (region, target_size((region.width, region.height), wanted_height))
}

// Builds the GPU converter that crops and scales BGRA frames into the NV12 ring textures.
pub(super) unsafe fn build_converter(
    device: &ID3D11Device,
    video: &ID3D11VideoContext1,
    source: (u32, u32),
    region: Region,
    output: (u32, u32),
    nv12: &[ID3D11Texture2D],
) -> Result<Converter, String> {
    let vdev: ID3D11VideoDevice = device
        .cast()
        .map_err(|e| format!("this GPU cannot be used for recording: {e}"))?;
    let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputWidth: source.0,
        InputHeight: source.1,
        OutputWidth: output.0,
        OutputHeight: output.1,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        ..Default::default()
    };
    let enumerator = vdev
        .CreateVideoProcessorEnumerator(&content)
        .map_err(|e| format!("could not set up the video converter: {e}"))?;
    let processor = vdev
        .CreateVideoProcessor(&enumerator, 0)
        .map_err(|e| format!("could not set up the video converter: {e}"))?;

    video.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
    video.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
    video.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
    let black = D3D11_VIDEO_COLOR {
        Anonymous: D3D11_VIDEO_COLOR_0 {
            RGBA: D3D11_VIDEO_COLOR_RGBA {
                R: 0.0,
                G: 0.0,
                B: 0.0,
                A: 1.0,
            },
        },
    };
    video.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
    let src_rect = RECT {
        left: region.x as i32,
        top: region.y as i32,
        right: (region.x + region.width) as i32,
        bottom: (region.y + region.height) as i32,
    };
    let dst_rect = letterbox((region.width, region.height), output);
    video.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
    video.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));

    let mut views = Vec::with_capacity(nv12.len());
    for texture in nv12 {
        let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view: Option<ID3D11VideoProcessorOutputView> = None;
        vdev.CreateVideoProcessorOutputView(texture, &enumerator, &view_desc, Some(&mut view))
            .map_err(|e| format!("could not allocate a video frame: {e}"))?;
        views.push(view.ok_or("Direct3D returned no output view")?);
    }
    Ok((enumerator, processor, views))
}

// ------------ Clip Encoding ------------
// The target bitrate for a quality, resolution and frame rate and the encoder set up for it, and the frame the
// gallery shows for a saved clip.

// ------------ Bitrate And Encoder Setup ------------
// Turns the quality setting, resolution and fps into a target bitrate, and configures
// the encoder for it. The overlay reuses the same numbers for its clip size estimate.

// Returns the bits per pixel for a quality setting, balanced when unknown.
fn bits_per_pixel(quality: &str) -> f64 {
    match quality {
        "efficient" => 0.045,
        "high" => 0.140,
        _ => 0.085,
    }
}

const MODERN_CODEC_FACTOR: f64 = 0.62;
const MIN_BITRATE: u64 = 4_000_000;
const MAX_BITRATE: u64 = 60_000_000;
pub(super) const AUDIO_BYTES_PER_SECOND: u32 = 16_000;

// Returns the target bitrate for the size, fps, codec and quality, kept within limits.
pub(super) fn target_bitrate(width: u32, height: u32, fps: u32, codec: &str, quality: &str) -> u32 {
    let modern = matches!(codec, "hevc" | "av1");
    let per_pixel = bits_per_pixel(quality) * if modern { MODERN_CODEC_FACTOR } else { 1.0 };
    let raw = width as f64 * height as f64 * fps.max(1) as f64 * per_pixel;
    (raw as u64).clamp(MIN_BITRATE, MAX_BITRATE) as u32
}

// Returns the peak bitrate allowed for a target bitrate.
pub(super) fn peak_bitrate(bitrate: u32) -> u32 {
    bitrate.saturating_mul(2).min(80_000_000)
}

// Returns the keyframe interval, two seconds of frames.
fn gop_size(fps: u32) -> u32 {
    fps.max(1) * 2
}

// Returns the bitrate numbers the overlay uses for its clip size estimate.
pub(in crate::backend::overlay) fn bitrate_model() -> serde_json::Value {
    serde_json::json!({
        "bitsPerPixel": {
            "efficient": bits_per_pixel("efficient"),
            "balanced": bits_per_pixel("balanced"),
            "high": bits_per_pixel("high"),
        },
        "modernCodecFactor": MODERN_CODEC_FACTOR,
        "minBps": MIN_BITRATE,
        "maxBps": MAX_BITRATE,
        "audioBps": AUDIO_BYTES_PER_SECOND * 8,
    })
}

// Wraps a number in a VARIANT for the encoder's settings.
fn variant_u32(value: u32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut variant.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    variant
}

// Builds the peak constrained rate control settings for the writer, or nothing on failure.
pub(super) fn encoding_params(bitrate: u32, fps: u32) -> Option<IMFAttributes> {
    let attrs = create_attributes(4).ok()?;
    unsafe {
        attrs
            .SetUINT32(
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
            )
            .ok()?;
        attrs
            .SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, bitrate)
            .ok()?;
        attrs
            .SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, peak_bitrate(bitrate))
            .ok()?;
        attrs
            .SetUINT32(&CODECAPI_AVEncMPVGOPSize, gop_size(fps))
            .ok()?;
    }
    Some(attrs)
}

// Applies rate control, bitrate and keyframe settings to the encoder and names the mode it took.
pub(super) fn configure_encoder(
    writer: &IMFSinkWriter,
    stream: u32,
    bitrate: u32,
    fps: u32,
    tuned: bool,
) -> &'static str {
    let preset_mode = if tuned {
        "peak constrained VBR"
    } else {
        "the encoder's default rate control"
    };
    unsafe {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        if writer
            .GetServiceForStream(
                stream,
                &windows::core::GUID::zeroed(),
                &ICodecAPI::IID,
                &mut raw,
            )
            .is_err()
            || raw.is_null()
        {
            return preset_mode;
        }
        let api = ICodecAPI::from_raw(raw);

        let set = |name: &str, guid: &windows::core::GUID, value: u32| {
            let variant = variant_u32(value);
            match api.SetValue(guid, &variant) {
                Ok(()) => true,
                Err(e) => {
                    log::debug!("recorder: the encoder refused {name} ({e})");
                    false
                }
            }
        };

        let mode = if set(
            "peak constrained VBR",
            &CODECAPI_AVEncCommonRateControlMode,
            eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
        ) {
            "peak constrained VBR"
        } else if !tuned
            && set(
                "unconstrained VBR",
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32,
            )
        {
            "unconstrained VBR"
        } else {
            preset_mode
        };

        set("mean bitrate", &CODECAPI_AVEncCommonMeanBitRate, bitrate);
        set(
            "peak bitrate",
            &CODECAPI_AVEncCommonMaxBitRate,
            peak_bitrate(bitrate),
        );
        set("GOP size", &CODECAPI_AVEncMPVGOPSize, gop_size(fps));
        mode
    }
}

// Tags a media type as BT.709 studio range video.
pub(super) unsafe fn tag_bt709(media: &IMFMediaType) {
    media
        .SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)
        .ok();
    media
        .SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
        .ok();
    media
        .SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)
        .ok();
    media
        .SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
        .ok();
}

// Returns the Media Foundation format for a codec name, H.264 when unknown.
pub(super) fn subtype_for(codec: &str) -> windows::core::GUID {
    match codec {
        "hevc" => MFVideoFormat_HEVC,
        "av1" => MFVideoFormat_AV1,
        _ => MFVideoFormat_H264,
    }
}

// Packs two numbers into one 64-bit value as Media Foundation expects.
pub(super) fn pack(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

// Returns the even output size for a wanted height, never larger than the source.
pub(super) fn target_size(source: (u32, u32), wanted_height: u32) -> (u32, u32) {
    let height = if wanted_height == 0 || wanted_height >= source.1 {
        source.1
    } else {
        wanted_height
    };
    let width = (height as u64 * source.0 as u64 / source.1.max(1) as u64) as u32;
    (width & !1, height & !1)
}

// ------------ Remuxing ------------
// Copies already-encoded video and audio into a new MP4 without decoding it: the instant replay's in-memory
// segments become a clip, and a saved clip is cut down to a shorter copy.

pub(super) struct Segment {
    pub(super) stream: IStream,
    pub(super) first: i64,
    pub(super) last: i64,
    pub(super) bytes: u64,
}

pub(super) struct SendBox<T>(pub(super) T);

unsafe impl<T> Send for SendBox<T> {}

impl<T> SendBox<T> {
    // Returns the boxed value, so a thread takes the whole box rather than its field.
    pub(super) fn into_inner(self) -> T {
        self.0
    }
}

// Returns how many bytes a finished in-memory segment holds.
pub(super) unsafe fn stream_len(stream: &IStream) -> Result<u64, String> {
    let mut len = 0u64;
    stream.Seek(0, STREAM_SEEK_END, Some(&mut len)).map_err(|e| e.to_string())?;
    stream.Seek(0, STREAM_SEEK_SET, None).map_err(|e| e.to_string())?;
    Ok(len)
}

// Opens a source reader over an in-memory MP4 segment.
unsafe fn memory_reader(stream: &IStream) -> Result<IMFSourceReader, String> {
    stream.Seek(0, STREAM_SEEK_SET, None).map_err(|e| e.to_string())?;
    let bytes = create_byte_stream(stream)?;
    if let Ok(described) = bytes.cast::<IMFAttributes>() {
        let _ = described.SetString(&MF_BYTESTREAM_CONTENT_TYPE, windows::core::w!("video/mp4"));
    }
    let attrs = create_attributes(1)?;
    create_stream_reader(&bytes, &attrs).map_err(|e| format!("could not read the replay: {e}"))
}

// Creates an MP4 writer for a file that takes samples as they are, without an encoder.
unsafe fn passthrough_writer(path: &Path) -> Result<IMFSinkWriter, String> {
    let attrs = create_attributes(1)?;
    attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).map_err(|e| e.to_string())?;
    create_sink_writer(&crate::backend::system::process::wide_path(path), &attrs)
        .map_err(|e| format!("could not create the clip: {e}"))
}

// Adds a stream to the writer that copies samples of the reader's stream unchanged.
unsafe fn copy_stream(reader: &IMFSourceReader, index: u32, writer: &IMFSinkWriter) -> Result<u32, String> {
    let native = reader.GetNativeMediaType(index, 0).map_err(|e| e.to_string())?;
    let stream = writer.AddStream(&native).map_err(|e| format!("could not copy the stream: {e}"))?;
    writer.SetInputMediaType(stream, &native, None).map_err(|e| format!("could not copy the stream: {e}"))?;
    Ok(stream)
}

// Reads the next sample of a reader: its stream, whether that stream ended, its time and the sample.
unsafe fn next_sample(reader: &IMFSourceReader, index: u32) -> Result<(u32, bool, i64, Option<IMFSample>), String> {
    let (mut actual, mut flags, mut stamp, mut sample) = (0u32, 0u32, 0i64, None);
    reader
        .ReadSample(index, 0, Some(&mut actual), Some(&mut flags), Some(&mut stamp), Some(&mut sample))
        .map_err(|e| format!("could not read the video: {e}"))?;
    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
        return Err("could not read the video".to_string());
    }
    Ok((actual, flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0, stamp, sample))
}

// Writes mixed stereo PCM to an encoding audio stream in one second chunks from the clip's start.
unsafe fn write_pcm(writer: &IMFSinkWriter, stream: u32, pcm: &[i16]) -> Result<(), String> {
    let rate = super::recorder_session::SAMPLE_RATE as u64;
    let channels = super::recorder_session::CHANNELS as usize;
    let mut written = 0u64;
    for part in pcm.chunks(AUDIO_CHUNK_FRAMES * channels) {
        let frames = (part.len() / channels) as u64;
        let (time, duration) = (written * 10_000_000 / rate, frames * 10_000_000 / rate);
        super::recorder_session::write_pcm_sample(writer, stream, part, time, duration)?;
        written += frames;
    }
    Ok(())
}

// Joins the replay's segments into a clip with the audio of the same span, returning its length in milliseconds.
pub(super) unsafe fn join_segments(segments: &[&Segment], fps: u32, audio: &[i16], path: &Path) -> Result<u64, String> {
    let first = segments.first().ok_or("the replay holds nothing yet")?;
    let ticks = 10_000_000i64 / fps.max(1) as i64;
    let writer = passthrough_writer(path)?;
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let stream = copy_stream(&memory_reader(&first.stream)?, video, &writer)?;
    let sound = match audio.is_empty() {
        true => None,
        false => Some(super::recorder_session::Session::add_audio(&writer)?),
    };
    writer.BeginWriting().map_err(|e| format!("could not start writing the clip: {e}"))?;
    for segment in segments {
        let reader = memory_reader(&segment.stream)?;
        let offset = (segment.first - first.first) * ticks;
        loop {
            let (_, ended, stamp, sample) = next_sample(&reader, video)?;
            let Some(sample) = sample else {
                if ended {
                    break;
                }
                continue;
            };
            sample.SetSampleTime(stamp + offset).map_err(|e| e.to_string())?;
            writer.WriteSample(stream, &sample).map_err(|e| format!("could not write the clip: {e}"))?;
            if ended {
                break;
            }
        }
    }
    if let Some(stream) = sound {
        write_pcm(&writer, stream, audio)?;
    }
    writer.Finalize().map_err(|e| format!("could not finish the clip: {e}"))?;
    let last = segments.last().map_or(first.last, |s| s.last);
    Ok(((last - first.first).max(0) as u64) * 1000 / fps.max(1) as u64)
}

// Copies the part of a saved clip between two times into a new file beside it, returning the new file's path.
pub(super) fn trim_clip(clip: &Path, start_ms: u64, end_ms: u64) -> Result<PathBuf, String> {
    if end_ms <= start_ms {
        return Err("The end of the cut must come after its start.".to_string());
    }
    let directory = clip.parent().ok_or("The clip has no folder.")?;
    let stem = clip.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let target = super::capture::unique_path(directory, &format!("{stem} (trimmed).mp4"));
    let partial = partial_path(&target, 0);
    let made = unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let made = start_up().and_then(|()| {
            let made = cut(clip, &partial, start_ms as i64 * 10_000, end_ms as i64 * 10_000);
            shut_down();
            made
        });
        if com {
            CoUninitialize();
        }
        made
    };
    match made.and_then(|()| crate::backend::system::fs_util::finalize_replace(&partial, &target)) {
        Ok(()) => Ok(target),
        Err(e) => {
            discard(&partial);
            Err(format!("The clip could not be cut. {e}"))
        }
    }
}

// Copies every stream of a clip from the keyframe at or before the start up to the end into a new file.
unsafe fn cut(clip: &Path, out: &Path, start: i64, end: i64) -> Result<(), String> {
    let attrs = create_attributes(1)?;
    let reader = create_source_reader(&crate::backend::system::process::wide_path(clip), &attrs)
        .map_err(|e| format!("could not open the clip: {e}"))?;
    let writer = passthrough_writer(out)?;
    let mut streams = Vec::new();
    let mut video = None;
    for index in 0..8u32 {
        let Ok(native) = reader.GetNativeMediaType(index, 0) else {
            break;
        };
        if video.is_none() && native.GetGUID(&MF_MT_MAJOR_TYPE).is_ok_and(|major| major == MFMediaType_Video) {
            video = Some(index);
        }
        let _ = reader.SetStreamSelection(index, true);
        streams.push(copy_stream(&reader, index, &writer)?);
    }
    let video = video.ok_or("the clip has no video")?;
    let position = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(start.max(0));
    reader.SetCurrentPosition(&GUID::zeroed(), &position).map_err(|e| format!("could not seek in the clip: {e}"))?;
    writer.BeginWriting().map_err(|e| format!("could not start writing the clip: {e}"))?;

    let any = MF_SOURCE_READER_ANY_STREAM.0 as u32;
    let mut base = None;
    let mut waiting = Vec::new();
    let mut done = vec![false; streams.len()];
    while !done.iter().all(|d| *d) {
        let (index, ended, stamp, sample) = next_sample(&reader, any)?;
        let Some(finished) = done.get_mut(index as usize) else { continue };
        if ended {
            *finished = true;
        }
        let Some(sample) = sample else { continue };
        if stamp >= end {
            *finished = true;
            continue;
        }
        let Some(base) = base else {
            if index != video {
                waiting.push((index, stamp, sample));
                continue;
            }
            base = Some(stamp);
            let held = std::mem::take(&mut waiting).into_iter().filter(|(_, at, _)| *at >= stamp);
            for (index, at, sample) in std::iter::once((index, stamp, sample)).chain(held) {
                sample.SetSampleTime(at - stamp).map_err(|e| e.to_string())?;
                writer
                    .WriteSample(streams[index as usize], &sample)
                    .map_err(|e| format!("could not write the clip: {e}"))?;
            }
            continue;
        };
        if stamp < base {
            continue;
        }
        sample.SetSampleTime(stamp - base).map_err(|e| e.to_string())?;
        writer.WriteSample(streams[index as usize], &sample).map_err(|e| format!("could not write the clip: {e}"))?;
    }
    if base.is_none() {
        return Err("nothing lies between the two times".to_string());
    }
    writer.Finalize().map_err(|e| format!("could not finish the clip: {e}"))
}

// ------------ Clip Frames ------------
// Decodes the frame half a second into a saved clip, the frame the gallery shows for it, through Media Foundation's
// source reader, so a clip that has no thumbnail can get one.
const CLIP_FRAME_AT_100NS: i64 = 5_000_000;
const CLIP_FRAME_READS: usize = 240;

// Returns a frame from a saved clip for its thumbnail, starting and stopping Media Foundation around it.
pub(in crate::backend::overlay) fn clip_frame(clip: &Path) -> Result<super::capture::Frame, String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let frame = start_up().and_then(|()| {
            let frame = read_clip_frame(clip);
            shut_down();
            frame
        });
        if com {
            CoUninitialize();
        }
        frame
    }
}

// Decodes the clip's video and keeps the frame at the thumbnail time, or the last one before the end.
unsafe fn read_clip_frame(clip: &Path) -> Result<super::capture::Frame, String> {
    let attrs = create_attributes(1)?;
    attrs
        .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
        .map_err(|e| e.to_string())?;
    let reader = create_source_reader(&crate::backend::system::process::wide_path(clip), &attrs)
        .map_err(|e| format!("could not open the clip: {e}"))?;
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(video, true)
        .map_err(|e| format!("the clip has no video: {e}"))?;
    let shown = reader
        .GetNativeMediaType(video, 0)
        .and_then(|native| native.GetUINT64(&MF_MT_FRAME_SIZE))
        .ok();
    let wanted = create_media_type()?;
    wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
    wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok();
    reader
        .SetCurrentMediaType(video, None, &wanted)
        .map_err(|e| format!("could not decode the clip: {e}"))?;

    let unpack = |packed: u64| ((packed >> 32) as u32, packed as u32);
    let mut kept = None;
    for _ in 0..CLIP_FRAME_READS {
        let (mut flags, mut stamp, mut sample) = (0u32, 0i64, None);
        reader
            .ReadSample(video, 0, None, Some(&mut flags), Some(&mut stamp), Some(&mut sample))
            .map_err(|e| format!("could not decode the clip: {e}"))?;
        if let Some(sample) = sample {
            let current = reader
                .GetCurrentMediaType(video)
                .map_err(|e| format!("could not decode the clip: {e}"))?;
            let size = current
                .GetUINT64(&MF_MT_FRAME_SIZE)
                .map_err(|e| format!("could not decode the clip: {e}"))?;
            let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok().map(|s| s as i32);
            kept = Some((sample, unpack(size), stride));
            if stamp >= CLIP_FRAME_AT_100NS {
                break;
            }
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
            break;
        }
    }
    let (sample, size, stride) = kept.ok_or("the clip has no frames")?;
    let shown = shown.map_or(size, unpack);
    copy_frame(&sample, size, (shown.0.min(size.0), shown.1.min(size.1)), stride)
}

// Copies a decoded sample into a frame of the shown size, whichever way its buffer is laid out.
unsafe fn copy_frame(
    sample: &IMFSample,
    size: (u32, u32),
    (width, height): (u32, u32),
    stride: Option<i32>,
) -> Result<super::capture::Frame, String> {
    let buffer = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| format!("could not read the frame: {e}"))?;
    let bgra = if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
        let (mut top, mut pitch) = (std::ptr::null_mut(), 0i32);
        let (mut start, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        two_d
            .Lock2DSize(MF2DBuffer_LockFlags_Read, &mut top, &mut pitch, &mut start, &mut len)
            .map_err(|e| format!("could not read the frame: {e}"))?;
        let rows = (top as usize)
            .checked_sub(start as usize)
            .filter(|_| !start.is_null())
            .and_then(|first| {
                frame_rows(std::slice::from_raw_parts(start, len as usize), first, pitch as isize, width, height)
            });
        let _ = two_d.Unlock2D();
        rows
    } else {
        let (mut data, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        buffer
            .Lock(&mut data, None, Some(&mut len))
            .map_err(|e| format!("could not read the frame: {e}"))?;
        let pitch = stride.map_or_else(|| isize::try_from(u64::from(size.0) * 4).ok(), |s| Some(s as isize));
        let first = pitch.and_then(|pitch| match pitch < 0 {
            true => (size.1 as usize).saturating_sub(1).checked_mul(pitch.unsigned_abs()),
            false => Some(0),
        });
        let rows = pitch.zip(first).filter(|_| !data.is_null()).and_then(|(pitch, first)| {
            frame_rows(std::slice::from_raw_parts(data, len as usize), first, pitch, width, height)
        });
        let _ = buffer.Unlock();
        rows
    };
    let bgra = bgra.ok_or("the decoded frame did not fit its buffer")?;
    Ok(super::capture::Frame { width, height, bgra })
}

pub(super) const CLIP_FRAME_MAX_PIXELS: u64 = 7680 * 4320;

// Copies a frame's rows out of a buffer, or nothing when they do not fit inside it.
pub(super) fn frame_rows(bytes: &[u8], first_row: usize, pitch: isize, width: u32, height: u32) -> Option<Vec<u8>> {
    let pixels = width as u64 * height as u64;
    let row = (width as usize).checked_mul(4)?;
    if pixels == 0 || pixels > CLIP_FRAME_MAX_PIXELS || pitch.unsigned_abs() < row {
        return None;
    }
    let first = first_row as i128;
    let last = first + (height as i128 - 1) * pitch as i128;
    if first.min(last) < 0 || first.max(last) + row as i128 > bytes.len() as i128 {
        return None;
    }
    let mut rows = Vec::with_capacity(row * height as usize);
    for y in 0..height as i128 {
        let start = (first + y * pitch as i128) as usize;
        rows.extend_from_slice(bytes.get(start..start + row)?);
    }
    Some(rows)
}

// ------------ Media Foundation Loader ------------
// Loads Media Foundation by hand so the launcher still starts on Windows setups that
// do not have it. Recording just reports itself as unavailable there.

type StartupFn = unsafe extern "system" fn(u32, u32) -> HRESULT;
type ShutdownFn = unsafe extern "system" fn() -> HRESULT;
type CreateAttributesFn =
    unsafe extern "system" fn(*mut *mut core::ffi::c_void, u32) -> HRESULT;
type CreateMediaTypeFn = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateSampleFn = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateMemoryBufferFn =
    unsafe extern "system" fn(u32, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateDxgiManagerFn =
    unsafe extern "system" fn(*mut u32, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateDxgiSurfaceBufferFn = unsafe extern "system" fn(
    *const GUID,
    *mut core::ffi::c_void,
    u32,
    i32,
    *mut *mut core::ffi::c_void,
) -> HRESULT;
type CreateSinkWriterFn = unsafe extern "system" fn(
    PCWSTR,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> HRESULT;
type CreateSourceReaderFn = unsafe extern "system" fn(
    PCWSTR,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> HRESULT;
type CreateByteStreamFn = unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateStreamReaderFn =
    unsafe extern "system" fn(*mut core::ffi::c_void, *mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;

struct Api {
    startup: StartupFn,
    shutdown: ShutdownFn,
    create_attributes: CreateAttributesFn,
    create_media_type: CreateMediaTypeFn,
    create_sample: CreateSampleFn,
    create_memory_buffer: CreateMemoryBufferFn,
    create_dxgi_manager: CreateDxgiManagerFn,
    create_dxgi_surface_buffer: CreateDxgiSurfaceBufferFn,
    create_sink_writer: CreateSinkWriterFn,
    create_source_reader: CreateSourceReaderFn,
    create_byte_stream: CreateByteStreamFn,
    create_stream_reader: CreateStreamReaderFn,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

macro_rules! sym {
    ($module:expr, $name:literal, $ty:ty) => {
        std::mem::transmute::<*const core::ffi::c_void, $ty>(proc($module, $name)?)
    };
}

// Loads the Media Foundation libraries once, giving nothing when they are missing.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let plat = load("mfplat.dll")?;
        let rw = load("mfreadwrite.dll")?;
        Some(Api {
            startup: sym!(plat, b"MFStartup\0", StartupFn),
            shutdown: sym!(plat, b"MFShutdown\0", ShutdownFn),
            create_attributes: sym!(plat, b"MFCreateAttributes\0", CreateAttributesFn),
            create_media_type: sym!(plat, b"MFCreateMediaType\0", CreateMediaTypeFn),
            create_sample: sym!(plat, b"MFCreateSample\0", CreateSampleFn),
            create_memory_buffer: sym!(plat, b"MFCreateMemoryBuffer\0", CreateMemoryBufferFn),
            create_dxgi_manager: sym!(
                plat,
                b"MFCreateDXGIDeviceManager\0",
                CreateDxgiManagerFn
            ),
            create_dxgi_surface_buffer: sym!(
                plat,
                b"MFCreateDXGISurfaceBuffer\0",
                CreateDxgiSurfaceBufferFn
            ),
            create_sink_writer: sym!(rw, b"MFCreateSinkWriterFromURL\0", CreateSinkWriterFn),
            create_source_reader: sym!(
                rw,
                b"MFCreateSourceReaderFromURL\0",
                CreateSourceReaderFn
            ),
            create_byte_stream: sym!(plat, b"MFCreateMFByteStreamOnStream\0", CreateByteStreamFn),
            create_stream_reader: sym!(rw, b"MFCreateSourceReaderFromByteStream\0", CreateStreamReaderFn),
        })
    })
    .as_ref()
}

// Loads a system library by name, or nothing when it is absent.
unsafe fn load(name: &str) -> Option<WHMODULE> {
    let wide = peebify_helpers::common::wide(name);
    LoadLibraryW(PCWSTR(wide.as_ptr()))
        .ok()
        .filter(|m| !m.is_invalid())
}

// Looks up a function in a loaded library, or nothing when it is absent.
unsafe fn proc(module: WHMODULE, name: &[u8]) -> Option<*const core::ffi::c_void> {
    GetProcAddress(module, windows::core::PCSTR(name.as_ptr())).map(|p| p as *const _)
}

// Tells whether Media Foundation could be loaded.
pub fn ready() -> bool {
    api().is_some()
}

// Returns the message shown when Media Foundation is missing.
fn missing() -> String {
    "Recording is not available on this machine because Windows Media Foundation is missing."
        .to_string()
}

// Starts Media Foundation, failing with a clear message when it is missing.
pub unsafe fn start_up() -> Result<(), String> {
    const MF_VERSION: u32 = 0x0002_0070;
    const MFSTARTUP_NOSOCKET: u32 = 1;
    let api = api().ok_or_else(missing)?;
    (api.startup)(MF_VERSION, MFSTARTUP_NOSOCKET)
        .ok()
        .map_err(|e| format!("{e}"))
}

// Shuts Media Foundation down, doing nothing when it was never loaded.
pub unsafe fn shut_down() {
    if let Some(api) = api() {
        let _ = (api.shutdown)();
    }
}

// Calls a Media Foundation creator and wraps the object it returns.
unsafe fn out<T: windows::core::Interface>(
    call: impl FnOnce(&Api, *mut *mut core::ffi::c_void) -> HRESULT,
) -> Result<T, String> {
    let api = api().ok_or_else(missing)?;
    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
    call(api, &mut raw).ok().map_err(|e| e.to_string())?;
    if raw.is_null() {
        return Err("Media Foundation returned nothing".to_string());
    }
    Ok(T::from_raw(raw))
}

// Creates an attribute store with room for the given count.
pub fn create_attributes(
    count: u32,
) -> Result<windows::Win32::Media::MediaFoundation::IMFAttributes, String> {
    unsafe { out(|api, p| (api.create_attributes)(p, count)) }
}

// Creates an empty media type.
pub fn create_media_type() -> Result<IMFMediaType, String> {
    unsafe { out(|api, p| (api.create_media_type)(p)) }
}

// Creates an empty media sample.
pub fn create_sample() -> Result<IMFSample, String> {
    unsafe { out(|api, p| (api.create_sample)(p)) }
}

// Creates a memory buffer of the given length.
pub fn create_memory_buffer(len: u32) -> Result<IMFMediaBuffer, String> {
    unsafe { out(|api, p| (api.create_memory_buffer)(len, p)) }
}

// Creates the device manager that shares the GPU with the encoder.
pub fn create_dxgi_device_manager(
    token: &mut u32,
    manager: &mut Option<IMFDXGIDeviceManager>,
) -> Result<(), String> {
    *manager = Some(unsafe { out(|api, p| (api.create_dxgi_manager)(token, p))? });
    Ok(())
}

// Wraps a GPU texture in a media buffer for the encoder.
pub fn create_dxgi_surface_buffer(
    iid: &GUID,
    surface: &ID3D11Texture2D,
    subresource: u32,
) -> Result<IMFMediaBuffer, String> {
    let raw = surface.as_raw();
    unsafe { out(|api, p| (api.create_dxgi_surface_buffer)(iid, raw, subresource, 0, p)) }
}

// Creates a sink writer that writes to the given file.
pub fn create_sink_writer(
    path: &[u16],
    attrs: &windows::Win32::Media::MediaFoundation::IMFAttributes,
) -> Result<IMFSinkWriter, String> {
    let attrs_raw = attrs.as_raw();
    unsafe {
        out(|api, p| {
            (api.create_sink_writer)(PCWSTR(path.as_ptr()), std::ptr::null_mut(), attrs_raw, p)
        })
    }
}

// Creates a source reader that reads the given file.
pub fn create_source_reader(path: &[u16], attrs: &IMFAttributes) -> Result<IMFSourceReader, String> {
    let attrs_raw = attrs.as_raw();
    unsafe { out(|api, p| (api.create_source_reader)(PCWSTR(path.as_ptr()), attrs_raw, p)) }
}

// Wraps a COM stream in a Media Foundation byte stream.
pub fn create_byte_stream(stream: &IStream) -> Result<IMFByteStream, String> {
    let raw = stream.as_raw();
    unsafe { out(|api, p| (api.create_byte_stream)(raw, p)) }
}

// Creates a sink writer that writes into a byte stream, its container named by the attributes.
pub fn create_stream_sink_writer(bytes: &IMFByteStream, attrs: &IMFAttributes) -> Result<IMFSinkWriter, String> {
    let (bytes_raw, attrs_raw) = (bytes.as_raw(), attrs.as_raw());
    unsafe { out(|api, p| (api.create_sink_writer)(PCWSTR::null(), bytes_raw, attrs_raw, p)) }
}

// Creates a source reader that reads from a byte stream.
pub fn create_stream_reader(bytes: &IMFByteStream, attrs: &IMFAttributes) -> Result<IMFSourceReader, String> {
    let (bytes_raw, attrs_raw) = (bytes.as_raw(), attrs.as_raw());
    unsafe { out(|api, p| (api.create_stream_reader)(bytes_raw, attrs_raw, p)) }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::{frame_rows, target_bitrate, CLIP_FRAME_MAX_PIXELS, *};

    // ------------ Clip Recorder Tests ------------
    // Covers the bitrate maths, letterboxing, toggle handling and the partial clip recovery.

    fn numbered(len: usize) -> Vec<u8> {
        (0..len).map(|i| i as u8).collect()
    }

    #[test]
    fn frame_rows_copy_odd_widths_and_leave_out_the_padding_past_each_row() {
        let tight = numbered(5 * 4 * 3);
        assert_eq!(frame_rows(&tight, 0, 20, 5, 3), Some(tight.clone()));
        let padded = numbered(3 * 16);
        let rows = frame_rows(&padded, 0, 16, 3, 3).unwrap();
        assert_eq!(rows, [&padded[0..12], &padded[16..28], &padded[32..44]].concat());
    }

    #[test]
    fn a_bottom_up_frame_comes_out_the_right_way_up() {
        let bytes = numbered(3 * 16);
        let rows = frame_rows(&bytes, 32, -16, 3, 3).unwrap();
        assert_eq!(rows, [&bytes[32..44], &bytes[16..28], &bytes[0..12]].concat());
    }

    #[test]
    fn a_buffer_one_row_short_is_refused() {
        let short = numbered(2 * 16 + 11);
        assert_eq!(frame_rows(&short, 0, 16, 3, 3), None);
        assert_eq!(frame_rows(&short, 48, -16, 3, 3), None);
        assert_eq!(frame_rows(&numbered(3 * 16), 16, -16, 3, 3), None);
        assert_eq!(frame_rows(&numbered(3 * 16), 0, 8, 3, 3), None);
    }

    #[test]
    fn an_empty_or_oversized_frame_is_refused() {
        let bytes = numbered(64);
        assert_eq!(frame_rows(&bytes, 0, 16, 0, 3), None);
        assert_eq!(frame_rows(&bytes, 0, 16, 3, 0), None);
        let over = CLIP_FRAME_MAX_PIXELS as usize + 1;
        let tall = vec![0u8; over * 4];
        assert_eq!(frame_rows(&tall, 0, 4, 1, over as u32), None, "a buffer that fits is still refused past the pixel cap");
    }

    #[test]
    fn bitrate_model_matches_target_bitrate() {
        let model = bitrate_model();
        let bpp = model["bitsPerPixel"]["balanced"].as_f64().unwrap();
        let factor = model["modernCodecFactor"].as_f64().unwrap();
        let expected = (2560.0 * 1440.0 * 60.0 * bpp) as u32;
        assert_eq!(target_bitrate(2560, 1440, 60, "h264", "balanced"), expected);
        let modern = (2560.0 * 1440.0 * 60.0 * bpp * factor) as u32;
        assert_eq!(target_bitrate(2560, 1440, 60, "hevc", "balanced"), modern);
        assert_eq!(
            target_bitrate(640, 360, 30, "h264", "efficient") as u64,
            model["minBps"].as_u64().unwrap()
        );
        assert_eq!(
            target_bitrate(7680, 4320, 120, "h264", "high") as u64,
            model["maxBps"].as_u64().unwrap()
        );
        assert_eq!(model["audioBps"].as_u64(), Some(128_000));
    }

    #[test]
    fn letterbox_fills_matching_aspect_and_bars_the_rest() {
        let rect = |r: RECT| (r.left, r.top, r.right, r.bottom);
        assert_eq!(rect(letterbox((2560, 1440), (1920, 1080))), (0, 0, 1920, 1080));
        assert_eq!(rect(letterbox((1001, 601), (1000, 600))), (0, 0, 1000, 600));
        assert_eq!(rect(letterbox((1080, 1080), (1920, 1080))), (420, 0, 1500, 1080));
        assert_eq!(rect(letterbox((3840, 1080), (1920, 1080))), (0, 270, 1920, 810));
    }

    #[test]
    fn clips_crop_to_the_game_area_before_scaling() {
        let region = |x, y, width, height| Region {
            x,
            y,
            width,
            height,
        };
        let windowed = Some(region(8, 31, 1280, 720));
        assert_eq!(plan_frame((1296, 759), windowed, 480), (region(8, 31, 1280, 720), (852, 480)));
        let borderless = Some(region(0, 0, 2560, 1440));
        assert_eq!(plan_frame((2560, 1440), borderless, 1080), (region(0, 0, 2560, 1440), (1920, 1080)));
        assert_eq!(
            plan_frame((1296, 759), Some(region(8, 31, 1920, 1080)), 0),
            (region(8, 31, 1288, 728), (1288, 728))
        );
        assert_eq!(plan_frame((1920, 1080), None, 720), (region(0, 0, 1920, 1080), (1280, 720)));
    }

    fn toggle() -> Command {
        Command::Toggle {
            hwnd: 0,
            game_id: String::new(),
            settings: RecSettings {
                height: 0,
                fps: 60,
                quality: String::new(),
                directory: PathBuf::new(),
                audio: Vec::new(),
                warnings: Vec::new(),
                codec: String::new(),
            },
        }
    }

    #[test]
    fn toggles_while_starting_cancel_instead_of_replaying() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut queue = std::collections::VecDeque::new();
        assert_eq!(pending_while_starting(&rx, &mut queue), (false, false));

        tx.send(toggle()).unwrap();
        tx.send(toggle()).unwrap();
        assert_eq!(pending_while_starting(&rx, &mut queue), (true, false));
        assert!(rx.try_recv().is_err(), "nothing is left to replay");

        tx.send(Command::Stop).unwrap();
        assert_eq!(pending_while_starting(&rx, &mut queue), (true, false));

        tx.send(Command::SaveReplay).unwrap();
        tx.send(Command::ReplayOff).unwrap();
        assert_eq!(pending_while_starting(&rx, &mut queue), (false, false));
        assert_eq!(queue.len(), 2, "replay commands wait for the clip to end");

        tx.send(Command::Shutdown).unwrap();
        assert_eq!(pending_while_starting(&rx, &mut queue), (false, true));

        drop(tx);
        assert_eq!(pending_while_starting(&rx, &mut queue), (false, true));
    }

    #[test]
    fn audio_target_is_bounded_after_a_clock_jump() {
        let rate = super::super::recorder_session::SAMPLE_RATE as u64;
        assert_eq!(audio_target(rate * 10, rate * 9, false, None), rate * 10 - rate / 4);
        assert_eq!(audio_target(rate * 10, rate * 9, true, None), rate * 10);
        let hour = rate * 3600;
        assert_eq!(audio_target(hour, rate, true, None), rate + rate * AUDIO_LEAD_SECONDS);
        assert_eq!(audio_target(hour, rate, true, Some(rate * 2)), rate * 2);
        assert_eq!(frames_since(10_000_005, 5), rate);
    }

    #[test]
    fn partial_names_round_trip() {
        let path = std::path::Path::new(r"C:\captures\wuwa\wuwa 2026-09-24 12-00-00.mp4");
        let partial = partial_path(path, 1);
        let name = partial.file_name().unwrap().to_string_lossy().to_string();
        assert_eq!(name, "wuwa 2026-09-24 12-00-00.mp4.1.partial");
        assert_eq!(partial.parent(), path.parent());
        assert!(is_partial_name(&name));
        assert!(!is_partial_name("wuwa 2026-09-24 12-00-00.mp4"));
        assert!(!is_partial_name("notes.partial"));
        assert_eq!(intended_name(&name), Some("wuwa 2026-09-24 12-00-00.mp4"));
        assert_eq!(intended_name("wuwa.mp4.x.partial"), None);
        let marker = finished_marker(&partial);
        let marker_name = marker.file_name().unwrap().to_string_lossy().to_string();
        assert!(!is_partial_name(&marker_name));
    }

    fn mp4_box(kind: &[u8; 4], body: usize) -> Vec<u8> {
        let mut out = ((8 + body) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.resize(8 + body, 0);
        out
    }

    #[test]
    fn sweep_recovers_finished_clips_and_removes_the_rest() {
        let root = std::env::temp_dir().join(format!("peebify-sweep-{}", uuid::Uuid::new_v4()));
        let dir = root.join("wuwa");
        std::fs::create_dir_all(root.join(super::super::capture::THUMB_DIR)).unwrap();
        std::fs::create_dir_all(&dir).unwrap();

        let finished: Vec<u8> = [mp4_box(b"ftyp", 16), mp4_box(b"mdat", 64), mp4_box(b"moov", 32)]
            .concat();
        let mut unfinished = mp4_box(b"ftyp", 16);
        unfinished.extend_from_slice(&[0, 0, 0, 0]);
        unfinished.extend_from_slice(b"mdat");
        unfinished.resize(unfinished.len() + 64, 0);

        let with_moov = dir.join("wuwa 2026-09-24 12-00-00.mp4.1.partial");
        let marked = dir.join("wuwa 2026-09-24 13-00-00.mp4.1.partial");
        let broken = dir.join("wuwa 2026-09-24 14-00-00.mp4.1.partial");
        let stale = dir.join("wuwa 2026-09-24 15-00-00.mp4.1.partial.finished");
        std::fs::write(&with_moov, &finished).unwrap();
        std::fs::write(&marked, &unfinished).unwrap();
        std::fs::write(finished_marker(&marked), b"").unwrap();
        std::fs::write(&broken, &unfinished).unwrap();
        std::fs::write(&stale, b"").unwrap();
        let thumb = super::super::capture::thumb_path(&root, &dir.join("wuwa 2026-09-24 12-00-00.mp4"));
        std::fs::write(&thumb, b"jpg").unwrap();

        assert!(has_moov(&with_moov));
        assert!(!has_moov(&broken));

        sweep_partials(&dir, &root);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        let thumb_kept = thumb.is_file();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            names,
            ["wuwa 2026-09-24 12-00-00.mp4", "wuwa 2026-09-24 13-00-00.mp4"]
        );
        assert!(thumb_kept);
    }
}
