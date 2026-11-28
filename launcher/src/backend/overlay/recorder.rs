// ------------ Clip Recorder ------------
// Records the game window to an MP4 for the overlay's clip button, with sound mixed in from WASAPI.
// Frames come from Windows Graphics Capture through a Media Foundation encoder. Only runs on Windows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use serde_json::json;

use windows::core::Interface;
use windows::Win32::Foundation::{HWND, RECT};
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
    IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::backend::system::host::App;
use super::capture::Region;

pub(crate) mod audio;
mod encode;
mod mf;
mod session;
pub(super) use encode::{bitrate_model, clip_frame};
use session::Session;
use encode::target_size;

const RING: usize = 6;
const REGION_CHECK: std::time::Duration = std::time::Duration::from_secs(1);
const SLEEP_GAP_100NS: u64 = 50_000_000;
const AUDIO_CHUNK_FRAMES: usize = audio::SAMPLE_RATE as usize;
const AUDIO_LEAD_SECONDS: u64 = 5;
const AUDIO_READY_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

const STATE_IDLE: u8 = 0;
const STATE_STARTING: u8 = 1;
const STATE_RECORDING: u8 = 2;
const STATE_STOPPING: u8 = 3;

pub struct RecorderStatus {
    state: AtomicU8,
    started_ms: AtomicU64,
    active: parking_lot::Mutex<Option<PathBuf>>,
}

impl RecorderStatus {
    // Creates the status in the idle state with no active clip.
    fn new() -> Self {
        Self {
            state: AtomicU8::new(STATE_IDLE),
            started_ms: AtomicU64::new(0),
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
}

pub struct AudioSource {
    pub kind: audio::SourceKind,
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
    mf::ready()
}

// Builds the warning shown when a chosen audio source is missing from the clip.
fn audio_warning(name: &str, error: &str) -> String {
    format!("No {name} audio in this clip: {error}")
}

// ------------ Recorder Thread ------------
// The overlay talks to the recorder thread through a RecorderHandle and reads the shared status.
// The thread ends after a minute with nothing to do and starts again on the next toggle.
const IDLE_EXIT: std::time::Duration = std::time::Duration::from_secs(60);

enum Command {
    Toggle {
        hwnd: i64,
        game_id: String,
        settings: RecSettings,
    },
    Stop,
    Shutdown,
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
        let command = Command::Toggle {
            hwnd,
            game_id: game_id.to_string(),
            settings,
        };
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
            if mf::ready() {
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

// Runs the recorder thread's loop, starting clips on toggle and ending after a minute idle.
fn run(app: &App, rx: &Receiver<Command>, status: &Arc<RecorderStatus>, slot: &Slot) {
    use std::sync::mpsc::RecvTimeoutError;
    let _ = unsafe { mf::start_up() };
    let mut next = None;
    loop {
        let command = match next.take() {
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
                let begun = Session::begin(hwnd, &game_id, &settings);
                let (cancelled, shutdown) = pending_while_starting(rx);
                match begun {
                    Ok(session) if cancelled || shutdown => {
                        abandon(app, status, session, &game_id)
                    }
                    Ok(session) => record(app, rx, status, session, &game_id),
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
            Ok(Command::Stop) => {}
            Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let mut held = slot.lock();
                match rx.try_recv() {
                    Ok(command) => next = Some(command),
                    Err(_) => {
                        *held = None;
                        log::debug!("recorder: idle for a minute, so its thread ends until the next clip");
                        break;
                    }
                }
            }
        }
    }
    unsafe { mf::shut_down() };
}

// Drains commands sent while a clip was starting and tells whether it was cancelled or shut down.
fn pending_while_starting(rx: &Receiver<Command>) -> (bool, bool) {
    use std::sync::mpsc::TryRecvError;
    let mut cancelled = false;
    loop {
        match rx.try_recv() {
            Ok(Command::Toggle { .. }) | Ok(Command::Stop) => cancelled = true,
            Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return (cancelled, true),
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

    let outcome = session.pump(rx);
    status.state.store(STATE_STOPPING, Ordering::Release);
    let finished = session.finish();
    let path = session.path.clone();
    let partial = session.partial.clone();
    let thumb = session.thumb.clone();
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
                }),
            );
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
fn discard(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::debug!("recorder: could not remove {}: {e}", path.display()),
    }
}

// Tells whether an error text says Windows denied access.
fn denied_by_windows(error: &str) -> bool {
    error.contains(&windows::Win32::Foundation::E_ACCESSDENIED.to_string())
}

// ------------ Partial Clip Recovery ------------
// Clips are written to a .partial file first and only renamed once they finish. These
// helpers name those files and rescue or clean up the ones a crash left behind.

// Returns the temporary file name a clip is written to for one encoder attempt.
fn partial_path(path: &Path, attempt: usize) -> PathBuf {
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

// Renames a clip's thumbnail to match the clip's new name.
fn move_thumb(thumb: &Path, clip: &Path) {
    let Some(name) = super::capture::thumb_path(Path::new(""), clip)
        .file_name()
        .map(|n| n.to_os_string())
    else {
        return;
    };
    let target = thumb.with_file_name(name);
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
fn sweep_partials(directory: &Path, root: &Path) {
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
fn is_disk_full(e: &windows::core::Error) -> bool {
    matches!(e.code().0 as u32, 0x8007_0070 | 0x8007_0027)
}

// Converts a clock time into the number of audio frames since the clip's origin.
fn frames_since(qpc_100ns: u64, origin: u64) -> u64 {
    qpc_100ns.saturating_sub(origin) * audio::SAMPLE_RATE as u64 / 10_000_000
}

// Returns how many audio frames to write by now, kept a little behind live and capped ahead.
fn audio_target(elapsed: u64, written: u64, flush: bool, cap: Option<u64>) -> u64 {
    let rate = audio::SAMPLE_RATE as u64;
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
fn now_qpc_100ns() -> u64 {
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

struct Discard(Option<PathBuf>);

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
fn crop_region(hwnd: i64, source: (u32, u32)) -> Region {
    let wanted = super::capture::client_region(HWND(hwnd as *mut core::ffi::c_void));
    super::capture::visible_region(wanted, source.0, source.1)
}

// Works out the game area to crop and the output size for a wanted height.
fn plan_frame(
    source: (u32, u32),
    client: Option<Region>,
    wanted_height: u32,
) -> (Region, (u32, u32)) {
    let region = super::capture::visible_region(client, source.0, source.1);
    (region, target_size((region.width, region.height), wanted_height))
}

// Builds the GPU converter that crops and scales BGRA frames into the NV12 ring textures.
unsafe fn build_converter(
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

// ------------ Tests ------------
// Covers the bitrate maths, letterboxing, toggle handling and the partial clip recovery.
#[cfg(test)]
mod tests {
    use super::*;
    use super::encode::{frame_rows, target_bitrate, CLIP_FRAME_MAX_PIXELS};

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
        assert_eq!(pending_while_starting(&rx), (false, false));

        tx.send(toggle()).unwrap();
        tx.send(toggle()).unwrap();
        assert_eq!(pending_while_starting(&rx), (true, false));
        assert!(rx.try_recv().is_err(), "nothing is left to replay");

        tx.send(Command::Stop).unwrap();
        assert_eq!(pending_while_starting(&rx), (true, false));

        tx.send(Command::Shutdown).unwrap();
        assert_eq!(pending_while_starting(&rx), (false, true));

        drop(tx);
        assert_eq!(pending_while_starting(&rx), (false, true));
    }

    #[test]
    fn audio_target_is_bounded_after_a_clock_jump() {
        let rate = audio::SAMPLE_RATE as u64;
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
