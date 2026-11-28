// ------------ Audio Capture Tests ------------
// Packets lined up on the clock with gaps filled, sources mixed, the resampler, surround downmixes and the soft
// limit, and the sample formats a device describes.

use super::*;

fn packet(source: usize, qpc: u64, first: i16, frames: usize) -> Packet {
    let mut pcm = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let v = first.wrapping_add(i as i16);
        pcm.push(v);
        pcm.push(v);
    }
    Packet {
        source,
        pcm,
        qpc_100ns: qpc,
    }
}

#[test]
fn jittered_packets_stay_contiguous() {
    let origin = 1_000_000;
    let mut mixer = Mixer::new(origin, 1);
    let jitter = [0i64, 37, -41, 12, -8, 55, -60, 3, 29, -17];
    for i in 0..200usize {
        let nominal = origin + i as u64 * 100_000;
        let qpc = (nominal as i64 + jitter[i % jitter.len()]) as u64;
        mixer.add(&packet(0, qpc, (i * 480) as i16, 480));
    }
    let out = mixer.take(200 * 480);
    assert_eq!(out.len(), 200 * 480 * 2);
    for (frame, chunk) in out.chunks(2).enumerate() {
        assert_eq!(chunk[0], frame as i16, "frame {frame} left");
        assert_eq!(chunk[1], frame as i16, "frame {frame} right");
    }
}

#[test]
fn a_real_gap_is_filled_with_silence() {
    let origin = 0;
    let mut mixer = Mixer::new(origin, 1);
    mixer.add(&packet(0, 0, 1000, 480));
    mixer.add(&packet(0, 1_000_000, 2000, 480));
    let out = mixer.take(4800 + 480);
    assert_eq!(out[0], 1000);
    assert_eq!(out[479 * 2], 1000 + 479);
    assert!(out[480 * 2..4800 * 2].iter().all(|v| *v == 0));
    assert_eq!(out[4800 * 2], 2000);
}

#[test]
fn sources_keep_independent_cursors_and_sum() {
    let mut mixer = Mixer::new(0, 2);
    mixer.add(&packet(0, 0, 100, 480));
    mixer.add(&packet(1, 25, 5, 480));
    mixer.add(&packet(0, 100_000 - 30, 580, 480));
    mixer.add(&packet(1, 100_000 + 40, 485, 480));
    let out = mixer.take(960);
    for frame in 0..960usize {
        assert_eq!(
            out[frame * 2],
            (100 + frame) as i16 + (5 + frame) as i16,
            "frame {frame}"
        );
    }
}

#[test]
fn resampler_passthrough_is_identity() {
    let mut r = Resampler::new(48_000, 48_000);
    let input: Vec<i16> = (0..960).collect();
    assert_eq!(r.push(&input), input);
}

fn float_frames(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn surround_source(mask: u32) -> Source {
    Source {
        rate: SAMPLE_RATE,
        channels: 8,
        float: true,
        bytes: 4,
        gains: channel_gains(mask, 8),
        limit: true,
    }
}

#[test]
fn seven_one_keeps_sides_apart_and_drops_lfe() {
    let gains = channel_gains(0x63F, 8);
    assert_eq!(gains[0], (1.0, 0.0));
    assert_eq!(gains[1], (0.0, 1.0));
    assert_eq!(gains[2], (SIDE_GAIN, SIDE_GAIN));
    assert_eq!(gains[3], (0.0, 0.0));
    assert_eq!(gains[4], (SIDE_GAIN, 0.0));
    assert_eq!(gains[5], (0.0, SIDE_GAIN));
    assert_eq!(gains[6], (SIDE_GAIN, 0.0));
    assert_eq!(gains[7], (0.0, SIDE_GAIN));
}

#[test]
fn missing_mask_falls_back_to_the_standard_layout() {
    assert_eq!(channel_gains(0, 8), channel_gains(0x63F, 8));
    assert_eq!(channel_gains(0, 6), channel_gains(0x3F, 6));
    assert_eq!(channel_gains(0, 1), vec![(1.0, 1.0)]);
}

#[test]
fn left_surround_stays_on_the_left() {
    let source = surround_source(0x63F);
    let data = float_frames(&[0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0]);
    let out = to_stereo_i16(data.as_ptr(), 1, &source);
    assert!(out[0] > 0);
    assert_eq!(out[1], 0);
}

#[test]
fn front_only_content_keeps_its_level() {
    let source = surround_source(0x63F);
    let data = float_frames(&[0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let out = to_stereo_i16(data.as_ptr(), 1, &source);
    assert_eq!(out[0], clamp_i16(0.5));
    assert_eq!(out[1], clamp_i16(0.25));
}

#[test]
fn loud_surround_is_limited_not_clipped() {
    let source = surround_source(0x63F);
    let data = float_frames(&[1.0; 8]);
    let out = to_stereo_i16(data.as_ptr(), 1, &source);
    assert!(out[0] < i16::MAX);
    assert!(out[0] > clamp_i16(LIMIT_KNEE));
}

#[test]
fn soft_limit_is_transparent_below_the_knee_and_bounded_above() {
    assert_eq!(soft_limit(0.5), 0.5);
    assert_eq!(soft_limit(-0.5), -0.5);
    assert!(soft_limit(3.0) < 1.0);
    assert!(soft_limit(-3.0) > -1.0);
    assert!(soft_limit(0.9) < soft_limit(1.2));
}

#[test]
fn packed_24_bit_samples_decode() {
    let source = Source {
        rate: SAMPLE_RATE,
        channels: 2,
        float: false,
        bytes: 3,
        gains: channel_gains(0x3, 2),
        limit: false,
    };
    let data = [0x00u8, 0x00, 0x40, 0x00, 0x00, 0xC0];
    let out = to_stereo_i16(data.as_ptr(), 1, &source);
    assert_eq!(out[0], clamp_i16(0.5));
    assert_eq!(out[1], clamp_i16(-0.5));
}

fn extensible(bits: u16, channels: u16, mask: u32, sub: u32) -> WAVEFORMATEXTENSIBLE {
    let mut format = WAVEFORMATEXTENSIBLE::default();
    format.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE;
    format.Format.nChannels = channels;
    format.Format.nSamplesPerSec = 44_100;
    format.Format.wBitsPerSample = bits;
    format.Format.nBlockAlign = channels * bits / 8;
    format.Format.cbSize = EXTENSIBLE_EXTRA;
    format.dwChannelMask = mask;
    format.SubFormat = windows::core::GUID::from_values(
        sub,
        0,
        0x10,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );
    format
}

#[test]
fn describe_reads_the_extensible_subformat() {
    let float = extensible(32, 8, 0x63F, 3);
    let source = describe(&float as *const _ as *const WAVEFORMATEX);
    assert!(source.float);
    assert_eq!(source.bytes, 4);
    assert_eq!(source.channels, 8);
    assert_eq!(source.rate, 44_100);
    assert!(source.limit);
    assert_eq!(source.gains, channel_gains(0x63F, 8));

    let integer = extensible(32, 2, 0x3, 1);
    let source = describe(&integer as *const _ as *const WAVEFORMATEX);
    assert!(!source.float);
    assert_eq!(source.bytes, 4);
    assert!(!source.limit);

    let packed = extensible(24, 2, 0x3, 1);
    let source = describe(&packed as *const _ as *const WAVEFORMATEX);
    assert!(!source.float);
    assert_eq!(source.bytes, 3);
}
