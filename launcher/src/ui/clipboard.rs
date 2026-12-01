// ------------ Clipboard ------------
// Plain Unicode text to and from the Windows clipboard, opened by the window that asks so the text it sets has an
// owner, and a field's cut, copy and paste with the menu that offers them.

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_INSERT};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, TrackPopupMenu, MF_GRAYED, MF_SEPARATOR, MF_STRING,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
};
use windows::core::PCWSTR;

use crate::event::Key;
use crate::field::{self, Editor, Rules};
use crate::input;
use crate::scene::{NodeId, Scene};
use crate::thread::Ui;
use crate::window::{self, WindowId};

// Returns the clipboard format number for Unicode text.
fn format() -> u32 {
    u32::from(CF_UNICODETEXT.0)
}

// Tells whether the clipboard holds text, without opening it.
pub(crate) fn has_text() -> bool {
    unsafe { IsClipboardFormatAvailable(format()) }.is_ok()
}

// Reads the clipboard's text through the given window, or none when it holds no text or is busy.
pub(crate) fn get(hwnd: isize) -> Option<String> {
    if !has_text() || unsafe { OpenClipboard(Some(HWND(hwnd as _))) }.is_err() {
        return None;
    }
    let read = unsafe { GetClipboardData(format()) }.ok().and_then(|handle| read(HGLOBAL(handle.0)));
    let _ = unsafe { CloseClipboard() };
    read
}

// Reads the text out of a clipboard memory block, stopping at its first zero.
fn read(global: HGLOBAL) -> Option<String> {
    let held = unsafe { GlobalLock(global) } as *const u16;
    if held.is_null() {
        return None;
    }
    let units = unsafe { std::slice::from_raw_parts(held, GlobalSize(global) / 2) };
    let text = String::from_utf16_lossy(until_end(units));
    let _ = unsafe { GlobalUnlock(global) };
    Some(text)
}

// Returns the text units up to the first zero, or all of them when there is none.
fn until_end(units: &[u16]) -> &[u16] {
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    &units[..end]
}

// Replaces the clipboard's contents with text owned by the given window and tells whether it worked.
pub(crate) fn set(hwnd: isize, text: &str) -> bool {
    if unsafe { OpenClipboard(Some(HWND(hwnd as _))) }.is_err() {
        return false;
    }
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let placed = unsafe { EmptyClipboard() }.is_ok() && place(&units);
    let _ = unsafe { CloseClipboard() };
    placed
}

// Copies text into a new memory block and hands it to the clipboard, freeing it on failure.
fn place(units: &[u16]) -> bool {
    let Ok(global) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) }) else {
        return false;
    };
    let held = unsafe { GlobalLock(global) } as *mut u16;
    if held.is_null() {
        let _ = unsafe { GlobalFree(Some(global)) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), held, units.len());
        let _ = GlobalUnlock(global);
    }
    let given = unsafe { SetClipboardData(format(), Some(HANDLE(global.0))) }.is_ok();
    if !given {
        let _ = unsafe { GlobalFree(Some(global)) };
    }
    given
}

// ------------ A Field's Cut, Copy And Paste ------------
// The clipboard keys and the menu a right click or the menu key opens on a field: cut, copy, paste and select all,
// never copying a masked value. The menu's words are the views' strings; until they are given, no menu opens.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuWords {
    pub cut: String,
    pub copy: String,
    pub paste: String,
    pub select_all: String,
}

// Gives the field menu its words, without which the menu never opens.
pub fn set_menu_words(ui: &mut Ui, words: MenuWords) {
    *ui.slot::<MenuWords>() = words;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Cut = 1,
    Copy,
    Paste,
    SelectAll,
}

const COMMANDS: [Command; 4] = [Command::Cut, Command::Copy, Command::Paste, Command::SelectAll];

// Handles the cut, copy and paste keys on a field and tells whether the key was one of them.
pub(crate) fn keys(scene: &mut Scene, node: NodeId, key: &Key, hwnd: Option<isize>, rules: Rules) -> bool {
    let (shift, ctrl) = (key.mods.shift, key.mods.ctrl && !key.mods.alt);
    let (insert, delete, letter) = (key.vk == VK_INSERT.0, key.vk == VK_DELETE.0, |at: u8| key.vk == u16::from(at));
    if ctrl && (letter(b'C') || insert) {
        copy(scene, node, hwnd, false, rules);
    } else if (ctrl && letter(b'X')) || (shift && delete) {
        copy(scene, node, hwnd, true, rules);
    } else if (ctrl && letter(b'V')) || (shift && insert) {
        paste(scene, node, hwnd, rules);
    } else {
        return false;
    }
    true
}

// Copies a field's selection to the clipboard and deletes it on cut, never copying a masked value.
pub(crate) fn copy(scene: &mut Scene, node: NodeId, hwnd: Option<isize>, cut: bool, rules: Rules) {
    let Some(hwnd) = hwnd.filter(|_| !rules.mask) else {
        return;
    };
    let picked = field::editing(scene, node, |editor| String::from_utf16_lossy(editor.selected())).unwrap_or_default();
    if picked.is_empty() || !set(hwnd, &picked) || !cut {
        return;
    }
    field::edit(scene, node, |editor| editor.insert(&[], rules));
}

// Inserts the clipboard's text into a field at the caret, under the field's rules.
pub(crate) fn paste(scene: &mut Scene, node: NodeId, hwnd: Option<isize>, rules: Rules) {
    let Some(text) = hwnd.and_then(get) else {
        return;
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    field::edit(scene, node, |editor| editor.insert(&units, rules));
}

// Opens the cut, copy, paste and select all menu at the cursor and carries out the choice.
pub(crate) fn menu(ui: &mut Ui, window: WindowId, scene: &mut Scene, node: NodeId) {
    let (Some(look), Some(hwnd)) = (field::look_of(scene, node), window::hwnd(ui, window)) else {
        return;
    };
    let words = ui.slot::<MenuWords>().clone();
    if words == MenuWords::default() {
        return;
    }
    let held = field::editing(scene, node, |editor| (!editor.selected().is_empty(), !editor.text.is_empty()));
    let (picked, filled) = held.unwrap_or_default();
    let copies = picked && !look.mask;
    let items = vec![
        (Command::Cut as u32, words.cut, copies),
        (Command::Copy as u32, words.copy, copies),
        (Command::Paste as u32, words.paste, has_text()),
        (0, String::new(), false),
        (Command::SelectAll as u32, words.select_all, filled),
    ];
    let rules = look.rules();
    ui.effect(
        move || popup(hwnd, &items),
        move |ui, chosen| {
            let Some(command) = COMMANDS.into_iter().find(|command| *command as u32 == chosen) else {
                return;
            };
            input::later(ui, window, move |_, scene| {
                match command {
                    Command::Cut => copy(scene, node, Some(hwnd), true, rules),
                    Command::Copy => copy(scene, node, Some(hwnd), false, rules),
                    Command::Paste => paste(scene, node, Some(hwnd), rules),
                    Command::SelectAll => {
                        field::editing(scene, node, Editor::select_all);
                    }
                }
                true
            });
        },
    );
}

// Shows a popup menu at the cursor and returns the chosen command, or zero when none.
fn popup(hwnd: isize, items: &[(u32, String, bool)]) -> u32 {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return 0;
    };
    for (id, label, on) in items {
        let wide: Vec<u16> = label.encode_utf16().chain([0]).collect();
        let added = if *id == 0 {
            unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
        } else {
            let state = if *on { MF_STRING } else { MF_STRING | MF_GRAYED };
            unsafe { AppendMenuW(menu, state, *id as usize, PCWSTR(wide.as_ptr())) }
        };
        if let Err(error) = added {
            log::warn!("A field's menu entry could not be added: {error}");
        }
    }
    let mut at = POINT::default();
    let flags = TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY;
    unsafe {
        let _ = GetCursorPos(&mut at);
        let picked = TrackPopupMenu(menu, flags, at.x, at.y, None, HWND(hwnd as _), None);
        let _ = DestroyMenu(menu);
        picked.0 as u32
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Clipboard Tests ------------
    // The text read from a clipboard block ends at its first zero. The real clipboard is the owner's, so no test
    // touches it.

    #[test]
    fn clipboard_text_ends_at_its_first_zero_or_its_block() {
        let held: Vec<u16> = "copied\0junk".encode_utf16().collect();
        assert_eq!(String::from_utf16_lossy(until_end(&held)), "copied");
        let full: Vec<u16> = "no end".encode_utf16().collect();
        assert_eq!(until_end(&full).len(), 6);
        assert!(until_end(&[]).is_empty());
    }
}
