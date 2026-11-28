// ------------ Recording Session ------------
// Everything one clip needs while it records: the capture pool, the GPU converter, the
// encoder and the audio mixer. The frame loop and the finishing steps live in its impl.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use windows::core::Interface;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VPIV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFMediaType_Audio, MFMediaType_Video, MFTranscodeContainerType_MPEG4, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_D3D_MANAGER, MF_TRANSCODE_CONTAINERTYPE,
};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;

use super::super::capture::Region;
use super::{
    audio, audio_target, audio_warning, build_converter, crop_region, denied_by_windows, discard, frames_since,
    is_disk_full, mf, now_qpc_100ns, partial_path, plan_frame, sweep_partials, Command, Discard, RecSettings,
    AUDIO_CHUNK_FRAMES, AUDIO_READY_WAIT, REGION_CHECK, RING, SLEEP_GAP_100NS,
};
use super::encode::{
    configure_encoder, encoding_params, pack, subtype_for, tag_bt709, target_bitrate, AUDIO_BYTES_PER_SECOND,
};

pub(super) struct Session {
    pub(super) path: PathBuf,
    pub(super) partial: PathBuf,
    pub(super) thumb: PathBuf,
    thumb_done: bool,
    codec: String,
    device: ID3D11Device,
    winrt: IDirect3DDevice,
    context: ID3D11DeviceContext,
    video: ID3D11VideoContext1,
    vdev: ID3D11VideoDevice,
    processor: ID3D11VideoProcessor,
    enumerator: ID3D11VideoProcessorEnumerator,
    nv12: Vec<ID3D11Texture2D>,
    views: Vec<ID3D11VideoProcessorOutputView>,
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    closed_token: Option<i64>,
    pool: Direct3D11CaptureFramePool,
    session: windows::Graphics::Capture::GraphicsCaptureSession,
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: Option<u32>,
    audio: Vec<audio::AudioCapture>,
    audio_rx: Option<Receiver<audio::Packet>>,
    fps: u32,
    hwnd: i64,
    source: (u32, u32),
    region: Region,
    region_checked: std::time::Instant,
    output: (u32, u32),
    slot: usize,
    origin: Option<u64>,
    last_slot: i64,
    last_tick: u64,
    audio_cap: Option<u64>,
    mixer: Option<audio::Mixer>,
    audio_written: u64,
    audio_names: Vec<String>,
    bitrate: u32,
    rate_control: &'static str,
    color_tagged: bool,
    pub(super) warnings: Vec<String>,
    duplicated: u64,
    decimated: u64,
    skipped: u64,
    audio_failures: u64,
}

impl Session {
    // Sets up a clip's capture, converter, encoder and audio, refusing a game in exclusive fullscreen.
    pub(super) fn begin(hwnd: i64, game_id: &str, settings: &RecSettings) -> Result<Self, String> {
        let raw = hwnd as *mut core::ffi::c_void;
        if super::super::is_exclusive_fullscreen(raw) {
            return Err(
                "The game is in exclusive fullscreen, which Windows cannot record. Switch it to Borderless or Windowed."
                    .to_string(),
            );
        }

        unsafe {
            let super::super::capture::Device {
                device,
                context,
                winrt,
            } = super::super::capture::create_device(
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            )?;
            if let Ok(mt) = context.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let (item, size) = super::super::capture::window_item(HWND(raw), true)?;
            let source = (size.Width as u32, size.Height as u32);

            let client = super::super::capture::client_region(HWND(raw));
            let (region, (dst_w, dst_h)) = plan_frame(source, client, settings.height);

            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            let handler = TypedEventHandler::<GraphicsCaptureItem, windows::core::IInspectable>::new(
                move |_, _| {
                    flag.store(true, Ordering::Release);
                    Ok(())
                },
            );
            let closed_token = match item.Closed(&handler) {
                Ok(token) => Some(token),
                Err(e) => {
                    log::debug!("recorder: cannot watch the game window for closing ({e})");
                    None
                }
            };

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                RING as i32,
                size,
            )
            .map_err(|e| format!("could not create the capture pool: {e}"))?;
            let capture = pool
                .CreateCaptureSession(&item)
                .map_err(|e| format!("could not start recording: {e}"))?;
            let _ = capture.SetIsBorderRequired(false);
            let _ = capture.SetIsCursorCaptureEnabled(false);
            capture
                .StartCapture()
                .map_err(|e| format!("could not start recording: {e}"))?;

            let vctx: ID3D11VideoContext1 = context
                .cast()
                .map_err(|e| format!("this GPU cannot be used for recording: {e}"))?;
            let vdev: ID3D11VideoDevice = device
                .cast()
                .map_err(|e| format!("this GPU cannot be used for recording: {e}"))?;

            let mut nv12 = Vec::with_capacity(RING);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: dst_w,
                Height: dst_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                ..Default::default()
            };
            for _ in 0..RING {
                let mut texture: Option<ID3D11Texture2D> = None;
                device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
                    .map_err(|e| format!("could not allocate a video frame: {e}"))?;
                nv12.push(texture.ok_or("Direct3D returned no texture")?);
            }
            let (enumerator, processor, views) =
                build_converter(&device, &vctx, source, region, (dst_w, dst_h), &nv12)?;

            let mut token = 0u32;
            let mut manager: Option<IMFDXGIDeviceManager> = None;
            mf::create_dxgi_device_manager(&mut token, &mut manager)
                .map_err(|e| format!("could not share the GPU with the encoder: {e}"))?;
            let manager = manager.ok_or("Media Foundation returned no device manager")?;
            manager
                .ResetDevice(&device, token)
                .map_err(|e| format!("could not share the GPU with the encoder: {e}"))?;

            let directory = settings
                .directory
                .join(super::super::capture::game_folder(game_id));
            std::fs::create_dir_all(&directory).map_err(|e| {
                super::super::capture::save_error("Could not create the captures folder", &directory, &e)
            })?;
            sweep_partials(&directory, &settings.directory);
            let path = super::super::capture::capture_path(&directory, game_id, "mp4");

            let attrs = mf::create_attributes(4)
                .map_err(|e| format!("could not prepare the recorder: {e}"))?;
            attrs
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                .ok();
            attrs
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .ok();
            attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &manager).ok();

            let wanted = match settings.codec.as_str() {
                "hevc" => "hevc",
                "av1" => "av1",
                _ => "h264",
            };
            let candidates: &[&str] = if wanted == "h264" {
                &["h264"]
            } else {
                &[wanted, "h264"]
            };
            let mut pending = Discard(None);
            let mut chosen = None;
            let mut last = String::new();
            let attempts = candidates
                .iter()
                .flat_map(|codec| [(*codec, true), (*codec, false)]);
            for (attempt, (codec, color)) in attempts.enumerate() {
                let partial = partial_path(&path, attempt);
                let wide = crate::backend::system::process_utils::wide_path(&partial);
                let writer = mf::create_sink_writer(&wide, &attrs).map_err(|e| {
                    if denied_by_windows(&e) {
                        super::super::capture::blocked_message(&directory)
                    } else {
                        format!("could not create the video file: {e}")
                    }
                })?;
                let bitrate = target_bitrate(dst_w, dst_h, settings.fps, codec, &settings.quality);
                match Self::add_video(&writer, codec, (dst_w, dst_h), settings.fps, bitrate, color)
                {
                    Ok((stream, tuned)) => {
                        pending.0 = Some(partial.clone());
                        chosen = Some((writer, stream, codec, bitrate, tuned, color, partial));
                        break;
                    }
                    Err(e) => {
                        if color {
                            log::debug!(
                                "recorder: the {codec} encoder refused the color description ({e}), trying without it"
                            );
                        } else {
                            log::warn!("recorder: this machine cannot encode {codec} ({e})");
                        }
                        last = e;
                        drop(writer);
                        discard(&partial);
                    }
                }
            }
            let Some((writer, video_stream, codec, bitrate, tuned, color_tagged, partial)) = chosen
            else {
                return Err(format!("This machine cannot encode video. {last}"));
            };
            if codec != wanted {
                log::info!(
                    "recorder: recording {codec} because this machine cannot encode {wanted}"
                );
            }
            let rate_control =
                configure_encoder(&writer, video_stream, bitrate, settings.fps, tuned);
            let codec = codec.to_string();

            let audio_names: Vec<String> = settings.audio.iter().map(|s| s.name.clone()).collect();
            let mut warnings = settings.warnings.clone();

            let (audio_stream, audio, audio_rx) = if settings.audio.is_empty() {
                (None, Vec::new(), None)
            } else {
                match Self::add_audio(&writer) {
                    Ok(stream) => {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let mut started = Vec::new();
                        for (index, source) in settings.audio.iter().enumerate() {
                            match audio::start(
                                index,
                                source.kind,
                                source.name.clone(),
                                tx.clone(),
                            ) {
                                Ok(capture) => started.push(capture),
                                Err(e) => {
                                    log::warn!("recorder: {} audio: {e}", source.name);
                                    warnings.push(audio_warning(&source.name, &e));
                                }
                            }
                        }
                        let deadline = std::time::Instant::now() + AUDIO_READY_WAIT;
                        for capture in &started {
                            match capture.wait_ready(deadline) {
                                Some(Ok(())) => {}
                                Some(Err(e)) => warnings.push(audio_warning(capture.name(), &e)),
                                None => log::warn!(
                                    "recorder: {} audio had not started after {} ms",
                                    capture.name(),
                                    AUDIO_READY_WAIT.as_millis()
                                ),
                            }
                        }
                        if started.is_empty() {
                            warnings.push(
                                "None of the chosen audio sources could be opened, so this clip has no sound."
                                    .to_string(),
                            );
                            (None, Vec::new(), None)
                        } else {
                            (Some(stream), started, Some(rx))
                        }
                    }
                    Err(e) => {
                        log::warn!("recorder: no audio stream ({e})");
                        warnings.push(
                            "The audio track could not be added, so this clip has no sound."
                                .to_string(),
                        );
                        (None, Vec::new(), None)
                    }
                }
            };

            writer
                .BeginWriting()
                .map_err(|e| format!("could not start writing the video: {e}"))?;
            pending.0 = None;

            Ok(Self {
                thumb: super::super::capture::thumb_path(&settings.directory, &path),
                path,
                partial,
                thumb_done: false,
                device,
                winrt,
                context,
                video: vctx,
                vdev,
                processor,
                enumerator,
                nv12,
                views,
                item,
                closed,
                closed_token,
                pool,
                session: capture,
                writer,
                video_stream,
                audio_stream,
                audio,
                audio_rx,
                codec,
                fps: settings.fps,
                hwnd,
                source,
                region,
                region_checked: std::time::Instant::now(),
                output: (dst_w, dst_h),
                slot: 0,
                origin: None,
                last_slot: -1,
                last_tick: 0,
                audio_cap: None,
                mixer: None,
                audio_written: 0,
                audio_names,
                bitrate,
                rate_control,
                color_tagged,
                warnings,
                duplicated: 0,
                decimated: 0,
                skipped: 0,
                audio_failures: 0,
            })
        }
    }

    // Describes the clip's sizes, codec, bitrate and audio for the log.
    pub(super) fn describe(&self) -> String {
        let audio = if self.audio_stream.is_some() {
            self.audio_names.join(", ")
        } else {
            "none".to_string()
        };
        format!(
            "{}, {}x{} game area of a {}x{} window scaled to {}x{} at {} fps, {} at {:.1} Mbps with {}, {}, audio [{}]",
            self.path.display(),
            self.region.width,
            self.region.height,
            self.source.0,
            self.source.1,
            self.output.0,
            self.output.1,
            self.fps,
            self.codec,
            self.bitrate as f64 / 1_000_000.0,
            self.rate_control,
            if self.color_tagged {
                "tagged BT.709"
            } else {
                "untagged color"
            },
            audio
        )
    }

    // Summarizes the captured, repeated, dropped and failed frame counts for the log.
    pub(super) fn frame_stats(&self) -> String {
        format!(
            "{} frames captured, {} repeated to fill gaps, {} decimated, {} skipped, {} audio writes failed",
            self.slot, self.duplicated, self.decimated, self.skipped, self.audio_failures
        )
    }

    // Builds a video media type for the size and frame rate, tagged BT.709 when asked.
    unsafe fn video_type(
        subtype: &windows::core::GUID,
        (width, height): (u32, u32),
        fps: u32,
        color: bool,
    ) -> Result<IMFMediaType, String> {
        let media = mf::create_media_type()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
        media.SetGUID(&MF_MT_SUBTYPE, subtype).ok();
        media.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height)).ok();
        media.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).ok();
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).ok();
        media
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .ok();
        if color {
            tag_bt709(&media);
        }
        Ok(media)
    }

    // Builds a 48 kHz stereo 16-bit audio media type of the given subtype.
    unsafe fn audio_type(
        subtype: &windows::core::GUID,
        bytes_per_second: u32,
    ) -> Result<IMFMediaType, String> {
        let media = mf::create_media_type()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ok();
        media.SetGUID(&MF_MT_SUBTYPE, subtype).ok();
        media
            .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, audio::SAMPLE_RATE)
            .ok();
        media
            .SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, audio::CHANNELS)
            .ok();
        media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).ok();
        media
            .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)
            .ok();
        Ok(media)
    }

    // Adds the video stream to the writer, telling whether the rate control settings were taken.
    unsafe fn add_video(
        writer: &IMFSinkWriter,
        codec: &str,
        size: (u32, u32),
        fps: u32,
        bitrate: u32,
        color: bool,
    ) -> Result<(u32, bool), String> {
        let out = Self::video_type(&subtype_for(codec), size, fps, color)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).ok();
        let stream = writer.AddStream(&out).map_err(|e| e.to_string())?;

        let input = Self::video_type(&MFVideoFormat_NV12, size, fps, color)?;

        if let Some(params) = encoding_params(bitrate, fps) {
            match writer.SetInputMediaType(stream, &input, &params) {
                Ok(()) => return Ok((stream, true)),
                Err(e) => log::debug!(
                    "recorder: the {codec} encoder refused the rate control settings ({e})"
                ),
            }
        }
        writer
            .SetInputMediaType(stream, &input, None)
            .map_err(|e| e.to_string())?;
        Ok((stream, false))
    }

    // Adds the AAC audio stream fed with stereo PCM to the writer.
    unsafe fn add_audio(writer: &IMFSinkWriter) -> Result<u32, String> {
        let out = Self::audio_type(&MFAudioFormat_AAC, AUDIO_BYTES_PER_SECOND)?;
        out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).ok();
        let stream = writer
            .AddStream(&out)
            .map_err(|e| format!("could not add the audio stream: {e}"))?;

        let input = Self::audio_type(&MFAudioFormat_PCM, 192_000)?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).ok();
        writer
            .SetInputMediaType(stream, &input, None)
            .map_err(|e| format!("could not add the audio stream: {e}"))?;
        Ok(stream)
    }

    // Runs the frame loop until a command, sleep, window close or resize ends it, with the reason.
    pub(super) fn pump(&mut self, rx: &Receiver<Command>) -> Result<Option<String>, String> {
        let interval = std::time::Duration::from_micros(1_000_000 / self.fps.max(1) as u64 / 2);
        self.last_tick = now_qpc_100ns();
        loop {
            match rx.try_recv() {
                Ok(Command::Toggle { .. }) | Ok(Command::Stop) | Ok(Command::Shutdown) => {
                    return Ok(None)
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(None),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }

            let now = now_qpc_100ns();
            let gap = now.saturating_sub(self.last_tick);
            if gap > SLEEP_GAP_100NS {
                self.audio_cap = self
                    .origin
                    .map(|origin| frames_since(self.last_tick, origin));
                log::warn!(
                    "recorder: stopped at a {}s clock gap (system sleep)",
                    gap / 10_000_000
                );
                return Ok(Some(
                    "Recording stopped because the PC went to sleep.".to_string(),
                ));
            }
            self.last_tick = now;

            if self.closed.load(Ordering::Acquire) {
                log::info!("recorder: the game window closed, ending the clip");
                return Ok(Some(
                    "Recording stopped because the game window closed.".to_string(),
                ));
            }

            self.drain_audio(false);

            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Ok(size) = frame.ContentSize() {
                        let seen = (size.Width.max(0) as u32, size.Height.max(0) as u32);
                        if seen != self.source {
                            let _ = frame.Close();
                            if seen.0 < 2 || seen.1 < 2 {
                                self.skipped += 1;
                                continue;
                            }
                            if let Err(e) = self.resize(seen) {
                                log::warn!(
                                    "recorder: could not follow the new window size ({e}), ending the clip"
                                );
                                return Ok(Some(
                                    "Recording stopped because the game changed resolution."
                                        .to_string(),
                                ));
                            }
                            continue;
                        }
                    }
                    if self.region_checked.elapsed() >= REGION_CHECK {
                        if let Err(e) = self.follow_region() {
                            let _ = frame.Close();
                            log::warn!(
                                "recorder: could not follow the new game area ({e}), ending the clip"
                            );
                            return Ok(Some(
                                "Recording stopped because the game changed resolution."
                                    .to_string(),
                            ));
                        }
                    }
                    self.write_frame(&frame)?;
                }
                Err(_) => std::thread::sleep(interval),
            }
        }
    }

    // Rebuilds the converter when the game area inside the window has changed.
    fn follow_region(&mut self) -> Result<(), String> {
        self.region_checked = std::time::Instant::now();
        let region = crop_region(self.hwnd, self.source);
        if region == self.region {
            return Ok(());
        }
        log::info!(
            "recorder: the game area changed from {}x{} to {}x{}, keeping the clip at {}x{}",
            self.region.width,
            self.region.height,
            region.width,
            region.height,
            self.output.0,
            self.output.1
        );
        self.convert_from(self.source, region)
    }

    // Swaps in a new converter for the given source size and game area.
    fn convert_from(&mut self, source: (u32, u32), region: Region) -> Result<(), String> {
        let (enumerator, processor, views) = unsafe {
            build_converter(&self.device, &self.video, source, region, self.output, &self.nv12)?
        };
        self.enumerator = enumerator;
        self.processor = processor;
        self.views = views;
        self.source = source;
        self.region = region;
        Ok(())
    }

    // Follows a new window size by recreating the capture pool, keeping the clip's output size.
    fn resize(&mut self, size: (u32, u32)) -> Result<(), String> {
        log::info!(
            "recorder: the game window changed from {}x{} to {}x{}, keeping the clip at {}x{}",
            self.source.0,
            self.source.1,
            size.0,
            size.1,
            self.output.0,
            self.output.1
        );
        self.pool
            .Recreate(
                &self.winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                RING as i32,
                SizeInt32 {
                    Width: size.0 as i32,
                    Height: size.1 as i32,
                },
            )
            .map_err(|e| format!("could not resize the capture pool: {e}"))?;
        self.region_checked = std::time::Instant::now();
        self.convert_from(size, crop_region(self.hwnd, size))
    }

    // Converts one captured frame and queues it on its time slot, repeating the last frame over gaps.
    fn write_frame(
        &mut self,
        frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    ) -> Result<(), String> {
        unsafe {
            let stamp = frame
                .SystemRelativeTime()
                .map(|t| t.Duration as u64)
                .unwrap_or(0);
            let origin = *self.origin.get_or_insert(stamp);
            let elapsed = stamp.saturating_sub(origin);
            let slot = ((elapsed as i128 * self.fps as i128 + 5_000_000) / 10_000_000) as i64;
            if slot <= self.last_slot {
                self.decimated += 1;
                return Ok(());
            }

            let surface = frame
                .Surface()
                .map_err(|e| format!("the frame had no surface: {e}"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .map_err(|e| format!("could not reach the frame: {e}"))?;
            let bgra: ID3D11Texture2D = access
                .GetInterface()
                .map_err(|e| format!("could not reach the frame: {e}"))?;

            let mut surface_desc = D3D11_TEXTURE2D_DESC::default();
            bgra.GetDesc(&mut surface_desc);
            if surface_desc.Width < self.source.0 || surface_desc.Height < self.source.1 {
                self.skipped += 1;
                return Ok(());
            }

            if !self.thumb_done {
                self.thumb_done = true;
                self.snapshot_thumbnail(&bgra);
            }

            let index = self.slot % RING;
            let view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            self.vdev
                .CreateVideoProcessorInputView(
                    &bgra,
                    &self.enumerator,
                    &view_desc,
                    Some(&mut input),
                )
                .map_err(|e| format!("could not convert the frame: {e}"))?;

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(input),
                ..Default::default()
            }];
            let blt = self
                .video
                .VideoProcessorBlt(&self.processor, &self.views[index], 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt.map_err(|e| format!("could not convert the frame: {e}"))?;

            if self.last_slot >= 0 && slot > self.last_slot + 1 {
                let previous = (self.slot + RING - 1) % RING;
                let span = slot - self.last_slot - 1;
                self.submit(previous, self.last_slot + 1, span)?;
                self.duplicated += span as u64;
            }
            self.submit(index, slot, 1)?;
            self.last_slot = slot;
            self.slot += 1;
        }
        Ok(())
    }

    // Saves the clip's thumbnail from the first frame on a background thread.
    unsafe fn snapshot_thumbnail(&self, texture: &ID3D11Texture2D) {
        let Ok(frame) = super::super::capture::read_texture(
            &self.device,
            &self.context,
            texture,
            Some(self.region),
            None,
        ) else {
            return;
        };

        let dest = self.thumb.clone();
        std::thread::spawn(move || {
            let written = super::super::capture::frame_to_rgb(frame)
                .and_then(|img| super::super::capture::write_thumbnail(&img, &dest));
            if let Err(e) = written {
                log::debug!("recorder: no clip thumbnail: {e}");
            }
        });
    }

    // Queues one ring texture to the encoder for a run of frame slots.
    unsafe fn submit(&self, index: usize, slot: i64, span: i64) -> Result<(), String> {
        let buffer: IMFMediaBuffer =
            mf::create_dxgi_surface_buffer(&ID3D11Texture2D::IID, &self.nv12[index], 0)
                .map_err(|e| format!("could not wrap the frame: {e}"))?;
        if let Ok(two_d) = buffer.cast::<IMF2DBuffer>() {
            if let Ok(len) = two_d.GetContiguousLength() {
                let _ = buffer.SetCurrentLength(len);
            }
        }

        let sample: IMFSample = mf::create_sample().map_err(|e| e.to_string())?;
        sample
            .AddBuffer(&buffer)
            .map_err(|e| format!("could not queue the frame: {e}"))?;
        let ticks = 10_000_000i64 / self.fps.max(1) as i64;
        sample.SetSampleTime(slot * ticks).ok();
        sample.SetSampleDuration(span.max(1) * ticks).ok();
        self.writer
            .WriteSample(self.video_stream, &sample)
            .map_err(|e| {
                if is_disk_full(&e) {
                    "the disk is full".to_string()
                } else {
                    format!("could not write the video: {e}")
                }
            })?;
        Ok(())
    }

    // Mixes the audio that has arrived and writes it up to the current target.
    fn drain_audio(&mut self, flush: bool) {
        let (Some(stream), Some(origin)) = (self.audio_stream, self.origin) else {
            return;
        };
        let sources = self.audio_names.len();
        let mixer = self
            .mixer
            .get_or_insert_with(|| audio::Mixer::new(origin, sources));

        if let Some(rx) = self.audio_rx.as_ref() {
            while let Ok(packet) = rx.try_recv() {
                if !packet.pcm.is_empty() {
                    mixer.add(&packet);
                }
            }
        }

        let rate = audio::SAMPLE_RATE as u64;
        let elapsed = frames_since(now_qpc_100ns(), origin);
        let up_to = audio_target(elapsed, self.audio_written, flush, self.audio_cap);
        if !flush && up_to.saturating_sub(self.audio_written) < rate / 50 {
            return;
        }

        let pcm = mixer.take(up_to);
        if !pcm.is_empty() {
            self.write_audio(stream, &pcm);
        }
    }

    // Writes mixed audio in one second chunks, counting failures and logging only the first.
    fn write_audio(&mut self, stream: u32, pcm: &[i16]) {
        let rate = audio::SAMPLE_RATE as u64;
        let channels = audio::CHANNELS as usize;
        for part in pcm.chunks(AUDIO_CHUNK_FRAMES * channels) {
            let frames = (part.len() / channels) as u64;
            let time = self.audio_written * 10_000_000 / rate;
            let duration = frames * 10_000_000 / rate;
            self.audio_written += frames;
            if let Err(e) = unsafe { self.write_audio_sample(stream, part, time, duration) } {
                self.audio_failures += 1;
                if self.audio_failures == 1 {
                    log::warn!(
                        "recorder: could not write audio ({e}), later failures are only counted"
                    );
                }
            }
        }
    }

    // Copies one chunk of PCM into a sample and writes it to the audio stream.
    unsafe fn write_audio_sample(
        &self,
        stream: u32,
        pcm: &[i16],
        time: u64,
        duration: u64,
    ) -> Result<(), String> {
        let bytes: &[u8] =
            std::slice::from_raw_parts(pcm.as_ptr() as *const u8, std::mem::size_of_val(pcm));
        let len = u32::try_from(bytes.len()).map_err(|_| "the audio chunk is too large")?;
        let buffer = mf::create_memory_buffer(len)
            .map_err(|e| format!("no audio buffer: {e}"))?;
        let mut target: *mut u8 = std::ptr::null_mut();
        let mut max = 0u32;
        buffer
            .Lock(&mut target, Some(&mut max), None)
            .map_err(|e| format!("could not lock the audio buffer: {e}"))?;
        if target.is_null() || (max as usize) < bytes.len() {
            let _ = buffer.Unlock();
            return Err("the audio buffer is too small".to_string());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        let _ = buffer.Unlock();
        let _ = buffer.SetCurrentLength(len);

        let sample = mf::create_sample().map_err(|e| format!("no audio sample: {e}"))?;
        sample
            .AddBuffer(&buffer)
            .map_err(|e| format!("could not queue the audio: {e}"))?;
        sample.SetSampleTime(time as i64).ok();
        sample.SetSampleDuration(duration as i64).ok();
        self.writer
            .WriteSample(stream, &sample)
            .map_err(|e| format!("could not write the audio: {e}"))
    }

    // Stops the audio, flushes it and finalizes the file, returning the clip length in milliseconds.
    pub(super) fn finish(&mut self) -> Result<u64, String> {
        for source in self.audio.drain(..) {
            source.stop();
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        self.drain_audio(true);
        if let Some(mixer) = self.mixer.as_ref() {
            for (index, frames) in mixer.contributed().iter().enumerate() {
                let name = self
                    .audio_names
                    .get(index)
                    .map(String::as_str)
                    .unwrap_or("unknown");
                if *frames == 0 {
                    log::warn!("recorder: {name} contributed no audio to this clip");
                } else {
                    log::info!(
                        "recorder: {name} contributed {:.1}s of audio",
                        *frames as f64 / audio::SAMPLE_RATE as f64
                    );
                }
            }
        }
        let finalized = unsafe { self.writer.Finalize() };
        if let Some(token) = self.closed_token.take() {
            let _ = self.item.RemoveClosed(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
        if self.last_slot < 0 {
            return Err("Nothing was recorded because the game did not draw a frame.".to_string());
        }
        if let Err(e) = finalized {
            return Err(if is_disk_full(&e) {
                "The clip could not be saved because the disk is full.".to_string()
            } else {
                format!("The clip could not be saved. {e}")
            });
        }
        Ok((self.last_slot as u64 + 1) * 1000 / self.fps.max(1) as u64)
    }
}
