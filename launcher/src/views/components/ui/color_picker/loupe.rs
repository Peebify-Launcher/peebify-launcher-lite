// ------------ Loupe ------------
// The eyedropper's magnifier: the 11 by 11 screen pixels around the pointer, each an 8 px cell in a round frame
// beside the pointer, the middle one outlined. It never takes the pointer and sits clear of the pixels it reads.

use peebify_ui::event::{Hit, Input, LayerId};
use peebify_ui::layer::{self, Dismiss, Place};
use peebify_ui::look::{Border, BoxLook, Clip, Content, Corners, Dim, Edges, Fill, Position, Sides, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::{Color, Rect};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::views::theme::{black, white, SHADOW_LG, Z_TOOLTIP};

const GRID: usize = 11;
const CELL: f32 = 8.0;
const SIDE: f32 = GRID as f32 * CELL;
const AWAY: f32 = 16.0;
const EDGE: f32 = 8.0;

// Returns an absolutely placed square style at the given spot and size.
fn absolute(x: f32, y: f32, size: f32) -> Style {
    let inset = Edges { top: Dim::Px(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(x) };
    Style { position: Position::Absolute, inset, size: (Dim::Px(size), Dim::Px(size)), ..Style::default() }
}

// Returns a solid border on all sides with the given width and colour.
fn line(width: f32, color: Color) -> Option<Border> {
    Some(Border { width, color, sides: Sides::all(), dashed: false })
}

// Returns the box of one loupe cell filled with a pixel's colour.
fn cell_look(color: Color) -> BoxLook {
    BoxLook { fill: Fill::Solid(color), ..BoxLook::default() }
}

// Places the loupe beside the pointer, clear of the pixels it reads and inside the window.
fn spot(pointer: (f32, f32), window: (f32, f32)) -> Rect {
    let around = Rect { x: pointer.0 - AWAY, y: pointer.1 - AWAY, w: 2.0 * AWAY, h: 2.0 * AWAY };
    layer::anchor(around, (SIDE, SIDE), window, Place::Cursor, EDGE).0
}

// Turns a captured screen pixel into an opaque colour.
fn pixel_color(pixel: u32) -> Color {
    Color { r: (pixel >> 16) as u8, g: (pixel >> 8) as u8, b: pixel as u8, a: 1.0 }
}

// Copies the 11 by 11 screen pixels around the pointer, or nothing when the copy fails.
fn grab() -> Option<Vec<Color>> {
    let side = GRID as i32;
    let mut bits = vec![0u32; GRID * GRID];
    let mut at = POINT { x: 0, y: 0 };
    let read = unsafe {
        if GetCursorPos(&mut at) == 0 {
            return None;
        }
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, side, side);
        let mut read = 0;
        if !memory.is_null() && !bitmap.is_null() {
            let old = SelectObject(memory, bitmap);
            let copied = BitBlt(memory, 0, 0, side, side, screen, at.x - side / 2, at.y - side / 2, SRCCOPY) != 0;
            SelectObject(memory, old);
            if copied {
                let header = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: side,
                    biHeight: -side,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..BITMAPINFOHEADER::default()
                };
                let mut info = BITMAPINFO { bmiHeader: header, ..BITMAPINFO::default() };
                let lines = side as u32;
                read = GetDIBits(memory, bitmap, 0, lines, bits.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !memory.is_null() {
            DeleteDC(memory);
        }
        ReleaseDC(std::ptr::null_mut(), screen);
        read
    };
    (read == side).then(|| bits.into_iter().map(pixel_color).collect())
}

// ------------ The Magnifier ------------
// Opened in its own layer at the tooltip level when picking starts, moved and refilled on every pointer move, and
// closed when picking stops.

pub struct Loupe {
    layer: LayerId,
    frame: NodeId,
    cells: Vec<NodeId>,
}

impl Loupe {
    // Opens the loupe in its own layer at the tooltip level, out of sight until it follows.
    pub fn open(scene: &mut Scene, client: Rect) -> Loupe {
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss::default());
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let round = Corners::all(SIDE / 2.0);
        let shadows = SHADOW_LG.to_vec();
        let look = BoxLook { fill: Fill::Solid(black(1.0)), radius: round, shadows, ..BoxLook::default() };
        let frame = scene.add(group, Content::Box(look));
        scene.set_style(frame, absolute(-SIDE - 2.0 * EDGE, -SIDE - 2.0 * EDGE, SIDE));
        scene.set_clip(frame, Clip::Rounded(round));
        let mut cells = Vec::with_capacity(GRID * GRID);
        for at in 0..GRID * GRID {
            let cell = scene.add(frame, Content::Box(cell_look(black(1.0))));
            scene.set_style(cell, absolute((at % GRID) as f32 * CELL, (at / GRID) as f32 * CELL, CELL));
            cells.push(cell);
        }
        let middle = (GRID / 2) as f32 * CELL;
        let outline = BoxLook { border: line(1.0, white(1.0)), ..BoxLook::default() };
        let mark = scene.add(frame, Content::Box(outline));
        scene.set_style(mark, absolute(middle, middle, CELL));
        let rim = BoxLook { border: line(2.0, white(0.9)), radius: round, ..BoxLook::default() };
        let rim = scene.add(frame, Content::Box(rim));
        scene.set_style(rim, absolute(0.0, 0.0, SIDE));
        Loupe { layer, frame, cells }
    }

    // Moves the loupe beside the pointer and refills its cells from the screen.
    pub fn follow(&mut self, scene: &mut Scene, pointer: (f32, f32), window: (f32, f32)) {
        let at = spot(pointer, window);
        scene.set_style(self.frame, absolute(at.x, at.y, SIDE));
        let Some(pixels) = grab() else {
            return;
        };
        for (cell, color) in self.cells.iter().zip(pixels) {
            scene.set_content(*cell, Content::Box(cell_look(color)));
        }
    }

    // Closes the loupe's layer.
    pub fn close(self, scene: &mut Scene) {
        layer::close_layer(scene, self.layer);
    }
}

// ------------ Tests ------------
// The loupe sits below and right of the pointer, clear of the pixels it reads, and flips near the window's edge; a
// screen pixel reads red, green and blue from the high byte down.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_loupe_sits_clear_of_the_pointer_and_flips_near_the_edge() {
        assert_eq!(SIDE, 88.0);
        assert_eq!(spot((100.0, 100.0), (1000.0, 700.0)), Rect { x: 116.0, y: 116.0, w: 88.0, h: 88.0 });
        assert_eq!(spot((990.0, 690.0), (1000.0, 700.0)), Rect { x: 886.0, y: 586.0, w: 88.0, h: 88.0 });
    }

    #[test]
    fn a_screen_pixel_is_red_green_blue_from_the_high_byte_down() {
        assert_eq!(pixel_color(0x00ff8040), Color { r: 255, g: 128, b: 64, a: 1.0 });
        assert_eq!(pixel_color(0xff000000), Color { r: 0, g: 0, b: 0, a: 1.0 });
    }
}
