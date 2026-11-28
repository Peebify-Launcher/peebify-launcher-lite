// ------------ Backdrop And Titlebar ------------
// Loads the logo and wallpaper and paints the backdrop: the slow drift, the per screen mood (brightness, saturation,
// dim) and the frosted pane, then the drag strip and the minimize and close buttons.

use eframe::egui::{self, Color32, CornerRadius};

use super::motion::{self, Curve, Spec};
use super::widgets::focus_ring;
use super::{
    decode_rgba, logo_rgba, semibold_font, text, tx, warmed, Badge, Mood, Rail, Step, BG, DANGER, INK, PANEL_PAD_BOTTOM, PANEL_PAD_TOP,
    PANEL_PAD_X, PANEL_TINT, RAIL_PAD_BOTTOM, RAIL_PAD_TOP, RAIL_PAD_X, RAIL_W, WALLPAPER_BLUR_JPG, WALLPAPER_JPG,
};

// Uploads the Peebify logo as a texture, or gives nothing when the logo could not be decoded.
pub fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let (rgba, width, height) = logo_rgba();
    if rgba.is_empty() {
        return None;
    }
    let size = [*width as usize, *height as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
    Some(ctx.load_texture("peebify-logo", color, egui::TextureOptions::LINEAR))
}

// Returns a grayscale copy of RGBA pixels, keeping their alpha.
fn grayscale(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4)
        .flat_map(|px| {
            let luma = 0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32;
            let l = luma.round().clamp(0.0, 255.0) as u8;
            [l, l, l, px[3]]
        })
        .collect()
}

// Returns the gray logo texture used while the rail is muted, making it once and reusing it.
fn gray_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique("peebify-logo-gray");
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(tex);
    }
    let (rgba, width, height) = logo_rgba();
    if rgba.is_empty() {
        return None;
    }
    let size = [*width as usize, *height as usize];
    let gray = egui::ColorImage::from_rgba_unmultiplied(size, &grayscale(rgba));
    let tex = ctx.load_texture("peebify-logo-gray", gray, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

#[derive(Clone)]
pub struct Wall {
    pub color: egui::TextureHandle,
    gray: egui::TextureHandle,
}

// Decodes a wallpaper into a color image and its grayscale twin.
pub(super) fn decode_wall(bytes: &[u8]) -> Option<(egui::ColorImage, egui::ColorImage)> {
    let (raw, w, h) = decode_rgba(bytes)?;
    let size = [w as usize, h as usize];
    let gray = egui::ColorImage::from_rgba_unmultiplied(size, &grayscale(&raw));
    let color = egui::ColorImage::from_rgba_unmultiplied(size, &raw);
    Some((color, gray))
}

// Returns the color and gray wallpaper textures, using the prewarmed decode when one is ready.
fn wall_textures(ctx: &egui::Context, key: &'static str, bytes: &[u8]) -> Option<Wall> {
    let id = egui::Id::unique(key);
    if let Some(wall) = ctx.data(|d| d.get_temp::<Wall>(id)) {
        return Some(wall);
    }
    let warm = warmed(|w| {
        let at = w.walls.iter().position(|(k, _, _)| *k == key)?;
        let (_, color, gray) = w.walls.swap_remove(at);
        Some((color, gray))
    });
    let (color, gray) = warm.or_else(|| decode_wall(bytes))?;
    let wall = Wall {
        color: ctx.load_texture(key, color, egui::TextureOptions::LINEAR),
        gray: ctx.load_texture(format!("{key}-gray"), gray, egui::TextureOptions::LINEAR),
    };
    ctx.data_mut(|d| d.insert_temp(id, wall.clone()));
    Some(wall)
}

// Returns the sharp wallpaper, or the blurred one used behind the frosted pane.
pub fn wallpaper(ctx: &egui::Context, blurred: bool) -> Option<Wall> {
    if blurred {
        wall_textures(ctx, "wall-blur", WALLPAPER_BLUR_JPG)
    } else {
        wall_textures(ctx, "wall", WALLPAPER_JPG)
    }
}

// Returns the texture area that covers a rect without stretching, cropped around a focus point.
pub fn cover_uv(tex_size: egui::Vec2, rect: egui::Rect, focus: (f32, f32)) -> egui::Rect {
    let scale = (rect.width() / tex_size.x).max(rect.height() / tex_size.y);
    let visible = egui::vec2(rect.width() / scale, rect.height() / scale);
    let free = tex_size - visible;
    let u0 = (free.x * focus.0) / tex_size.x;
    let v0 = (free.y * focus.1) / tex_size.y;
    egui::Rect::from_min_max(
        egui::pos2(u0, v0),
        egui::pos2(u0 + visible.x / tex_size.x, v0 + visible.y / tex_size.y),
    )
}

// Paints a vertical or horizontal color gradient through the given stops.
pub fn gradient(painter: &egui::Painter, rect: egui::Rect, vertical: bool, stops: &[(f32, Color32)]) {
    let mut mesh = egui::Mesh::default();
    for (i, (t, color)) in stops.iter().enumerate() {
        let (a, b) = if vertical {
            let y = rect.min.y + rect.height() * t;
            (egui::pos2(rect.min.x, y), egui::pos2(rect.max.x, y))
        } else {
            let x = rect.min.x + rect.width() * t;
            (egui::pos2(x, rect.min.y), egui::pos2(x, rect.max.y))
        };
        let at = mesh.vertices.len() as u32;
        mesh.colored_vertex(a, *color);
        mesh.colored_vertex(b, *color);
        if i > 0 {
            mesh.add_triangle(at - 2, at - 1, at);
            mesh.add_triangle(at - 1, at, at + 1);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

// Returns the color with its alpha replaced by the given fraction.
pub(super) fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), (alpha * 255.0).round() as u8)
}

// Returns the backdrop color at the given opacity, for scrims and dimming.
pub fn scrim_color(alpha: f32) -> Color32 {
    with_alpha(BG, alpha)
}

const SCRIM_TOP: f32 = 0.50;
const SCRIM_BOTTOM: f32 = 0.72;
const WALL_FOCUS: (f32, f32) = (0.32, 0.5);

// Returns the slightly scaled and shifted wallpaper rect for the current drift.
fn wall_rect(window: egui::Rect, scale: f32, drift: f32) -> egui::Rect {
    let grow = scale * (1.0 + 0.06 * drift);
    let shift = egui::vec2(-0.014 * window.width(), -0.008 * window.height()) * drift * grow;
    egui::Rect::from_center_size(window.center() + shift, window.size() * grow)
}

// Paints the wallpaper with the mood's brightness and saturation, blending gray and color copies.
fn paint_wall(painter: &egui::Painter, wall: &Wall, dest: egui::Rect, uv: egui::Rect, mood: Mood) {
    let level = (mood.brightness.min(1.0) * 255.0).round() as u8;
    let tint = Color32::from_gray(level);
    let saturation = mood.saturation.clamp(0.0, 1.0);
    if saturation < 0.999 {
        painter.image(wall.gray.id(), dest, uv, tint);
    }
    if saturation > 0.001 {
        painter.image(wall.color.id(), dest, uv, tint.gamma_multiply(saturation));
    }
    if mood.brightness > 1.0 {
        let lift = ((mood.brightness - 1.0) * 0.45 * 255.0).round() as u8;
        painter.rect_filled(
            dest,
            CornerRadius::ZERO,
            Color32::from_rgba_premultiplied(lift, lift, lift, 0),
        );
    }
}

// Paints the full backdrop: wallpaper, scrim, frosted pane with its edge line, and the mood's dim.
fn paint_backdrop(ui: &egui::Ui, window: egui::Rect, panel: egui::Rect, mood: Mood) {
    let ctx = ui.ctx().clone();
    let mood = mood.eased(&ctx);
    let drift = motion::drift(&ctx);
    let painter = ui.painter().with_clip_rect(window);
    painter.rect_filled(window, CornerRadius::ZERO, BG);

    if let Some(wall) = wallpaper(&ctx, false) {
        let uv = cover_uv(wall.color.size_vec2(), window, WALL_FOCUS);
        paint_wall(&painter, &wall, wall_rect(window, 1.0, drift), uv, mood);
    }
    let scrim = [(0.0, scrim_color(SCRIM_TOP)), (1.0, scrim_color(SCRIM_BOTTOM))];
    gradient(&painter, window, true, &scrim);

    let pane = painter.with_clip_rect(panel);
    if let Some(wall) = wallpaper(&ctx, true) {
        let uv = cover_uv(wall.color.size_vec2(), window, WALL_FOCUS);
        paint_wall(&pane, &wall, wall_rect(window, 1.08, drift), uv, mood);
        gradient(&pane, panel, true, &scrim);
    }
    gradient(
        &pane,
        panel,
        false,
        &[
            (0.0, with_alpha(PANEL_TINT, 0.28)),
            (0.26, with_alpha(PANEL_TINT, 0.82)),
            (1.0, with_alpha(PANEL_TINT, 0.88)),
        ],
    );
    gradient(
        &pane,
        egui::Rect::from_min_max(panel.min, egui::pos2(panel.min.x + 1.0, panel.max.y)),
        true,
        &[
            (0.0, Color32::TRANSPARENT),
            (0.16, tx(0.18)),
            (0.84, tx(0.18)),
            (1.0, Color32::TRANSPARENT),
        ],
    );
    if mood.dim > 0.001 {
        painter.rect_filled(window, CornerRadius::ZERO, scrim_color(mood.dim));
    }
}

// Lets the user drag the window by pressing on the given area.
pub fn drag_strip(ui: &mut egui::Ui, ctx: &egui::Context, rect: egui::Rect, id: &'static str) {
    let response = ui.interact(rect, egui::Id::unique(id), egui::Sense::DRAG);
    if response.drag_started() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
}

// Returns where a titlebar button sits, counting slots in from the right edge.
fn titlebar_button_rect(window: egui::Rect, slot: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(window.max.x - 10.0 - 30.0 * (slot + 1.0), window.min.y + 9.0),
        egui::vec2(30.0, 24.0),
    )
}

// Draws one titlebar button with its hover and focus look, telling whether it was clicked.
fn titlebar_button(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    slot_rect: egui::Rect,
    label: &str,
    enabled: bool,
    hover_fill: Color32,
    draw_icon: impl FnOnce(&egui::Painter, egui::Pos2, egui::Stroke),
) -> bool {
    let id = format!("titlebar-{}", label.to_lowercase());
    let response = ui.interact(
        slot_rect,
        egui::Id::unique(&id),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let presence = motion::tween(
        ctx,
        egui::Id::unique(id + "-presence"),
        if enabled { 1.0 } else { 0.3 },
        Spec::new(300, Curve::Ease),
    );
    let mut painter = ui.painter().clone();
    painter.multiply_opacity(presence);
    let icon = if enabled && response.hovered() {
        painter.rect_filled(slot_rect, CornerRadius::same(5), hover_fill);
        Color32::WHITE
    } else {
        tx(0.55)
    };
    draw_icon(&painter, slot_rect.center(), egui::Stroke::new(1.4, icon));
    focus_ring(&painter, slot_rect, 5, response.has_focus());
    enabled && response.clicked()
}

// Draws the minimize button and minimizes the window when it is clicked.
pub fn minimize_button(ui: &mut egui::Ui, ctx: &egui::Context, window: egui::Rect) {
    let hover = Color32::from_white_alpha(18);
    let bar = |painter: &egui::Painter, c: egui::Pos2, stroke| {
        painter.line_segment([egui::pos2(c.x - 4.5, c.y), egui::pos2(c.x + 4.5, c.y)], stroke);
    };
    if titlebar_button(ui, ctx, titlebar_button_rect(window, 1.0), "Minimize", true, hover, bar) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

// Draws the close button, faded and inert while closing is not allowed, and closes on click.
pub fn close_button(ui: &mut egui::Ui, ctx: &egui::Context, window: egui::Rect, enabled: bool) {
    let hover = Color32::from_rgba_unmultiplied(0xe0, 0x65, 0x5f, 190);
    let cross = |painter: &egui::Painter, c: egui::Pos2, stroke| {
        let r = 4.0;
        painter.line_segment([egui::pos2(c.x - r, c.y - r), egui::pos2(c.x + r, c.y + r)], stroke);
        painter.line_segment([egui::pos2(c.x - r, c.y + r), egui::pos2(c.x + r, c.y - r)], stroke);
    };
    if titlebar_button(ui, ctx, titlebar_button_rect(window, 0.0), "Close", enabled, hover, cross) {
        close(ctx);
    }
}

const CLOSE_NOW: &str = "peebify-close-now";

// Closes the window for good, past any close hold.
pub fn close(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(CLOSE_NOW), true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}

// Cancels a close request from Windows while the screen is not closable, unless setup asked to close.
pub fn hold_close(ctx: &egui::Context, closable: bool) {
    let release = ctx.data(|d| d.get_temp::<bool>(egui::Id::unique(CLOSE_NOW))) == Some(true);
    if ctx.input(|i| i.viewport().close_requested()) && !release && !closable {
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
    }
}

const STEP_ROW: f32 = 17.0;
const STEP_LINK: f32 = 16.0;
const DOT: f32 = 7.0;
const STEPS: [(Step, &str); 3] = [
    (Step::Setup, "Setup"),
    (Step::Install, "Install"),
    (Step::Ready, "Ready"),
];

// ------------ Step Rail And Layouts ------------
// The left rail with the animated Setup, Install and Ready stepper, the error tag and the logo badge, and the split
// layout built around it.

// Blends between two colors by the given fraction.
pub(super) fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

// Paints a step's label to the right of its dot, centred in the row.
fn paint_label(painter: &egui::Painter, pos: egui::Pos2, label: &str, color: Color32) {
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        egui::FontId::new(text::MD, egui::FontFamily::Proportional),
        color,
    );
    let y = pos.y + (STEP_ROW - galley.size().y) / 2.0;
    painter.galley(egui::pos2(pos.x + DOT + 11.0, y), galley, color);
}

// Paints the Setup, Install and Ready stepper with animated dots, labels and filling links.
fn paint_stepper(painter: &egui::Painter, x: f32, y: f32, step: Step, progress: f32) {
    let ctx = painter.ctx().clone();
    let id = egui::Id::unique("peebify-stepper");
    let dot_fade = Spec::new(260, Curve::Ease).after(120);
    let dot_pop = Spec::new(520, Curve::Spring).after(120);
    let grow = Spec::new(420, Curve::Out);
    let fills = [
        motion::tween(&ctx, id.with("c1"), motion::flag(step >= Step::Install), grow),
        match step {
            Step::Install => {
                motion::tween(&ctx, id.with("c2"), progress, Spec::new(160, Curve::Linear))
            }
            Step::Ready => motion::tween(&ctx, id.with("c2"), 1.0, grow),
            Step::Setup => motion::tween(&ctx, id.with("c2"), 0.0, grow),
        },
    ];

    let mut row_y = y;
    for (i, (this, label)) in STEPS.into_iter().enumerate() {
        let on = motion::flag(this == step);
        let center = egui::pos2(x + DOT / 2.0, row_y + STEP_ROW / 2.0);
        painter.circle_stroke(center, DOT / 2.0 - 0.5, egui::Stroke::new(1.0, tx(0.30)));
        let fade = motion::tween(&ctx, id.with(("dot", i)), on, dot_fade);
        let pop = motion::tween(&ctx, id.with(("pop", i)), on, dot_pop);
        let scale = if motion::reduced() { 1.0 } else { 0.2 + 0.8 * pop };
        if fade > 0.001 {
            painter.circle_filled(
                center,
                (DOT / 2.0 * scale).max(0.0),
                Color32::WHITE.gamma_multiply(fade.clamp(0.0, 1.0)),
            );
        }
        let lit = motion::tween(&ctx, id.with(("label", i)), on, Spec::new(400, Curve::Ease));
        paint_label(painter, egui::pos2(x, row_y), label, lerp_color(tx(0.40), Color32::WHITE, lit));
        row_y += STEP_ROW;
        if let Some(fill) = fills.get(i) {
            let link = egui::Rect::from_min_size(egui::pos2(x + 3.0, row_y), egui::vec2(1.0, STEP_LINK));
            painter.rect_filled(link, CornerRadius::ZERO, tx(0.14));
            if *fill > 0.001 {
                let mut lit = link;
                lit.set_height(STEP_LINK * fill.clamp(0.0, 1.0));
                painter.rect_filled(lit, CornerRadius::ZERO, tx(0.55));
            }
            row_y += STEP_LINK;
        }
    }
}

// Returns the fade, scale and stroke progress of a badge popping in or out.
fn badge_pop(ctx: &egui::Context, id: egui::Id, show: bool, delay: u32) -> (f32, f32, f32) {
    let on = motion::flag(show);
    let fade = if show {
        Spec::new(220, Curve::Ease).after(delay)
    } else {
        Spec::new(160, Curve::Ease)
    };
    let pop = if show {
        Spec::new(600, Curve::Spring).after(delay)
    } else {
        Spec::new(0, Curve::Linear).after(180)
    };
    let stroke = if show {
        Spec::new(420, Curve::InOut).after(delay + 220)
    } else {
        Spec::new(0, Curve::Linear).after(180)
    };
    (
        motion::tween(ctx, id.with("fade"), on, fade).clamp(0.0, 1.0),
        if motion::reduced() {
            1.0
        } else {
            0.4 + 0.6 * motion::tween(ctx, id.with("pop"), on, pop)
        },
        motion::tween(ctx, id.with("stroke"), on, stroke).clamp(0.0, 1.0),
    )
}

// Returns the first part of a polyline up to the given fraction of its length.
pub(super) fn partial_path(points: &[egui::Pos2], fraction: f32) -> Vec<egui::Pos2> {
    let total: f32 = points.windows(2).map(|w| w[0].distance(w[1])).sum();
    let mut left = total * fraction.clamp(0.0, 1.0);
    let mut out = vec![points[0]];
    for w in points.windows(2) {
        let len = w[0].distance(w[1]);
        if left >= len {
            out.push(w[1]);
            left -= len;
        } else {
            if left > 0.0 {
                out.push(w[0] + (w[1] - w[0]) * (left / len));
            }
            break;
        }
    }
    out
}

// Paints the logo badge: an animated check when done, or a red alert mark when failed.
fn paint_badge(painter: &egui::Painter, center: egui::Pos2, badge: Badge) {
    let ctx = painter.ctx().clone();
    let id = egui::Id::unique("peebify-badge");
    let ring = Color32::from_rgb(14, 15, 24);
    let icon = |x: f32, y: f32, scale: f32| center + egui::vec2(x - 12.0, y - 12.0) * (10.0 / 24.0) * scale;

    let (fade, scale, stroke) = badge_pop(&ctx, id.with("ok"), badge == Badge::Done, 360);
    if fade > 0.001 {
        let mut p = painter.clone();
        p.multiply_opacity(fade);
        p.circle_filled(center, 10.0 * scale, ring);
        p.circle_filled(center, 8.0 * scale, Color32::WHITE);
        let check = [icon(20.0, 6.0, scale), icon(9.0, 17.0, scale), icon(4.0, 12.0, scale)];
        let drawn = partial_path(&check, stroke);
        if drawn.len() > 1 {
            p.add(egui::Shape::line(drawn, egui::Stroke::new(1.6 * scale, INK)));
        }
    }

    let (fade, scale, _) = badge_pop(&ctx, id.with("err"), badge == Badge::Failed, 200);
    if fade > 0.001 {
        let mut p = painter.clone();
        p.multiply_opacity(fade);
        p.circle_filled(center, 10.0 * scale, ring);
        p.circle_filled(center, 8.0 * scale, DANGER);
        let stroke = egui::Stroke::new(1.6 * scale, Color32::WHITE);
        p.line_segment([icon(12.0, 5.5, scale), icon(12.0, 13.0, scale)], stroke);
        p.circle_filled(icon(12.0, 18.5, scale), 0.95 * scale, Color32::WHITE);
    }
}

// Paints the left rail: the stepper or error tag on top, then logo, badge, name and identity below.
fn paint_rail(ui: &egui::Ui, rail_rect: egui::Rect, rail: &Rail) {
    let ctx = ui.ctx().clone();
    let x = rail_rect.min.x + RAIL_PAD_X;
    let y = rail_rect.min.y + RAIL_PAD_TOP;

    let painter = ui.painter().clone();
    if rail.error {
        painter.circle_filled(egui::pos2(x + DOT / 2.0, y + STEP_ROW / 2.0), DOT / 2.0, DANGER);
        paint_label(&painter, egui::pos2(x, y), "Error", DANGER);
    } else if let Some(step) = rail.step {
        paint_stepper(&painter, x, y, step, rail.progress.clamp(0.0, 1.0));
    }

    const LOGO: f32 = 34.0;
    const NAME_H: f32 = 21.0;
    const IDENT_H: f32 = 15.0;
    let block_h = LOGO + 11.0 + NAME_H + IDENT_H;
    let top = rail_rect.max.y - RAIL_PAD_BOTTOM - block_h;

    let logo_rect = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(LOGO, LOGO));
    if let Some(logo) = rail.logo {
        let muted = motion::tween(
            &ctx,
            egui::Id::unique("peebify-logo-muted"),
            motion::flag(rail.muted),
            Spec::new(700, Curve::Out),
        );
        let level = (255.0 * (1.0 - 0.15 * muted)).round() as u8;
        let tint = Color32::from_gray(level);
        let radius = CornerRadius::same(9);
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        painter.add(
            egui::epaint::RectShape::filled(logo_rect, radius, tint)
                .with_texture(logo.id(), uv),
        );
        if muted > 0.001 {
            if let Some(gray) = gray_logo(&ctx) {
                painter.add(
                    egui::epaint::RectShape::filled(logo_rect, radius, tint.gamma_multiply(0.8 * muted))
                        .with_texture(gray.id(), uv),
                );
            }
        }
    }
    paint_badge(&painter, logo_rect.max - egui::vec2(3.0, 3.0), rail.badge);

    let name = painter.layout_no_wrap(
        crate::consts::PRODUCT_NAME.to_owned(),
        semibold_font(15.5),
        Color32::WHITE,
    );
    painter.galley(egui::pos2(x, top + LOGO + 11.0), name, Color32::WHITE);

    let ident_color = tx(0.56);
    let ident = painter.layout_no_wrap(
        rail.identity.clone(),
        egui::FontId::new(text::SM, egui::FontFamily::Proportional),
        ident_color,
    );
    painter.galley(egui::pos2(x, top + LOGO + 11.0 + NAME_H), ident, ident_color);
}

// Lays out a screen with the backdrop, titlebar, left rail and the body in the panel beside it.
pub fn split(
    root: &mut egui::Ui,
    mood: Mood,
    closable: bool,
    rail: Rail,
    body: impl FnOnce(&mut egui::Ui),
) {
    let ctx = &root.ctx().clone();
    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(root, |ui| {
            let rect = ui.max_rect();
            let panel =
                egui::Rect::from_min_max(egui::pos2(rect.min.x + RAIL_W, rect.min.y), rect.max);
            paint_backdrop(ui, rect, panel, mood);

            let rail_rect =
                egui::Rect::from_min_max(rect.min, egui::pos2(rect.min.x + RAIL_W, rect.max.y));
            drag_strip(ui, ctx, rail_rect, "rail-drag");
            drag_strip(
                ui,
                ctx,
                egui::Rect::from_min_size(panel.min, egui::vec2(panel.width(), 42.0)),
                "titlebar-drag",
            );
            minimize_button(ui, ctx, rect);
            close_button(ui, ctx, rect, closable);

            paint_rail(ui, rail_rect, &rail);

            let inner = egui::Rect::from_min_max(
                panel.min + egui::vec2(PANEL_PAD_X, PANEL_PAD_TOP),
                panel.max - egui::vec2(PANEL_PAD_X, PANEL_PAD_BOTTOM),
            );
            let mut body_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            body_ui.spacing_mut().item_spacing.y = 0.0;
            body(&mut body_ui);
            hold_close(ctx, closable);
        });
}
