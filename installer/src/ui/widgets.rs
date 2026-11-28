// ------------ Shared Widgets ------------
// Text, cards, checkboxes, the folder field, the buttons and the progress bar.

use eframe::egui::{self, Color32, CornerRadius, RichText};

use super::chrome::{gradient, lerp_color, partial_path, with_alpha};
use super::motion::{self, Curve, Spec};
use super::{semibold_font, text, tx, DANGER, DANGER_TEXT, INK, NOTICE};

// Lays out the given content from the bottom of the page upward, for the button row.
pub fn footer(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let rect = ui.max_rect();
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::bottom_up(egui::Align::Min)),
    );
    child.spacing_mut().item_spacing.y = 0.0;
    add(&mut child);
}

// Lays out a button row of fixed height, packed to the right or to the left.
pub fn action_row(ui: &mut egui::Ui, right_aligned: bool, add: impl FnOnce(&mut egui::Ui)) {
    let layout = if right_aligned {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 38.0), layout, add);
}

// Builds a wrapping label at the given size, color and line spacing.
pub fn wrapped_label(body: &str, size: f32, color: Color32, leading: f32) -> egui::Label {
    egui::Label::new(
        RichText::new(body)
            .size(size)
            .color(color)
            .line_height(Some(size * leading)),
    )
    .wrap()
}

// Adds a wrapping paragraph no wider than the given width or the space left.
pub fn paragraph(ui: &mut egui::Ui, body: &str, size: f32, color: Color32, max_width: f32) {
    let width = max_width.min(ui.available_width());
    ui.allocate_ui(egui::vec2(width, 0.0), |ui| {
        ui.add(wrapped_label(body, size, color, 1.55));
    });
}

// Adds a small upper-case caption in muted text.
pub fn meta_label(ui: &mut egui::Ui, label: &str) {
    ui.label(
        RichText::new(label.to_uppercase())
            .size(text::MICRO)
            .color(tx(0.55))
            .extra_letter_spacing(text::MICRO * 0.04),
    );
}

// Draws a one pixel divider that fades out at both ends.
pub fn hairline(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    gradient(
        ui.painter(),
        rect,
        false,
        &[
            (0.0, Color32::TRANSPARENT),
            (0.12, tx(0.14)),
            (0.88, tx(0.14)),
            (1.0, Color32::TRANSPARENT),
        ],
    );
}

// Adds a row with a colored dot and wrapping text beside it.
pub fn bullet_row(ui: &mut egui::Ui, color: Color32, body: &str) {
    let width = ui.available_width();
    ui.horizontal_top(|row| {
        let line = text::SM * 1.5;
        let (dot, _) = row.allocate_exact_size(egui::vec2(5.0, line), egui::Sense::hover());
        row.painter().circle_filled(
            egui::pos2(dot.min.x + 2.5, dot.min.y + line / 2.0),
            2.5,
            color,
        );
        row.add_space(9.0);
        row.allocate_ui(egui::vec2(width - 14.0, 0.0), |col| {
            col.add(wrapped_label(body, text::SM, color, 1.5));
        });
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Notice,
    Danger,
    Plain,
}

impl Tone {
    // Returns the border and fill colors for this card tone.
    fn colors(self) -> (Color32, Color32) {
        match self {
            Tone::Notice => (NOTICE.gamma_multiply(0.26), NOTICE.gamma_multiply(0.06)),
            Tone::Danger => (DANGER.gamma_multiply(0.24), DANGER.gamma_multiply(0.06)),
            Tone::Plain => (tx(0.12), tx(0.04)),
        }
    }
}

// Draws a rounded card in the given tone and padding around the content, returning its result.
pub fn card<R>(ui: &mut egui::Ui, tone: Tone, pad: i8, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let (stroke, fill) = tone.colors();
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(pad))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        })
        .inner
}

// Draws a card with a caption and selectable, scrollable text for details like errors.
pub fn detail_box(ui: &mut egui::Ui, tone: Tone, label: &str, body: &str, max_height: f32) {
    card(ui, tone, 12, |card| {
        meta_label(card, label);
        card.add_space(5.0);
        egui::ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([false, true])
            .show(card, |text| {
                text.add(wrapped_label(body, text::SM, tx(0.82), 1.55).selectable(true));
            });
    });
}

// Draws a single-line text field in the glass style whose border brightens while focused.
pub fn text_field(ui: &mut egui::Ui, value: &mut String, size: egui::Vec2) -> egui::Response {
    const RADIUS: u8 = 8;
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let id = ui.make_persistent_id("peebify-text-field");
    let focused = ui.memory(|m| m.has_focus(id));
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS), tx(0.05));
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS),
        egui::Stroke::new(1.0, if focused { tx(0.55) } else { tx(0.16) }),
        egui::StrokeKind::Inside,
    );

    let inner = rect.shrink2(egui::vec2(11.0, 1.0));
    let mut field_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    field_ui.add_sized(
        inner.size(),
        egui::TextEdit::singleline(value)
            .id(id)
            .frame(egui::Frame::NONE)
            .text_color(tx(0.85))
            .font(egui::FontId::new(text::MD, egui::FontFamily::Proportional))
            .align(egui::Align2::LEFT_CENTER)
            .margin(egui::Margin::ZERO),
    )
}

// Draws an animated checkbox with its label and flips the value when clicked.
pub fn checkbox(ui: &mut egui::Ui, checked: &mut bool, label: &str) -> egui::Response {
    const BOX: f32 = 17.0;
    const GAP: f32 = 11.0;
    const RADIUS: u8 = 4;
    let font = egui::FontId::new(text::BASE, egui::FontFamily::Proportional);
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER));
    let size = egui::vec2(BOX + GAP + galley.size().x, BOX.max(galley.size().y));
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, true, *checked, label)
    });
    let ctx = ui.ctx().clone();
    let on = motion::flag(*checked);
    let hover = ctx.animate_bool_with_time(response.id, response.hovered(), 0.15);
    let fill = motion::tween(&ctx, response.id.with("fill"), on, Spec::new(160, Curve::Ease));
    let pop = motion::tween(&ctx, response.id.with("pop"), on, Spec::new(380, Curve::Spring));
    let draw = motion::tween(
        &ctx,
        response.id.with("draw"),
        on,
        if *checked {
            Spec::new(280, Curve::InOut).after(80)
        } else {
            Spec::new(120, Curve::Ease)
        },
    );

    let scale = if *checked && !motion::reduced() {
        0.9 + 0.1 * pop
    } else {
        1.0
    };
    let box_rect = egui::Rect::from_center_size(
        egui::pos2(rect.min.x + BOX / 2.0, rect.center().y),
        egui::vec2(BOX, BOX) * scale,
    );
    let painter = ui.painter();
    let idle_border = tx(0.32 + 0.23 * hover);
    let fill_color = lerp_color(Color32::from_white_alpha((14.0 * hover) as u8), Color32::WHITE, fill);
    painter.rect_filled(box_rect, CornerRadius::same(RADIUS), fill_color);
    painter.rect_stroke(
        box_rect,
        CornerRadius::same(RADIUS),
        egui::Stroke::new(1.0, lerp_color(idle_border, Color32::WHITE, fill)),
        egui::StrokeKind::Inside,
    );
    if draw > 0.001 {
        let origin = box_rect.center() - egui::vec2(5.5, 4.5) * scale;
        let at = |x: f32, y: f32| origin + egui::vec2(x, y) * scale;
        let points = partial_path(&[at(1.5, 4.6), at(4.5, 7.5), at(9.5, 1.5)], draw);
        if points.len() > 1 {
            painter.add(egui::Shape::line(points, egui::Stroke::new(2.0 * scale, INK)));
        }
    }
    let color = lerp_color(tx(0.90), Color32::WHITE, hover);
    painter.galley(
        egui::pos2(
            rect.min.x + BOX + GAP,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    focus_ring(painter, box_rect, RADIUS, response.has_focus());
    response
        .clone()
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response
}

// Adds a small muted note indented to line up with a checkbox label.
pub fn sub_note(ui: &mut egui::Ui, body: &str) {
    ui.horizontal_top(|row| {
        row.add_space(28.0);
        let width = row.available_width();
        row.allocate_ui(egui::vec2(width, 0.0), |col| {
            col.add(wrapped_label(body, text::XS, tx(0.56), 1.5));
        });
    });
}

struct Pill {
    text: Color32,
    text_hover: Color32,
    fill: Color32,
    fill_hover: Color32,
    stroke: Color32,
    stroke_hover: Color32,
    pad: f32,
    height: f32,
    min_width: f32,
}

// Draws a rounded button in the given pill colors, with hover and press motion.
fn pill_button(ui: &mut egui::Ui, label: &str, pill: Pill) -> egui::Response {
    let font = semibold_font(text::BODY);
    let enabled = ui.is_enabled();
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER));
    let size = egui::vec2(
        (galley.size().x + pill.pad * 2.0).max(pill.min_width),
        pill.height,
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());

    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));

    let t = ui
        .ctx()
        .animate_bool_with_time(response.id, enabled && response.hovered(), 0.15);
    let pressed = ui.ctx().animate_bool_with_time(
        response.id.with("press"),
        enabled && response.is_pointer_button_down_on(),
        0.12,
    );
    let rect = if motion::reduced() {
        rect
    } else {
        egui::Rect::from_center_size(rect.center(), rect.size() * (1.0 - 0.03 * pressed))
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), lerp_color(pill.fill, pill.fill_hover, t));
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        egui::Stroke::new(1.0, lerp_color(pill.stroke, pill.stroke_hover, t)),
        egui::StrokeKind::Inside,
    );
    let text_pos = rect.center() - galley.size() / 2.0;
    painter.galley(text_pos, galley, lerp_color(pill.text, pill.text_hover, t));
    focus_ring(painter, rect, 8, response.has_focus());

    if enabled {
        response
            .clone()
            .on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    response
}

// Draws the keyboard focus ring around a control when it has focus, otherwise nothing.
pub(super) fn focus_ring(painter: &egui::Painter, rect: egui::Rect, radius: u8, focused: bool) {
    if !focused {
        return;
    }
    painter.rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(radius + 2),
        egui::Stroke::new(1.5, tx(0.75)),
        egui::StrokeKind::Outside,
    );
}

// Returns the outlined, see-through pill style with the given padding and size.
fn secondary_pill(pad: f32, height: f32, min_width: f32) -> Pill {
    Pill {
        text: tx(0.78),
        text_hover: Color32::WHITE,
        fill: Color32::TRANSPARENT,
        fill_hover: tx(0.06),
        stroke: tx(0.20),
        stroke_hover: tx(0.34),
        pad,
        height,
        min_width,
    }
}

// Draws the white main button, or the outlined one while the page is disabled.
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    if !ui.is_enabled() {
        return secondary_button(ui, label);
    }
    pill_button(
        ui,
        label,
        Pill {
            text: INK,
            text_hover: INK,
            fill: Color32::WHITE,
            fill_hover: tx(0.88),
            stroke: Color32::WHITE,
            stroke_hover: Color32::WHITE,
            pad: 20.0,
            height: 38.0,
            min_width: 0.0,
        },
    )
}

// Draws the outlined secondary button.
pub fn secondary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    pill_button(ui, label, secondary_pill(20.0, 38.0, 0.0))
}

// Draws the outlined secondary button no narrower than the given width.
pub fn wide_secondary_button(ui: &mut egui::Ui, label: &str, min_width: f32) -> egui::Response {
    pill_button(ui, label, secondary_pill(20.0, 38.0, min_width))
}

// Draws a shorter outlined button with less padding.
pub fn small_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    pill_button(ui, label, secondary_pill(15.0, 36.0, 0.0))
}

// Draws the red-tinted button for destructive actions such as Uninstall.
pub fn danger_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    pill_button(
        ui,
        label,
        Pill {
            text: DANGER_TEXT,
            text_hover: DANGER_TEXT,
            fill: DANGER.gamma_multiply(0.09),
            fill_hover: DANGER.gamma_multiply(0.18),
            stroke: DANGER.gamma_multiply(0.70),
            stroke_hover: DANGER.gamma_multiply(0.95),
            pad: 24.0,
            height: 38.0,
            min_width: 0.0,
        },
    )
}

// Draws an underlined text link that brightens on hover.
pub fn link(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let font = egui::FontId::new(12.0, egui::FontFamily::Proportional);
    let color = tx(0.60);
    let galley = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font, color));
    let (rect, response) =
        ui.allocate_exact_size(galley.size() + egui::vec2(0.0, 4.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, label));
    let hovered = response.hovered();
    let color = if hovered { tx(0.85) } else { color };
    let painter = ui.painter();
    painter.galley(rect.min, galley, color);
    painter.line_segment(
        [
            egui::pos2(rect.min.x, rect.max.y - 1.0),
            egui::pos2(rect.max.x, rect.max.y - 1.0),
        ],
        egui::Stroke::new(1.0, if hovered { tx(0.55) } else { tx(0.28) }),
    );
    focus_ring(painter, rect, 2, response.has_focus());
    response
        .clone()
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response
}

pub const BAR_STEADY: Spec = Spec::new(160, Curve::Linear);

// Draws the progress bar with an eased fill and sheen, or a sliding band when the fraction is negative.
pub fn progress_bar(ui: &mut egui::Ui, id: egui::Id, fraction: f32, spec: Spec) {
    const HEIGHT: f32 = 6.0;
    const RADIUS: u8 = 3;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), HEIGHT),
        egui::Sense::hover(),
    );
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS), tx(0.10));

    if fraction < 0.0 {
        let width = rect.width() * 0.3;
        let travel = rect.width() + width;
        let t = (ui.input(|i| i.time) % 1.4) as f32 / 1.4;
        let x = rect.min.x - width + travel * t;
        let band = egui::Rect::from_min_max(
            egui::pos2(x.max(rect.min.x), rect.min.y),
            egui::pos2((x + width).min(rect.max.x), rect.max.y),
        );
        if band.width() > 0.5 {
            ui.painter()
                .rect_filled(band, CornerRadius::same(RADIUS), Color32::WHITE);
        }
        ui.ctx().request_repaint();
        return;
    }

    let eased = motion::tween(ui.ctx(), id, fraction.clamp(0.0, 1.0), spec);
    let mut fill = rect;
    fill.set_width((rect.width() * eased).max(rect.width() * 0.015).max(HEIGHT));
    ui.painter()
        .rect_filled(fill, CornerRadius::same(RADIUS), Color32::WHITE);

    if motion::reduced() {
        return;
    }
    let band = fill.width() * 0.35;
    let t = (ui.input(|i| i.time) % 1.6) as f32 / 1.6;
    let x = fill.min.x + band * (-1.0 + 3.86 * Curve::Sine.at(t));
    let sheen = egui::Rect::from_min_size(egui::pos2(x, fill.min.y), egui::vec2(band, HEIGHT));
    let shade = |a: f32| with_alpha(INK, a);
    gradient(
        &ui.painter().with_clip_rect(fill.shrink2(egui::vec2(1.0, 0.0))),
        sheen,
        false,
        &[(0.0, shade(0.0)), (0.5, shade(0.22)), (1.0, shade(0.0))],
    );
    ui.ctx().request_repaint();
}
