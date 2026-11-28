// ------------ Dropped Files ------------
// The drop target a window registers so files dragged in from Explorer reach its views: files held over the window,
// then dropped or taken away, each told to the views as `Event::Files` through a posted job.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, OleInitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows_core::{implement, Ref, Result};

use crate::event::Event;
use crate::surface::{self, WindowEvent};
use crate::thread::{Poster, Ui};
use crate::window::{self, WindowId};

const EVERY_FILE: u32 = u32::MAX;

// ------------ Registering ------------
// OLE is started once on the UI thread, and each window holds at most one target. A window lets its target go
// before it closes, and every target goes when the thread ends.

#[derive(Default)]
struct Targets {
    started: Option<bool>,
    held: Vec<(WindowId, isize)>,
}

// Registers a window as a drop target, starting OLE once on first use and doing nothing twice.
pub(crate) fn register(ui: &mut Ui, window: WindowId) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    let poster = ui.poster();
    let targets = ui.slot::<Targets>();
    if targets.held.iter().any(|(held, _)| *held == window) {
        return;
    }
    let started = *targets.started.get_or_insert_with(|| match unsafe { OleInitialize(None) } {
        Ok(()) => true,
        Err(error) => {
            log::error!("OLE could not be started on the native UI thread, so files cannot be dropped: {error}");
            false
        }
    });
    if !started {
        return;
    }
    let (paths, last) = (RefCell::new(Vec::new()), Cell::new(None));
    let target: IDropTarget = Target { poster, window, hwnd, paths, last }.into();
    match unsafe { RegisterDragDrop(HWND(hwnd as _), &target) } {
        Ok(()) => targets.held.push((window, hwnd)),
        Err(error) => log::error!("A native window could not take dropped files: {error}"),
    }
    ui.on_quit(revoke_all);
}

// Lets a window's drop target go before the window closes.
pub(crate) fn revoke(ui: &mut Ui, window: WindowId) {
    let targets = ui.slot::<Targets>();
    let Some(at) = targets.held.iter().position(|(held, _)| *held == window) else {
        return;
    };
    let (_, hwnd) = targets.held.remove(at);
    let _ = unsafe { RevokeDragDrop(HWND(hwnd as _)) };
}

// Lets every window's drop target go when the UI thread ends.
fn revoke_all(ui: &mut Ui) {
    for (_, hwnd) in std::mem::take(&mut ui.slot::<Targets>().held) {
        let _ = unsafe { RevokeDragDrop(HWND(hwnd as _)) };
    }
}

// ------------ The Target ------------
// What OLE calls while files are dragged over the window: the paths are read once when they come in, the copy
// effect is offered only while there are paths, and the place is the window's client point in physical px.

#[implement(IDropTarget)]
struct Target {
    poster: Poster,
    window: WindowId,
    hwnd: isize,
    paths: RefCell<Vec<PathBuf>>,
    last: Cell<Option<(i32, i32)>>,
}

impl Target {
    // Posts a files event to the window's views at the client point in CSS px.
    fn tell(&self, over: bool, paths: Vec<PathBuf>, point: Option<&POINTL>) {
        let mut at = point.map_or(POINT::default(), |point| POINT { x: point.x, y: point.y });
        if point.is_some() {
            let _ = unsafe { ScreenToClient(HWND(self.hwnd as _), &mut at) };
        }
        let window = self.window;
        self.poster.post(move |ui| {
            let scale = window::scale(ui, window).max(f32::MIN_POSITIVE);
            let (x, y) = (at.x as f32 / scale, at.y as f32 / scale);
            surface::deliver(ui, window, WindowEvent::Input(Event::Files { over, paths, x, y }));
            ui.mark();
        });
    }

    // Offers the copy effect while files are held over the window, else no effect.
    fn offer(&self, effect: *mut DROPEFFECT) {
        let offered = if self.paths.borrow().is_empty() { DROPEFFECT_NONE } else { DROPEFFECT_COPY };
        if let Some(effect) = unsafe { effect.as_mut() } {
            *effect = offered;
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    // Reads the paths coming in and tells the views files are held over the window.
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = data.as_ref().map(paths).unwrap_or_default();
        *self.paths.borrow_mut() = paths.clone();
        self.last.set(Some((point.x, point.y)));
        self.offer(effect);
        if !paths.is_empty() {
            self.tell(true, paths, Some(point));
        }
        Ok(())
    }

    // Tells the views where the held files are, only when the point has moved.
    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.offer(effect);
        let paths = self.paths.borrow().clone();
        if !paths.is_empty() && self.last.replace(Some((point.x, point.y))) != Some((point.x, point.y)) {
            self.tell(true, paths, Some(point));
        }
        Ok(())
    }

    // Tells the views the held files were taken away.
    fn DragLeave(&self) -> Result<()> {
        if !std::mem::take(&mut *self.paths.borrow_mut()).is_empty() {
            self.tell(false, Vec::new(), None);
        }
        Ok(())
    }

    // Tells the views the files were dropped, with their paths and the drop point.
    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let paths = data.as_ref().map(paths).unwrap_or_default();
        *self.paths.borrow_mut() = paths.clone();
        self.offer(effect);
        self.paths.borrow_mut().clear();
        self.tell(false, paths, Some(point));
        Ok(())
    }
}

// Reads the file paths a drag carries, or none when it carries no files.
fn paths(data: &IDataObject) -> Vec<PathBuf> {
    let asked = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut medium) = (unsafe { data.GetData(&asked) }) else {
        return Vec::new();
    };
    let drop = HDROP(unsafe { medium.u.hGlobal }.0);
    let count = unsafe { DragQueryFileW(drop, EVERY_FILE, None) };
    let mut found = Vec::with_capacity(count as usize);
    for index in 0..count {
        let length = unsafe { DragQueryFileW(drop, index, None) } as usize;
        let mut name = vec![0u16; length + 1];
        let copied = unsafe { DragQueryFileW(drop, index, Some(&mut name)) } as usize;
        name.truncate(copied.min(length));
        if !name.is_empty() {
            found.push(PathBuf::from(String::from_utf16_lossy(&name)));
        }
    }
    unsafe { ReleaseStgMedium(&mut medium) };
    found
}
