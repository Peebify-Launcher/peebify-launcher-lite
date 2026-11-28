// ------------ Video Reader Tests ------------
// The route's rules without a device: what a file must be, failure codes, the frame clock and the trim a second
// after each loop point.

use super::*;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
use windows::Win32::Media::MediaFoundation::MFVideoTransFunc_709;

#[test]
fn hdr_and_oversized_files_are_refused() {
    assert_eq!(admit((1920, 1080), MFVideoTransFunc_2084.0), Err(VideoError::Hdr));
    assert_eq!(admit((3840, 2160), MFVideoTransFunc_HLG.0), Err(VideoError::Hdr));
    assert_eq!(admit((1920, 1080), MFVideoTransFunc_709.0), Ok(()));
    assert_eq!(admit((1920, 1080), 0), Ok(()));
    assert_eq!(admit((3840, 2160), 0), Ok(()));
    assert_eq!(admit((4096, 2160), 0), Ok(()));
    assert_eq!(admit((4500, 3000), 0), Err(VideoError::CannotPlay));
    assert_eq!(admit((4096, 4096), 0), Err(VideoError::CannotPlay));
    assert_eq!(admit((0, 1080), 0), Err(VideoError::CannotPlay));
    assert!(fits((1, 1)) && !fits((5000, 100)));
}

#[test]
fn a_lost_device_is_told_apart_from_a_file_that_cannot_play() {
    assert_eq!(error_of(DXGI_ERROR_DEVICE_REMOVED), VideoError::DeviceLost);
    assert_eq!(error_of(E_FAIL), VideoError::CannotPlay);
    assert_eq!(Fault::from(Error::from(DXGI_ERROR_DEVICE_REMOVED)).error, VideoError::DeviceLost);
}

#[test]
fn frames_keep_their_times_until_one_is_late() {
    let start = Instant::now();
    let step = Duration::from_millis(33);
    assert_eq!(due_at(None, step, start), start);
    assert_eq!(due_at(Some(start), step, start + Duration::from_millis(10)), start + step);
    assert_eq!(due_at(Some(start), step, start + Duration::from_millis(120)), start + step);
    let late = start + Duration::from_millis(140);
    assert_eq!(due_at(Some(start), step, late), late);
    assert_eq!(step_of(false, 1_000_000, (666_667, 333_333)), Duration::from_nanos(33_333_300));
    assert_eq!(step_of(true, 0, (9_000_000, 333_333)), Duration::from_nanos(33_333_300));
    assert_eq!(step_of(false, 10, (20, 0)), Duration::ZERO);
}

#[test]
fn the_device_trims_once_a_second_after_each_loop_point() {
    let start = Instant::now();
    let mut trim = LoopTrim::default();
    assert!(!trim.due(start + Duration::from_secs(5)));
    trim.looped(start);
    assert!(!trim.due(start + Duration::from_millis(270)));
    assert!(!trim.due(start + Duration::from_millis(999)));
    assert!(trim.due(start + Duration::from_secs(1)));
    assert!(!trim.due(start + Duration::from_secs(2)));
    trim.looped(start + Duration::from_secs(12));
    trim.looped(start + Duration::from_secs(13));
    assert!(!trim.due(start + Duration::from_millis(13_500)));
    assert!(trim.due(start + Duration::from_secs(14)));
}
