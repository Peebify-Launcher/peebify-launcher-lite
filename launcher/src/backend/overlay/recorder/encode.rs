// ------------ Clip Encoding ------------
// The target bitrate for a quality, resolution and frame rate and the encoder set up for it, and the frame the
// gallery shows for a saved clip.

use std::path::Path;

use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVGOPSize, ICodecAPI,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFAttributes, IMFMediaType, IMFSample, IMFSinkWriter, MF2DBuffer_LockFlags_Read, MFMediaType_Video,
    MFNominalRange_16_235, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_RGB32,
    MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES,
    MF_MT_YUV_MATRIX, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{VARIANT, VT_UI4};

use super::mf;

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
fn peak_bitrate(bitrate: u32) -> u32 {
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
    let attrs = mf::create_attributes(4).ok()?;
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

// ------------ Clip Frames ------------
// Decodes the frame half a second into a saved clip, the frame the gallery shows for it, through Media Foundation's
// source reader, so a clip that has no thumbnail can get one.
const CLIP_FRAME_AT_100NS: i64 = 5_000_000;
const CLIP_FRAME_READS: usize = 240;

// Returns a frame from a saved clip for its thumbnail, starting and stopping Media Foundation around it.
pub(in crate::backend::overlay) fn clip_frame(clip: &Path) -> Result<super::super::capture::Frame, String> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let frame = mf::start_up().and_then(|()| {
            let frame = read_clip_frame(clip);
            mf::shut_down();
            frame
        });
        if com {
            CoUninitialize();
        }
        frame
    }
}

// Decodes the clip's video and keeps the frame at the thumbnail time, or the last one before the end.
unsafe fn read_clip_frame(clip: &Path) -> Result<super::super::capture::Frame, String> {
    let attrs = mf::create_attributes(1)?;
    attrs
        .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
        .map_err(|e| e.to_string())?;
    let reader = mf::create_source_reader(&crate::backend::system::process_utils::wide_path(clip), &attrs)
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
    let wanted = mf::create_media_type()?;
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
) -> Result<super::super::capture::Frame, String> {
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
    Ok(super::super::capture::Frame { width, height, bgra })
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
