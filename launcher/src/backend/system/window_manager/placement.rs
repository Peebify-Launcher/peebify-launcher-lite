// ------------ Window Placement ------------
// Keeps the window on a real monitor, fits it to the work area, and picks an interface zoom for the monitor it lands on.
// The monitors come from Windows in physical pixels, each with its effective display scale.

use serde_json::Value;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
};

use super::DRAG_STRIP_LOGICAL;

const BASE_DPI: f64 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bounds {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

impl Bounds {
    // Returns the bounds multiplied by a display scale, turning logical pixels into physical ones.
    fn scaled(self, scale: f64) -> Bounds {
        Bounds {
            x: self.x * scale,
            y: self.y * scale,
            w: self.w * scale,
            h: self.h * scale,
        }
    }

    // Returns the area two rectangles share, or zero when they do not touch.
    fn overlap(self, other: Bounds) -> f64 {
        let w = (self.x + self.w).min(other.x + other.w) - self.x.max(other.x);
        let h = (self.y + self.h).min(other.y + other.h) - self.y.max(other.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }

    // Shrinks the bounds to fit the area if needed and slides them inside it, keeping their place if possible.
    fn clamped_into(self, area: Bounds) -> Bounds {
        let w = self.w.min(area.w);
        let h = self.h.min(area.h);
        Bounds {
            x: self.x.clamp(area.x, area.x + area.w - w),
            y: self.y.clamp(area.y, area.y + area.h - h),
            w,
            h,
        }
    }

    // Shrinks the bounds to fit the area if needed and centres them in it.
    fn centered_in(self, area: Bounds) -> Bounds {
        let w = self.w.min(area.w);
        let h = self.h.min(area.h);
        Bounds {
            x: area.x + (area.w - w) / 2.0,
            y: area.y + (area.h - h) / 2.0,
            w,
            h,
        }
    }

    // Returns the centre point of the bounds.
    pub(super) fn centre(self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    // Converts a Windows rectangle into bounds.
    fn of(rect: RECT) -> Bounds {
        let (x, y) = (f64::from(rect.left), f64::from(rect.top));
        Bounds { x, y, w: f64::from(rect.right) - x, h: f64::from(rect.bottom) - y }
    }
}

// Picks the work area the saved bounds overlap most at its scale, or nothing when they are off every one.
fn landing_area(saved: Bounds, work_areas: &[(Bounds, f64)]) -> Option<(Bounds, f64)> {
    work_areas
        .iter()
        .map(|&(area, scale)| (saved.scaled(scale).overlap(area), area, scale))
        .filter(|(overlap, _, _)| *overlap > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, area, scale)| (area, scale))
}

// Places saved bounds on the monitor they land on, or centres them on the fallback and says it did.
fn place_saved_bounds(
    saved: Bounds,
    work_areas: &[(Bounds, f64)],
    fallback: Option<(Bounds, f64)>,
) -> Option<(Bounds, bool)> {
    if let Some((area, scale)) = landing_area(saved, work_areas) {
        return Some((saved.scaled(scale).clamped_into(area), false));
    }
    let (area, scale) = fallback?;
    Some((saved.scaled(scale).centered_in(area), true))
}

// ------------ Monitors ------------
// Each monitor's whole rectangle, its work area and its scale; the primary one, the one nearest a point, and all.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Screen {
    pub(super) full: Bounds,
    pub(super) work: Bounds,
    pub(super) scale: f64,
}

const NO_RECT: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

// Reads a monitor's whole rectangle, work area and effective display scale, or nothing for a bad monitor.
fn screen_of(monitor: HMONITOR) -> Option<Screen> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: NO_RECT,
        rcWork: NO_RECT,
        dwFlags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    let read = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = if read == 0 && dpi_x > 0 { f64::from(dpi_x) / BASE_DPI } else { 1.0 };
    Some(Screen { full: Bounds::of(info.rcMonitor), work: Bounds::of(info.rcWork), scale })
}

// Returns a monitor's work area and display scale.
pub(super) fn work_area_of(monitor: HMONITOR) -> Option<(Bounds, f64)> {
    screen_of(monitor).map(|screen| (screen.work, screen.scale))
}

// Collects each monitor Windows lists into the vector it was handed and keeps the listing going.
unsafe extern "system" fn gather(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> i32 {
    let found = unsafe { &mut *(found as *mut Vec<HMONITOR>) };
    found.push(monitor);
    1
}

// Lists every connected monitor with its rectangle, work area and scale.
pub(super) fn screens() -> Vec<Screen> {
    let mut found: Vec<HMONITOR> = Vec::new();
    let listed = unsafe {
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(gather), &mut found as *mut Vec<HMONITOR> as LPARAM)
    };
    if listed == 0 {
        log::warn!("display: could not list the monitors");
    }
    found.into_iter().filter_map(screen_of).collect()
}

// Lists the work area and scale of every connected monitor.
pub(super) fn monitors() -> Vec<(Bounds, f64)> {
    screens().into_iter().map(|screen| (screen.work, screen.scale)).collect()
}

// Returns the primary monitor's work area and scale.
pub(super) fn primary() -> Option<(Bounds, f64)> {
    work_area_of(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

// Returns the work area and scale of the monitor nearest a point.
pub(super) fn monitor_at(point: (f64, f64)) -> Option<(Bounds, f64)> {
    let point = POINT { x: point.0.round() as i32, y: point.1.round() as i32 };
    work_area_of(unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) })
}

// Places saved bounds on the current monitors, falling back to the primary one when they land on none.
pub(super) fn place_on_monitors(saved: Bounds) -> Option<(Bounds, bool)> {
    let areas = monitors();
    let fallback = primary().or_else(|| areas.first().copied());
    place_saved_bounds(saved, &areas, fallback)
}

// ------------ The Window ------------
// Its outer rectangle, moving it, and pulling its title strip back onto a monitor when it is off every one.

// Returns a window's outer rectangle, or nothing when Windows cannot read it.
pub(super) fn window_rect(hwnd: HWND) -> Option<Bounds> {
    let mut area = NO_RECT;
    if unsafe { GetWindowRect(hwnd, &mut area) } == 0 {
        return None;
    }
    Some(Bounds::of(area))
}

// Moves and resizes a window without activating it or changing its stacking order.
pub(super) fn set_bounds(hwnd: HWND, bounds: Bounds) {
    let (x, y, w, h) =
        (bounds.x.round() as i32, bounds.y.round() as i32, bounds.w.round() as i32, bounds.h.round() as i32);
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
}

// Tells whether the window's top drag strip overlaps any monitor's work area.
fn drag_strip_visible(window: Bounds, areas: &[Bounds], strip: f64) -> bool {
    let top = Bounds {
        h: window.h.min(strip),
        ..window
    };
    areas.iter().any(|area| top.overlap(*area) > 0.0)
}

// Centres a restored window on the primary monitor when its title strip is off every monitor.
pub(super) fn bring_on_screen(hwnd: HWND) {
    if unsafe { IsIconic(hwnd) } != 0 || unsafe { IsZoomed(hwnd) } != 0 {
        return;
    }
    let Some(window) = window_rect(hwnd) else {
        return;
    };
    let areas: Vec<Bounds> = monitors().into_iter().map(|(area, _)| area).collect();
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi > 0 { f64::from(dpi) / BASE_DPI } else { 1.0 };
    if areas.is_empty() || drag_strip_visible(window, &areas, DRAG_STRIP_LOGICAL * scale) {
        return;
    }
    let fallback = primary().map(|(area, _)| (area, 1.0)).or_else(|| areas.first().map(|&area| (area, 1.0)));
    let Some((placed, _)) = place_saved_bounds(window, &[], fallback) else {
        return;
    };
    log::info!(
        "display: the window title strip is off every monitor, moving the window to {},{}",
        placed.x,
        placed.y
    );
    set_bounds(hwnd, placed);
}

// ------------ Interface Zoom ------------
// The zoom that fits the design size into the work area, times the user's Interface size, kept above the minimum.

const MIN_WINDOW_LOGICAL: (f64, f64) = (940.0, 560.0);
const WORK_AREA_FILL: f64 = 0.92;

pub(super) const DESIGN_SIZE_LOGICAL: (f64, f64) = (1280.0, 720.0);
const SCREEN_SHARE: f64 = 0.5;
const UI_ZOOM_RANGE: (f64, f64) = (0.75, 1.5);
const UI_ZOOM_STEPS: f64 = 20.0;

// Returns the automatic zoom that fits the design size to half the width and most of the height, in steps.
fn ui_zoom(area: Bounds, scale: f64) -> f64 {
    let (design_w, design_h) = DESIGN_SIZE_LOGICAL;
    let by_width = area.w / scale * SCREEN_SHARE / design_w;
    let by_height = area.h / scale * WORK_AREA_FILL / design_h;
    let zoom = (by_width.min(by_height) * UI_ZOOM_STEPS).round() / UI_ZOOM_STEPS;
    zoom.clamp(UI_ZOOM_RANGE.0, UI_ZOOM_RANGE.1)
}

const UI_SCALE_RANGE: (f64, f64) = (0.5, 2.0);

// Reads the Interface size percent setting as a factor, giving 1 for anything missing or invalid.
pub(super) fn parse_ui_scale(value: &Value) -> f64 {
    let percent = match value {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    percent
        .filter(|p| p.is_finite() && *p > 0.0)
        .map_or(1.0, |p| (p / 100.0).clamp(UI_SCALE_RANGE.0, UI_SCALE_RANGE.1))
}

// Multiplies the automatic zoom by the user's Interface size, rounded to hundredths.
fn scaled_zoom(auto: f64, user: f64) -> f64 {
    (auto * user * 100.0).round() / 100.0
}

// Returns a monitor's interface zoom, letting a bigger Interface size grow only while the minimum fits.
pub(super) fn interface_zoom(area: Bounds, scale: f64, user: f64) -> f64 {
    let auto = ui_zoom(area, scale);
    let zoom = scaled_zoom(auto, user);
    if zoom <= auto {
        return zoom;
    }
    let (min_w, min_h) = MIN_WINDOW_LOGICAL;
    let fits = (area.w / scale / min_w).min(area.h / scale / min_h);
    zoom.min((fits * 100.0).floor() / 100.0).max(auto)
}

// Returns the interface zoom for the monitor the saved window will land on, else the primary one.
pub(super) fn zoom_for_landing_monitor(saved: Option<Bounds>, user: f64) -> f64 {
    let areas = monitors();
    let primary = primary().or_else(|| areas.first().copied());
    saved
        .and_then(|saved| landing_area(saved, &areas))
        .or(primary)
        .map_or(user, |(area, scale)| interface_zoom(area, scale, user))
}

// ------------ Fitting ------------
// A window bigger than its monitor's work area shrinks to 92 % of it, never below the minimum, and is centred.

// Shrinks a window larger than the work area to 92 percent of it, never below the minimum, and centres it.
fn fitted_into(window: Bounds, area: Bounds, scale: f64, zoom: f64) -> Option<Bounds> {
    if window.w <= area.w && window.h <= area.h {
        return None;
    }
    let (min_w, min_h) = (MIN_WINDOW_LOGICAL.0 * zoom, MIN_WINDOW_LOGICAL.1 * zoom);
    let w = window
        .w
        .min((area.w * WORK_AREA_FILL).floor())
        .max((min_w * scale).min(area.w));
    let h = window
        .h
        .min((area.h * WORK_AREA_FILL).floor())
        .max((min_h * scale).min(area.h));
    Some(Bounds { w, h, ..window }.centered_in(area))
}

// Fits the window to the work area of the monitor it sits on, or returns nothing when it already fits.
pub(super) fn fit_to_work_area(window: Bounds, zoom: f64) -> Option<Bounds> {
    let (area, scale) = monitor_at(window.centre()).or_else(primary)?;
    let fitted = fitted_into(window, area, scale, zoom)?;
    log::info!(
        "display: window {}x{} does not fit the work area {}x{}, resizing to {}x{}",
        window.w,
        window.h,
        area.w,
        area.h,
        fitted.w,
        fitted.h
    );
    Some(fitted)
}

// ------------ Window Placement Tests ------------
// Covers window placement, the minimum window size, fitting and the interface zoom, and that the monitor reads answer
// the way the placement needs on whatever desktop the tests run on.
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Bounds {
        Bounds { x, y, w, h }
    }

    #[test]
    fn saved_bounds_on_a_monitor_are_kept() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(100.0, 80.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(100.0, 80.0, 1280.0, 720.0), false)));
    }

    #[test]
    fn saved_bounds_hanging_off_the_edge_are_pulled_in() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(1800.0, 900.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(640.0, 320.0, 1280.0, 720.0), false)));
    }

    #[test]
    fn saved_bounds_larger_than_the_monitor_shrink_to_fit() {
        let areas = [(rect(0.0, 0.0, 1366.0, 728.0), 1.0)];
        let placed = place_saved_bounds(rect(10.0, 10.0, 1920.0, 1080.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(0.0, 0.0, 1366.0, 728.0), false)));
    }

    #[test]
    fn saved_bounds_on_a_disconnected_monitor_are_centered_on_the_primary() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(-2400.0, 100.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(320.0, 160.0, 1280.0, 720.0), true)));
    }

    #[test]
    fn saved_bounds_use_the_scale_of_the_monitor_they_land_on() {
        let areas = [
            (rect(0.0, 0.0, 1920.0, 1040.0), 1.0),
            (rect(1920.0, 0.0, 3840.0, 2080.0), 2.0),
        ];
        let placed = place_saved_bounds(rect(1200.0, 100.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(2400.0, 200.0, 2560.0, 1440.0), false)));
    }

    #[test]
    fn no_monitors_means_no_placement() {
        assert_eq!(place_saved_bounds(rect(0.0, 0.0, 1280.0, 720.0), &[], None), None);
    }

    #[test]
    fn interface_size_multiplies_the_automatic_zoom() {
        assert_eq!(parse_ui_scale(&json!("100")), 1.0);
        assert_eq!(parse_ui_scale(&json!("125")), 1.25);
        assert_eq!(parse_ui_scale(&json!("900")), UI_SCALE_RANGE.1);
        assert_eq!(parse_ui_scale(&json!("junk")), 1.0);
        assert_eq!(parse_ui_scale(&Value::Null), 1.0);
        assert_eq!(scaled_zoom(1.15, 1.25), 1.44);
    }

    #[test]
    fn a_bigger_interface_size_still_fits_the_minimum_window() {
        let desktop = rect(0.0, 0.0, 2560.0, 1400.0);
        assert_eq!(interface_zoom(desktop, 1.0, 1.25), 1.25);
        let laptop = rect(0.0, 0.0, 1366.0, 728.0);
        assert_eq!(interface_zoom(laptop, 1.0, 0.8), 0.6);
        assert_eq!(interface_zoom(laptop, 1.0, 2.0), 1.3);
        let tiny = rect(0.0, 0.0, 640.0, 400.0);
        assert_eq!(interface_zoom(tiny, 1.0, 1.5), ui_zoom(tiny, 1.0));
    }

    #[test]
    fn minimum_window_size_matches_the_config() {
        assert_eq!(MIN_WINDOW_LOGICAL, (940.0, 560.0));
        let (w, h) = crate::views::MIN_SIZE;
        assert_eq!((f64::from(w), f64::from(h)), MIN_WINDOW_LOGICAL);
    }

    #[test]
    fn a_window_that_fits_the_work_area_is_left_alone() {
        let area = rect(0.0, 0.0, 1920.0, 1040.0);
        assert_eq!(fitted_into(rect(320.0, 160.0, 1280.0, 720.0), area, 1.0, 1.0), None);
    }

    #[test]
    fn the_default_window_at_150_percent_shrinks_and_centers() {
        let area = rect(0.0, 0.0, 1920.0, 1000.0);
        let fitted = fitted_into(rect(0.0, -40.0, 1920.0, 1080.0), area, 1.5, 1.0);
        assert_eq!(fitted, Some(rect(77.0, 40.0, 1766.0, 920.0)));
    }

    #[test]
    fn the_fitted_window_never_drops_below_the_minimum_size() {
        let area = rect(0.0, 0.0, 1920.0, 1032.0);
        let fitted = fitted_into(rect(-160.0, -114.0, 2240.0, 1260.0), area, 1.75, 1.0);
        assert_eq!(fitted, Some(rect(77.0, 26.0, 1766.0, 980.0)));
    }

    #[test]
    fn a_window_whose_title_strip_is_on_a_monitor_stays_put() {
        let areas = [rect(0.0, 0.0, 1920.0, 1040.0)];
        assert!(drag_strip_visible(rect(1800.0, 1000.0, 1280.0, 720.0), &areas, 32.0));
        assert!(drag_strip_visible(rect(-1200.0, 10.0, 1280.0, 720.0), &areas, 32.0));
    }

    #[test]
    fn a_window_whose_title_strip_is_off_every_monitor_is_detected() {
        let areas = [rect(0.0, 0.0, 1920.0, 1040.0), rect(1920.0, 0.0, 1920.0, 1040.0)];
        assert!(!drag_strip_visible(rect(-2400.0, 100.0, 1280.0, 720.0), &areas, 32.0));
        assert!(!drag_strip_visible(rect(200.0, -600.0, 1280.0, 620.0), &areas, 48.0));
        assert!(!drag_strip_visible(rect(200.0, 100.0, 1280.0, 720.0), &[], 32.0));
    }

    #[test]
    fn a_work_area_below_the_minimum_is_filled() {
        let area = rect(0.0, 0.0, 1920.0, 1032.0);
        let fitted = fitted_into(rect(-320.0, -204.0, 2560.0, 1440.0), area, 2.0, 1.0);
        assert_eq!(fitted, Some(rect(20.0, 0.0, 1880.0, 1032.0)));
    }

    #[test]
    fn a_4k_desktop_at_150_percent_keeps_the_designed_size() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.5), 1.0);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 2560.0, 1392.0), 1.0), 1.0);
    }

    #[test]
    fn a_1080p_desktop_zooms_the_interface_out() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1040.0), 1.0), 0.75);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1032.0), 1.25), 0.75);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1032.0), 1.5), 0.75);
    }

    #[test]
    fn large_desktops_zoom_the_interface_in_up_to_the_limit() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.25), 1.2);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.0), 1.5);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 7680.0, 4280.0), 1.0), 1.5);
    }

    #[test]
    fn a_short_desktop_zooms_by_its_height() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 1040.0), 1.0), 1.35);
    }

    #[test]
    fn the_zoom_follows_the_monitor_the_saved_window_lands_on() {
        let areas = [
            (rect(0.0, 0.0, 1920.0, 1040.0), 1.0),
            (rect(1920.0, 0.0, 3840.0, 2088.0), 1.5),
        ];
        let on_4k = landing_area(rect(1400.0, 100.0, 1280.0, 720.0), &areas).unwrap();
        assert_eq!(ui_zoom(on_4k.0, on_4k.1), 1.0);
        let on_1080p = landing_area(rect(100.0, 100.0, 1280.0, 720.0), &areas).unwrap();
        assert_eq!(ui_zoom(on_1080p.0, on_1080p.1), 0.75);
    }

    #[test]
    fn the_monitor_reads_give_work_areas_inside_their_monitors() {
        for screen in screens() {
            assert!(screen.scale > 0.0);
            assert!(screen.work.w > 0.0 && screen.work.h > 0.0);
            assert!(screen.work.overlap(screen.full) > 0.0);
        }
        if let Some(primary) = primary() {
            assert!(monitors().contains(&primary));
            assert_eq!(monitor_at(primary.0.centre()), Some(primary));
        }
        assert!(work_area_of(std::ptr::null_mut()).is_none());
    }
}
