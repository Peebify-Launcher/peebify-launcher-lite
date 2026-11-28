// ------------ Theme ------------
// The look every screen draws with: fonts, colours, gradients and masks, radii, shadows and the layer order.
// It also holds the glass recipes, the breakpoints and the shared text-input look.

use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Border, BoxLook, Corners, Fill, Shadow, Sides};
use peebify_ui::text::{Font, LineHeight};
use peebify_ui::Color;

// ------------ Fonts ------------
// The three stacks (body text, `h1`/`h2` and `font-display`, numbers in the drawer) and the line heights: 1.5 is the
// body's, tight and snug are Tailwind's `leading-tight` and `leading-snug`.

pub const SANS: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];
pub const DISPLAY: &[&str] = &["Segoe UI Variable Display", "Segoe UI"];
pub const MONO: &[&str] = &["Cascadia Mono", "Consolas"];
pub const TAILWIND_MONO: &[&str] = &["Consolas", "Liberation Mono", "Courier New"];

pub const LEADING: LineHeight = LineHeight::Times(1.5);
pub const LEADING_TIGHT: LineHeight = LineHeight::Times(1.25);
pub const LEADING_SNUG: LineHeight = LineHeight::Times(1.375);

// Returns the body text font at the given size and weight.
pub const fn sans(size: f32, weight: u16) -> Font {
    Font { stack: SANS, size, weight }
}

// Returns the display font used for headings at the given size and weight.
pub const fn display(size: f32, weight: u16) -> Font {
    Font { stack: DISPLAY, size, weight }
}

// Returns the monospace font used for numbers in the drawer.
pub const fn mono(size: f32, weight: u16) -> Font {
    Font { stack: MONO, size, weight }
}

// Returns the plain monospace stack of Consolas and its fallbacks.
pub const fn tailwind_mono(size: f32, weight: u16) -> Font {
    Font { stack: TAILWIND_MONO, size, weight }
}

// ------------ Colours ------------
// The tokens of `:root` and `@theme` and the literal colours the shell repeats. Text and hairlines are white at an
// alpha (`text-white/55`, `border-white/10`), so `white(a)` is the ramp. The accent is the constant white-to-zinc pair.

// Builds a color from red, green, blue and an opacity.
const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color { r, g, b, a }
}

// Returns white at the given opacity, the ramp text and hairlines use.
pub const fn white(a: f32) -> Color {
    rgba(255, 255, 255, a)
}

// Returns black at the given opacity.
pub const fn black(a: f32) -> Color {
    rgba(0, 0, 0, a)
}

pub const CLEAR: Color = black(0.0);
pub const TEXT: Color = white(1.0);
pub const GLASS_BG: Color = rgba(18, 18, 22, 0.6);
pub const GLASS_BORDER: Color = white(0.1);
pub const GLASS_STRONG: Color = rgba(18, 18, 22, 0.72);
pub const RAIL: Color = rgba(14, 14, 18, 0.7);
pub const TOOLTIP: Color = rgba(20, 20, 26, 0.95);
pub const SETUP: Color = rgba(10, 10, 13, 0.86);
pub const BACKDROP: Color = black(0.55);
pub const VEIL: Color = rgba(10, 10, 13, 0.9);
pub const ACCENT_A: Color = white(1.0);
pub const ACCENT_B: Color = rgba(212, 212, 216, 1.0);
pub const ON_ACCENT: Color = rgba(18, 18, 22, 1.0);
pub const DANGER: Color = rgba(248, 113, 113, 1.0);
pub const DANGER_SOFT: Color = rgba(252, 165, 165, 1.0);
pub const WARNING: Color = rgba(252, 211, 77, 1.0);
pub const RED: Color = rgba(239, 68, 68, 1.0);
pub const RED_500: Color = rgba(251, 44, 54, 1.0);
pub const RED_400: Color = rgba(255, 100, 103, 1.0);
pub const RED_300: Color = rgba(255, 162, 162, 1.0);
pub const RED_100: Color = rgba(255, 226, 226, 1.0);
pub const EMERALD_300: Color = rgba(94, 233, 181, 1.0);
pub const EMERALD_400: Color = rgba(0, 212, 146, 1.0);
pub const AMBER_200: Color = rgba(254, 230, 133, 1.0);
pub const AMBER_300: Color = rgba(255, 210, 48, 1.0);
pub const AMBER_400: Color = rgba(255, 185, 0, 1.0);
pub const YELLOW_400: Color = rgba(253, 199, 0, 1.0);
pub const ROSE_400: Color = rgba(255, 99, 126, 1.0);
pub const BLUE_300: Color = rgba(142, 197, 255, 1.0);
pub const AMBER: Color = rgba(245, 158, 11, 1.0);
pub const RUNNING: Color = rgba(52, 211, 153, 1.0);
pub const PROGRESS_TRACK: Color = black(0.45);

// ------------ Gradients And Masks ------------
// The accent gradients, the progress track with its inset shadow, the loop sheens and the start ripple, the veil the
// overlay lays over the game, and the masks that go on the group holding every crossfade layer.

// Builds a straight gradient at an angle from its color stops.
fn linear(angle: f32, stops: &[(f32, Color)]) -> Fill {
    Fill::Linear { angle, stops: stops.to_vec() }
}

// Returns the top to bottom white to zinc accent gradient.
pub fn accent_grad() -> Fill {
    linear(180.0, &[(0.0, ACCENT_A), (1.0, ACCENT_B)])
}

// Returns the left to right accent gradient that fills a progress bar.
pub fn progress_fill() -> Fill {
    linear(90.0, &[(0.0, ACCENT_A), (1.0, ACCENT_B)])
}

// Returns the dark progress track with its inset shadow.
pub fn progress_track() -> BoxLook {
    BoxLook { fill: Fill::Solid(PROGRESS_TRACK), shadows: vec![TRACK_SHADOW], ..BoxLook::default() }
}

// Returns the soft dark sheen that sweeps across a busy button.
pub fn shimmer() -> Fill {
    linear(90.0, &[(0.2, CLEAR), (0.5, black(0.16)), (0.8, CLEAR)])
}

// Returns the faint slanted sheen that sloshes across a button in a loop.
pub fn slosh() -> Fill {
    let ink = rgba(17, 17, 17, 0.08);
    linear(100.0, &[(0.3, rgba(17, 17, 17, 0.0)), (0.5, ink), (0.7, rgba(17, 17, 17, 0.0))])
}

// Returns the ring that ripples out from the start button.
pub fn ripple() -> Fill {
    let ink = |a| rgba(17, 17, 17, a);
    let reach = std::f32::consts::FRAC_1_SQRT_2;
    let stops = vec![(0.38, ink(0.0)), (0.52, ink(0.12)), (0.68, ink(0.0))];
    Fill::Radial { at: (0.5, 0.5), size: (reach, reach), stops }
}

// Returns the mask that fades game art in from the left.
pub fn art_mask() -> Fill {
    linear(90.0, &[(0.0, CLEAR), (0.38, black(0.55)), (0.7, black(1.0)), (1.0, black(1.0))])
}

// Returns the dark veil the overlay lays over the game.
pub fn game_veil() -> Fill {
    let ink = |a| rgba(8, 8, 12, a);
    linear(180.0, &[(0.0, ink(0.4)), (0.34, ink(0.14)), (1.0, ink(0.5))])
}

// ------------ Radii, Shadows And Layers ------------
// Corner radii from the overlay's cards down to chips, with a pill at half its short side.
// Then the shared shadows and the z order of the window's layers.

pub const RADIUS_CARD: f32 = 11.0;
pub const RADIUS_UI: f32 = 9.0;
pub const RADIUS_TILE: f32 = 8.0;
pub const RADIUS_KEY: f32 = 7.0;
pub const RADIUS_SMALL: f32 = 6.0;
pub const RADIUS_TINY: f32 = 5.0;

// Returns fully rounded corners for a box with the given short side.
pub fn pill(short_side: f32) -> Corners {
    Corners::all(short_side.max(0.0) / 2.0)
}

// Builds a shadow cast outside a box.
const fn drop(dx: f32, dy: f32, blur: f32, spread: f32, color: Color) -> Shadow {
    Shadow { dx, dy, blur, spread, color, inset: false }
}

// Builds a shadow drawn inside a box.
const fn inset(dx: f32, dy: f32, blur: f32, spread: f32, color: Color) -> Shadow {
    Shadow { dx, dy, blur, spread, color, inset: true }
}

pub const SHADOW_2XL: Shadow = drop(0.0, 25.0, 50.0, -12.0, black(0.25));
pub const SHADOW_LG: [Shadow; 2] = [drop(0.0, 10.0, 15.0, -3.0, black(0.1)), drop(0.0, 4.0, 6.0, -4.0, black(0.1))];
pub const TRACK_SHADOW: Shadow = inset(0.0, 1.0, 2.0, 0.0, black(0.4));
pub const JOB_CARD: [Shadow; 2] = [drop(0.0, 18.0, 40.0, -16.0, black(0.6)), inset(0.0, 1.0, 0.0, 0.0, white(0.1))];
pub const JOB_ICON: [Shadow; 2] = [drop(0.0, 0.0, 0.0, 1.0, white(0.12)), drop(0.0, 6.0, 14.0, -6.0, black(0.6))];
pub const STATUS_CARD: [Shadow; 2] = [drop(0.0, 18.0, 40.0, -16.0, black(0.6)), inset(0.0, 1.0, 0.0, 0.0, white(0.08))];
pub const START: Shadow = drop(0.0, 2.0, 8.0, 0.0, black(0.18));
pub const START_RAISED: [Shadow; 2] = [drop(0.0, 10.0, 22.0, -6.0, black(0.5)), START];
pub const START_PRESSED: Shadow = drop(0.0, 1.0, 4.0, 0.0, black(0.22));

pub const Z_CHROME: i32 = 20;
pub const Z_BANNER: i32 = 40;
pub const Z_CONTROLS: i32 = 45;
pub const Z_VIEWER: i32 = 50;
pub const Z_TOAST: i32 = 55;
pub const Z_PANEL: i32 = 60;
pub const Z_SETUP: i32 = 70;
pub const Z_MODAL: i32 = 80;
pub const Z_TOOLTIP: i32 = 90;

// ------------ Glass Recipes ------------
// The glass of each kind of surface, and the opaque panel fill drawn where nothing behind can be blurred (the overlay's
// toasts over the game). Radii are the caller's.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recipe {
    Panel,
    Sheet,
    Rail,
    Status,
    BannerArt,
    Dialog,
    Setup,
    Lens,
    Opaque,
}

// Returns a one pixel solid border on every side in the given color.
pub const fn hairline(color: Color) -> Border {
    Border { width: 1.0, color, sides: Sides::all(), dashed: false }
}

// Builds a plain glass pane with the given tint, blur and saturation and no border.
fn pane(tint: Color, blur: f32, saturate: f32) -> GlassLook {
    GlassLook {
        blur,
        saturate,
        brightness: 1.0,
        tint,
        border: None,
        radius: Corners::default(),
        shadows: Vec::new(),
    }
}

// Adds a hairline border in the given color to a glass look.
fn bordered(look: GlassLook, color: Color) -> GlassLook {
    GlassLook { border: Some(hairline(color)), ..look }
}

// Returns the glass look of a kind of surface, leaving its corner radii to the caller.
pub fn glass(recipe: Recipe) -> GlassLook {
    match recipe {
        Recipe::Panel => bordered(pane(GLASS_BG, 20.0, 1.8), GLASS_BORDER),
        Recipe::Sheet => pane(GLASS_STRONG, 30.0, 1.8),
        Recipe::Rail => pane(RAIL, 24.0, 1.8),
        Recipe::Status => {
            let look = bordered(pane(RAIL, 24.0, 1.8), white(0.07));
            GlassLook { shadows: STATUS_CARD.to_vec(), ..look }
        }
        Recipe::BannerArt => bordered(pane(GLASS_STRONG, 30.0, 1.8), white(0.1)),
        Recipe::Dialog => {
            let look = bordered(pane(GLASS_BG, 20.0, 1.8), GLASS_BORDER);
            GlassLook { shadows: vec![SHADOW_2XL], ..look }
        }
        Recipe::Setup => pane(SETUP, 28.0, 1.6),
        Recipe::Lens => {
            let look = bordered(pane(white(0.15), 0.5, 1.8), white(0.7));
            GlassLook { brightness: 1.25, shadows: vec![drop(0.0, 1.0, 4.0, 0.0, black(0.4))], ..look }
        }
        Recipe::Opaque => bordered(pane(rgba(18, 18, 22, 0.9), 0.0, 1.0), GLASS_BORDER),
    }
}

// ------------ Breakpoints ------------
// Widths in CSS px, at dpi times the interface zoom: Tailwind's `lg` and `xl`, and the page-level switches. The
// Playtime width is its container's, the others are the window's or the page's as each page measures them.

pub const LG: f32 = 1024.0;
pub const XL: f32 = 1280.0;
pub const PLAYTIME_WIDE: f32 = 820.0;
pub const DOWNLOADS_GRAPHS: f32 = 760.0;
pub const HOME_MENUS: f32 = 1000.0;
pub const SETTINGS_LIBRARY: f32 = 1100.0;

// ------------ Text Inputs ------------
// The input look the web repeats: the search and inline field (hairline white/8, softer text). Focus turns the
// hairline to the accent.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputLook {
    pub fill: Color,
    pub border: Color,
    pub focused: Color,
    pub radius: f32,
    pub pad: (f32, f32),
    pub size: f32,
    pub text: Color,
    pub placeholder: Color,
}

pub const TEXT_INPUT: InputLook = InputLook {
    fill: black(0.3),
    border: white(0.08),
    focused: ACCENT_A,
    radius: RADIUS_UI,
    pad: (12.0, 9.0),
    size: 13.0,
    text: white(0.85),
    placeholder: white(0.3),
};

// ------------ Tests ------------
// The recipe table, the token colours as index.css writes them, the Tailwind palette colours as the web renders
// them, and gradients whose stops never go back.

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(color: Color) -> String {
        format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
    }

    fn stops(fill: &Fill) -> Vec<f32> {
        match fill {
            Fill::Linear { stops, .. } | Fill::Radial { stops, .. } => stops.iter().map(|(at, _)| *at).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn each_recipe_has_its_blur_saturation_and_tint() {
        let blur = |recipe| {
            let look = glass(recipe);
            (look.blur, look.saturate, look.tint.a)
        };
        assert_eq!(blur(Recipe::Panel), (20.0, 1.8, 0.6));
        assert_eq!(blur(Recipe::Sheet), (30.0, 1.8, 0.72));
        for recipe in [Recipe::Rail, Recipe::Status] {
            assert_eq!(blur(recipe), (24.0, 1.8, 0.7));
        }
        assert_eq!(blur(Recipe::BannerArt), (30.0, 1.8, 0.72));
        assert_eq!(blur(Recipe::Dialog), (20.0, 1.8, 0.6));
        assert_eq!(blur(Recipe::Setup), (28.0, 1.6, 0.86));
        assert_eq!(blur(Recipe::Lens), (0.5, 1.8, 0.15));
        assert_eq!(glass(Recipe::Lens).brightness, 1.25);
        for recipe in [Recipe::Panel, Recipe::Sheet, Recipe::Rail, Recipe::Status, Recipe::BannerArt, Recipe::Dialog] {
            assert_eq!(glass(recipe).brightness, 1.0, "{recipe:?}");
        }
        assert_eq!(blur(Recipe::Opaque), (0.0, 1.0, 0.9));
        assert_eq!(glass(Recipe::Opaque).border, Some(hairline(GLASS_BORDER)));
    }

    #[test]
    fn hairlines_and_shadows_go_where_the_web_draws_them() {
        let look = glass;
        assert_eq!(look(Recipe::Panel).border, Some(hairline(GLASS_BORDER)));
        assert_eq!(look(Recipe::Status).border.map(|line| line.color.a), Some(0.07));
        assert_eq!(look(Recipe::Status).shadows, STATUS_CARD.to_vec());
        assert_eq!(look(Recipe::Dialog).shadows, vec![SHADOW_2XL]);
        assert_eq!(look(Recipe::Lens).border.map(|line| line.color.a), Some(0.7));
        for recipe in [Recipe::Sheet, Recipe::Rail, Recipe::Setup] {
            assert!(look(recipe).border.is_none() && look(recipe).shadows.is_empty(), "{recipe:?}");
        }
        assert_eq!(look(Recipe::Panel).radius, Corners::default());
        assert_eq!(pill(30.0), Corners::all(15.0));
    }

    #[test]
    fn the_tokens_match_index_css() {
        let named = [
            (ACCENT_B, "#d4d4d8"),
            (ON_ACCENT, "#121216"),
            (DANGER, "#f87171"),
            (DANGER_SOFT, "#fca5a5"),
            (WARNING, "#fcd34d"),
            (RED, "#ef4444"),
            (AMBER, "#f59e0b"),
            (RUNNING, "#34d399"),
            (GLASS_BG, "#121216"),
            (RAIL, "#0e0e12"),
            (TOOLTIP, "#14141a"),
            (SETUP, "#0a0a0d"),
        ];
        for (color, written) in named {
            assert_eq!(hex(color), written);
        }
        let palette = [
            (RED_100, "#ffe2e2"),
            (RED_300, "#ffa2a2"),
            (RED_400, "#ff6467"),
            (RED_500, "#fb2c36"),
            (EMERALD_300, "#5ee9b5"),
            (EMERALD_400, "#00d492"),
            (AMBER_200, "#fee685"),
            (AMBER_300, "#ffd230"),
            (AMBER_400, "#ffb900"),
            (YELLOW_400, "#fdc700"),
            (ROSE_400, "#ff637e"),
            (BLUE_300, "#8ec5ff"),
        ];
        for (color, oklch) in palette {
            assert_eq!((hex(color), color.a), (oklch.to_string(), 1.0));
        }
        let alphas = [GLASS_BG.a, GLASS_STRONG.a, RAIL.a, TOOLTIP.a, SETUP.a, BACKDROP.a, VEIL.a];
        assert_eq!(alphas, [0.6, 0.72, 0.7, 0.95, 0.86, 0.55, 0.9]);
        assert_eq!([Z_CHROME, Z_BANNER, Z_CONTROLS, Z_VIEWER, Z_TOAST], [20, 40, 45, 50, 55]);
        assert_eq!([Z_PANEL, Z_SETUP, Z_MODAL, Z_TOOLTIP], [60, 70, 80, 90]);
        assert_eq!(sans(13.0, 500), Font { stack: &["Segoe UI Variable Text", "Segoe UI"], size: 13.0, weight: 500 });
        assert_eq!(display(20.0, 600).stack[0], "Segoe UI Variable Display");
        assert_eq!(mono(12.0, 400).stack, ["Cascadia Mono", "Consolas"]);
        assert_eq!(tailwind_mono(12.0, 400).stack, ["Consolas", "Liberation Mono", "Courier New"]);
        assert_eq!((TEXT_INPUT.border.a, TEXT_INPUT.fill), (0.08, black(0.3)));
    }

    #[test]
    fn every_gradient_runs_forward_inside_its_box() {
        let fills = [accent_grad(), progress_fill(), shimmer(), slosh(), ripple(), art_mask(), game_veil()];
        for fill in &fills {
            let at = stops(fill);
            assert!(at.len() >= 2, "{fill:?}");
            assert!(at.windows(2).all(|pair| pair[0] <= pair[1]), "{fill:?}");
            assert!(at.iter().all(|x| (0.0..=1.0).contains(x)), "{fill:?}");
        }
        assert_eq!(stops(&art_mask()), vec![0.0, 0.38, 0.7, 1.0]);
        assert_eq!(progress_track().shadows, vec![TRACK_SHADOW]);
        assert!(TRACK_SHADOW.inset && !JOB_CARD[0].inset && JOB_CARD[1].inset);
    }
}
