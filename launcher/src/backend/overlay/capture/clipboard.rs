// ------------ Copying Captures ------------
// Puts captures on the Windows clipboard as files, which Explorer and chat apps paste. A lone screenshot also goes on
// as a picture, and as its own PNG bytes when it is a PNG, for apps that paste images.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::backend::system::host::{self, App};
use crate::backend::{err_response, ok_response, system::fs_util};
use super::{capture_kind, inside_capture_dir, missing_response, Located};

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const DROP_HEADER: u32 = 20;
const OPEN_TRIES: usize = 10;
const OPEN_PAUSE: Duration = Duration::from_millis(20);

// ------------ The Formats ------------
// The file list is a DROPFILES header and the wide paths, each ending in a zero, with one more zero after the last.
// The picture is a bottom-up 24-bit DIB, each row padded to four bytes.

// Builds the clipboard file list Explorer pastes from the given paths.
fn drop_list(names: &[String]) -> Vec<u8> {
    let mut out = DROP_HEADER.to_le_bytes().to_vec();
    for field in [0i32, 0, 0, 1] {
        out.extend(field.to_le_bytes());
    }
    for unit in names.iter().flat_map(|name| name.encode_utf16().chain([0])).chain([0]) {
        out.extend(unit.to_le_bytes());
    }
    out
}

// Encodes the image as a bottom-up 24-bit DIB with rows padded to four bytes.
fn dib(image: &image::RgbImage) -> Vec<u8> {
    let (width, height) = image.dimensions();
    let row = width as usize * 3;
    let stride = (row + 3) & !3;
    let mut out = Vec::with_capacity(40 + stride * height as usize);
    out.extend(40u32.to_le_bytes());
    out.extend((width as i32).to_le_bytes());
    out.extend((height as i32).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(24u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(((stride * height as usize) as u32).to_le_bytes());
    out.extend([0u8; 16]);
    for line in image.as_raw().chunks_exact(row.max(1)).rev() {
        for pixel in line.chunks_exact(3) {
            out.extend([pixel[2], pixel[1], pixel[0]]);
        }
        out.resize(out.len() + stride - row, 0);
    }
    out
}

// Returns the id Windows gives a named clipboard format, or zero when it refuses.
fn registered(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

// Reads a screenshot as a DIB picture, adding its own bytes too when it is a PNG.
fn picture(path: &Path) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let bytes = std::fs::read(path).map_err(|e| fs_util::fmt_io("Could not read the screenshot", &e))?;
    let image = image::load_from_memory(&bytes).map_err(|e| format!("Could not read the screenshot: {e}"))?;
    let mut formats = vec![(CF_DIB, dib(&image.to_rgb8()))];
    let png = registered("PNG");
    if png != 0 && bytes.starts_with(b"\x89PNG") {
        formats.push((png, bytes));
    }
    Ok(formats)
}

// ------------ The Clipboard ------------
// The clipboard is opened with a few short retries while another app holds it, emptied, and given every format; a
// block Windows does not take is freed again.

// Hands one format's bytes to the open clipboard, freeing the block if Windows refuses it.
fn give(format: u32, bytes: &[u8]) -> bool {
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) };
    if global.is_null() {
        return false;
    }
    let held = unsafe { GlobalLock(global) } as *mut u8;
    if held.is_null() {
        unsafe { GlobalFree(global) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), held, bytes.len());
        GlobalUnlock(global);
    }
    let given = !unsafe { SetClipboardData(format, global) }.is_null();
    if !given {
        unsafe { GlobalFree(global) };
    }
    given
}

// Opens the clipboard with a few short retries, empties it and puts every format on it.
fn hand_over(formats: &[(u32, Vec<u8>)]) -> Result<(), String> {
    let opened = (0..OPEN_TRIES).any(|attempt| {
        if attempt > 0 {
            std::thread::sleep(OPEN_PAUSE);
        }
        unsafe { OpenClipboard(std::ptr::null_mut()) != 0 }
    });
    if !opened {
        return Err("Another app is using the clipboard. Try again in a moment.".to_string());
    }
    let placed = unsafe { EmptyClipboard() != 0 } && formats.iter().all(|(format, bytes)| give(*format, bytes));
    unsafe { CloseClipboard() };
    placed.then_some(()).ok_or_else(|| "Windows would not take the copy.".to_string())
}

// Puts the files on the clipboard, adding the picture when it is a single screenshot.
fn place(files: &[PathBuf]) -> Result<(), String> {
    let names: Vec<String> = files.iter().map(|path| fs_util::plain_path(path)).collect();
    let mut formats = vec![(CF_HDROP, drop_list(&names))];
    if let [one] = files {
        if capture_kind(one) == Some("screenshot") {
            match picture(one) {
                Ok(picture) => formats.extend(picture),
                Err(e) => log::debug!("capture: copied {} as a file only: {e}", one.display()),
            }
        }
    }
    hand_over(&formats)
}

// Copies the given captures to the clipboard, refusing paths outside the captures folder.
pub(in crate::backend) async fn copy_captures(app: &App, args: &[Value]) -> Result<Value, String> {
    let given: Vec<&str> =
        args.first().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if given.is_empty() {
        return Ok(err_response("No file was given."));
    }
    let mut files = Vec::with_capacity(given.len());
    for raw in given {
        match inside_capture_dir(app, raw) {
            Some(Located::Present(path)) => files.push(path),
            Some(Located::Missing(_)) => return Ok(missing_response(app, raw)),
            None => return Ok(err_response("That file is not in the captures folder.")),
        }
    }
    let placed = host::spawn_blocking(move || place(&files)).await.map_err(|e| format!("the copy task failed: {e}"))?;
    Ok(placed.map_or_else(err_response, |()| ok_response()))
}

// ------------ Tests ------------
// The file list's header and double ending, and a picture's rows bottom-up in BGR and padded. The real clipboard is
// the user's, so no test touches it.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_list_is_wide_and_ends_twice() {
        let list = drop_list(&[r"C:\a.png".to_string(), "b".to_string()]);
        assert_eq!(&list[..4], &20u32.to_le_bytes());
        assert_eq!(&list[16..20], &1i32.to_le_bytes());
        let units: Vec<u16> = list[20..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let want: Vec<u16> = r"C:\a.png".encode_utf16().chain([0]).chain("b".encode_utf16()).chain([0, 0]).collect();
        assert_eq!(units, want);
    }

    #[test]
    fn a_picture_is_bottom_up_bgr_with_padded_rows() {
        let mut image = image::RgbImage::new(1, 2);
        image.put_pixel(0, 0, image::Rgb([1, 2, 3]));
        image.put_pixel(0, 1, image::Rgb([4, 5, 6]));
        let out = dib(&image);
        assert_eq!(&out[..4], &40u32.to_le_bytes());
        assert_eq!((&out[4..8], &out[8..12]), (&1i32.to_le_bytes()[..], &2i32.to_le_bytes()[..]));
        assert_eq!(&out[14..16], &24u16.to_le_bytes());
        assert_eq!(&out[40..], &[6, 5, 4, 0, 3, 2, 1, 0]);
    }
}
