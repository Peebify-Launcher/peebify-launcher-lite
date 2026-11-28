// ------------ Setup Window Kit ------------
// The shared egui look of the setup windows: Peebify colors, fonts, theme, window icon and the warm start.
// The install wizard, uninstall window and update splash all build on it.

pub mod motion;
pub mod splash;
pub mod uninstall;
pub mod wizard;

mod chrome;
mod progress;
mod widgets;

use eframe::egui::{self, Color32, CornerRadius, RichText};

use chrome::decode_wall;
use motion::{Curve, Spec};

pub use chrome::{
    close, close_button, cover_uv, drag_strip, gradient, hold_close, load_logo, minimize_button, scrim_color, split, wallpaper,
};
pub use progress::{
    action_row_split, bar_fraction, failure_actions, failure_page, friendly_error, next_event, open_log_folder, progress_block,
    run_window, spawn_engine, warnings_card, Copied, Failure, Pacer,
};
pub use widgets::{
    action_row, bullet_row, card, checkbox, danger_button, footer, hairline, link, meta_label, paragraph, primary_button,
    progress_bar, secondary_button, small_button, sub_note, text_field, wrapped_label, Tone,
};

const APP_ICON_ID: u16 = 32512;

const WALLPAPER_JPG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wall.jpg"));
const WALLPAPER_BLUR_JPG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wall-blur.jpg"));

pub mod text {
    pub const MICRO: f32 = 10.5;
    pub const XS: f32 = 11.0;
    pub const SM: f32 = 11.5;
    pub const MD: f32 = 12.5;
    pub const BASE: f32 = 13.0;
    pub const BODY: f32 = 13.5;
}

pub const WINDOW: [f32; 2] = [820.0, 540.0];

const RAIL_W: f32 = 312.0;
const RAIL_PAD_X: f32 = 26.0;
const RAIL_PAD_TOP: f32 = 30.0;
const RAIL_PAD_BOTTOM: f32 = 28.0;
const PANEL_PAD_X: f32 = 38.0;
const PANEL_PAD_TOP: f32 = 34.0;
const PANEL_PAD_BOTTOM: f32 = 30.0;

pub const BG: Color32 = Color32::from_rgb(0x0b, 0x0c, 0x14);
pub const TEXT: Color32 = Color32::from_rgb(0xe9, 0xe9, 0xed);
pub const NOTICE: Color32 = Color32::from_rgb(0xe8, 0xb4, 0x4c);
pub const DANGER: Color32 = Color32::from_rgb(0xe0, 0x65, 0x5f);
pub const DANGER_TEXT: Color32 = Color32::from_rgb(0xff, 0x9b, 0x95);
const PANEL_TINT: Color32 = Color32::from_rgb(0x0e, 0x0f, 0x18);
const INK: Color32 = Color32::from_rgb(0x12, 0x13, 0x1e);

const SEMIBOLD: &str = "peebify-semibold";

// Returns the text color at the given opacity.
pub fn tx(alpha: f32) -> Color32 {
    TEXT.gamma_multiply(alpha)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mood {
    pub brightness: f32,
    pub saturation: f32,
    pub dim: f32,
}

impl Mood {
    // Builds a mood from its brightness, saturation and dim levels.
    const fn new(brightness: f32, saturation: f32, dim: f32) -> Self {
        Self {
            brightness,
            saturation,
            dim,
        }
    }

    pub const CALM: Mood = Mood::new(1.0, 1.0, 0.0);
    pub const DONE: Mood = Mood::new(1.06, 1.1, 0.0);
    pub const FAILED: Mood = Mood::new(0.8, 0.35, 0.12);
    pub const UNINSTALL: Mood = Mood::new(0.9, 0.6, 0.06);
    pub const REMOVING: Mood = Mood::new(0.85, 0.5, 0.12);
    pub const REMOVED: Mood = Mood::new(0.85, 0.4, 0.14);

    // Returns this mood eased in over about a second from the one shown before.
    fn eased(self, ctx: &egui::Context) -> Self {
        let filter = Spec::new(1000, Curve::Out);
        let id = egui::Id::unique("peebify-mood");
        Self {
            brightness: motion::tween(ctx, id.with("b"), self.brightness, filter),
            saturation: motion::tween(ctx, id.with("s"), self.saturation, filter),
            dim: motion::tween(ctx, id.with("d"), self.dim, Spec::new(900, Curve::Out)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Step {
    Setup,
    Install,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Default)]
pub enum Badge {
    #[default]
    None,
    Done,
    Failed,
}

#[derive(Default)]
pub struct Rail<'a> {
    pub step: Option<Step>,
    pub progress: f32,
    pub error: bool,
    pub muted: bool,
    pub badge: Badge,
    pub logo: Option<&'a egui::TextureHandle>,
    pub identity: String,
}

// ------------ Window And Theme ------------
// Creating the borderless window, its icon, fonts and the dark theme.

// Returns a fixed size borderless window with the setup icon when it could be loaded.
pub fn viewport(size: [f32; 2]) -> egui::ViewportBuilder {
    let mut builder = egui::ViewportBuilder::default()
        .with_inner_size(size)
        .with_decorations(false)
        .with_transparent(false)
        .with_resizable(false);
    if let Some(icon) = load_icon() {
        builder = builder.with_icon(std::sync::Arc::new(icon));
    }
    builder
}

// Returns the backdrop color as the opaque clear color of the window.
pub fn clear_color() -> [f32; 4] {
    let [r, g, b, _] = BG.to_normalized_gamma_f32();
    [r, g, b, 1.0]
}

#[derive(Default)]
pub struct Chrome {
    applied: bool,
}

impl Chrome {
    // Styles setup's own windows once, trying again on later frames until it works.
    pub fn apply(&mut self) {
        if !self.applied {
            self.applied = crate::win::style_own_windows();
        }
    }
}

// Returns the decoded app icon pixels, read once from the exe, or empty when that failed.
fn logo_rgba() -> &'static (Vec<u8>, u32, u32) {
    static LOGO: std::sync::OnceLock<(Vec<u8>, u32, u32)> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        icon_png()
            .and_then(decode_rgba)
            .unwrap_or((Vec::new(), 0, 0))
    })
}

// Returns the largest image of the exe's app icon from its resources, if there is one.
fn icon_png() -> Option<&'static [u8]> {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{
        FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        LookupIconIdFromDirectoryEx, LR_DEFAULTCOLOR, RT_GROUP_ICON, RT_ICON,
    };
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let resource = |id: u16, kind: PCWSTR| -> Option<&'static [u8]> {
            let info = FindResourceW(Some(module), PCWSTR(id as usize as *const u16), kind);
            if info.is_invalid() {
                return None;
            }
            let data = LockResource(LoadResource(Some(module), info).ok()?);
            let len = SizeofResource(Some(module), info) as usize;
            (!data.is_null() && len > 0).then(|| std::slice::from_raw_parts(data.cast::<u8>(), len))
        };
        let group = resource(APP_ICON_ID, RT_GROUP_ICON)?;
        let id = LookupIconIdFromDirectoryEx(group.as_ptr(), true, 256, 256, LR_DEFAULTCOLOR);
        u16::try_from(id).ok().filter(|id| *id != 0).and_then(|id| resource(id, RT_ICON))
    }
}

// Decodes an image with Windows Imaging into RGBA pixels and its size.
fn decode_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(bytes))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &frame).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        rgba.GetSize(&mut w, &mut h).ok()?;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        rgba.CopyPixels(std::ptr::null(), w * 4, &mut buf).ok()?;
        Some((buf, w, h))
    }
}

// Returns the app icon as window icon data, or nothing when it could not be decoded.
fn load_icon() -> Option<egui::IconData> {
    let (rgba, width, height) = logo_rgba();
    if rgba.is_empty() {
        return None;
    }
    Some(egui::IconData {
        rgba: rgba.clone(),
        width: *width,
        height: *height,
    })
}

// ------------ Warm Start ------------
// Reading the two fonts and decoding the wallpapers takes a noticeable moment, so a thread starts on it before the
// window is created and the first frame takes the results. Anything it did not get is loaded the usual way.
const FONT_FILES: [&str; 2] = ["segoeui.ttf", "seguisb.ttf"];
const FALLBACK_FONT: &str = "arial.ttf";
const WALLS: [(&str, &[u8]); 2] = [("wall", WALLPAPER_JPG), ("wall-blur", WALLPAPER_BLUR_JPG)];

#[derive(Default)]
struct Warm {
    fonts: Vec<(&'static str, Vec<u8>)>,
    walls: Vec<(&'static str, egui::ColorImage, egui::ColorImage)>,
}

static WARMING: std::sync::Mutex<Option<std::thread::JoinHandle<Warm>>> = std::sync::Mutex::new(None);
static WARMED: std::sync::Mutex<Option<Warm>> = std::sync::Mutex::new(None);

// Starts a thread that reads the fonts and decodes the wallpapers before the window opens.
fn prewarm() {
    let handle = std::thread::Builder::new().name("setup-warm".into()).spawn(|| Warm {
        fonts: FONT_FILES
            .iter()
            .filter_map(|file| Some((*file, std::fs::read(font_dir().join(file)).ok()?)))
            .collect(),
        walls: WALLS
            .iter()
            .filter_map(|(key, bytes)| {
                let (color, gray) = decode_wall(bytes)?;
                Some((*key, color, gray))
            })
            .collect(),
    });
    if let (Ok(handle), Ok(mut slot)) = (handle, WARMING.lock()) {
        *slot = Some(handle);
    }
}

// Takes one prepared item from the warm start, waiting for it to finish the first time.
fn warmed<T>(take: impl FnOnce(&mut Warm) -> Option<T>) -> Option<T> {
    let handle = WARMING.lock().ok()?.take();
    let mut warmed = WARMED.lock().ok()?;
    if let Some(warm) = handle.and_then(|h| h.join().ok()) {
        *warmed = Some(warm);
    }
    warmed.as_mut().and_then(take)
}

// Returns the Windows fonts folder, falling back to the usual path.
fn font_dir() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("Fonts")
}

// Loads Segoe UI and its semibold, or Arial when Segoe is missing, into the egui font families.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let font_dir = font_dir();
    let mut load = |name: &str, file: &str| -> bool {
        let warm = warmed(|w| {
            let at = w.fonts.iter().position(|(f, _)| *f == file)?;
            Some(w.fonts.swap_remove(at).1)
        });
        match warm.or_else(|| std::fs::read(font_dir.join(file)).ok()) {
            Some(bytes) => {
                fonts
                    .font_data
                    .insert(name.to_owned(), egui::FontData::from_owned(bytes).into());
                true
            }
            None => false,
        }
    };

    let regular = load("peebify-ui", FONT_FILES[0]);
    let semibold = load(SEMIBOLD, FONT_FILES[1]);
    let fallback = !regular && load("peebify-fallback", FALLBACK_FONT);

    let mut chain = Vec::new();
    if regular {
        chain.push("peebify-ui".to_owned());
    }
    if fallback {
        chain.push("peebify-fallback".to_owned());
    }
    fonts.families.insert(egui::FontFamily::Proportional, chain.clone());
    fonts.families.insert(egui::FontFamily::Monospace, chain.clone());
    if semibold {
        chain.insert(0, SEMIBOLD.to_owned());
    }
    fonts
        .families
        .insert(egui::FontFamily::Name(SEMIBOLD.into()), chain);

    ctx.set_fonts(fonts);
}

// Returns white semibold text at the given size.
pub fn semibold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .size(size)
        .family(egui::FontFamily::Name(SEMIBOLD.into()))
        .color(Color32::WHITE)
}

// Returns the semibold font at the given size.
pub fn semibold_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name(SEMIBOLD.into()))
}

// Adds a semibold page title after the given gap.
pub fn page_title(ui: &mut egui::Ui, gap: f32, text: &str, size: f32) {
    ui.scope(|g| {
        g.add_space(gap);
        g.label(semibold(text, size));
    });
}

// Adds a small line of text in the given color.
pub fn caption(ui: &mut egui::Ui, body: impl Into<String>, color: Color32) {
    ui.label(RichText::new(body).size(text::XS).color(color));
}

// Installs the fonts and the dark Peebify theme for setup's widgets.
pub fn apply_theme(ctx: &egui::Context) {
    install_fonts(ctx);
    let mut style = (*ctx.global_style()).clone();
    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(TEXT);
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = BG;
    visuals.selection.bg_fill = Color32::from_white_alpha(52);
    visuals.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
    for w in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(4);
        w.bg_fill = Color32::TRANSPARENT;
        w.weak_bg_fill = Color32::TRANSPARENT;
        w.bg_stroke = egui::Stroke::new(1.0, tx(0.16));
    }
    visuals.widgets.noninteractive.weak_bg_fill = PANEL_TINT;
    visuals.extreme_bg_color = tx(0.05);
    style.visuals = visuals;
    style.interaction.selectable_labels = false;
    style.spacing.button_padding = egui::vec2(16.0, 8.0);
    style.spacing.item_spacing.y = 6.0;
    ctx.set_global_style(style);
}
