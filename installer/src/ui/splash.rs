// ------------ Update Window ------------
// The small window an update runs in, with its Download, Install and Restart steps, or a taller failure panel.
// Each reported step stays up for a moment, then the launcher starts under Restarting and the splash closes.

use eframe::egui::{self, Color32, CornerRadius, RichText};

use crate::ilog::ilog;
use crate::msg::{self, EngineEvent};
use crate::ui::{self, motion};
use crate::update::EngineWork;
use crate::win;

const WINDOW_TITLE: &str = "Peebify Launcher Update";
const SPLASH: [f32; 2] = [520.0, 232.0];
const FAILED_HEIGHT: f32 = 320.0;
const SPLASH_PAD_X: f32 = 28.0;
const SPLASH_PAD_TOP: f32 = 28.0;
const SPLASH_PAD_BOTTOM: f32 = 26.0;
const LAUNCHER_WAIT: std::time::Duration = std::time::Duration::from_millis(2500);
const UPDATE_FIRST_PHASE: &str = "Closing the launcher…";
const STEP_DWELL_MS: u32 = 300;
const STEP_DWELL: std::time::Duration = std::time::Duration::from_millis(STEP_DWELL_MS as u64);
const BAR_GLIDE: motion::Spec = motion::Spec::new(STEP_DWELL_MS, motion::Curve::Out);

pub struct SplashSpec {
    pub version: String,
    pub downgrade_from: Option<String>,
    pub relaunch: bool,
}

pub type Reopen = Box<dyn FnOnce() -> bool>;

impl SplashSpec {
    // Describes an update to the given version, noting a downgrade when it is older than the installed one.
    pub fn update(version: &str, installed: Option<&str>, relaunch: bool) -> Self {
        Self {
            version: version.to_string(),
            downgrade_from: installed.filter(|installed| is_older(version, installed)).map(str::to_string),
            relaunch,
        }
    }

    // Returns the splash title: downgrading to or updating to the version.
    fn title(&self) -> String {
        match &self.downgrade_from {
            Some(_) => format!("Downgrading to {}", self.version),
            None => format!("Updating to {}", self.version),
        }
    }
}

// Returns a comparable version key, ignoring trailing zeros and ranking pre-releases lower.
fn version_key(version: &str) -> (Vec<u64>, bool) {
    let version = version.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match version.find(['-', '+']) {
        Some(cut) => (&version[..cut], version[cut..].starts_with('-')),
        None => (version, false),
    };
    let mut parts: Vec<u64> = core
        .split('.')
        .map(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0))
        .collect();
    while parts.last() == Some(&0) && parts.len() > 1 {
        parts.pop();
    }
    (parts, !pre)
}

// Tells whether one version is older than another, comparing their numbers.
pub fn is_older(candidate: &str, than: &str) -> bool {
    version_key(candidate) < version_key(than)
}

// Starts the update work and shows its splash, waiting without a window when it cannot open.
pub fn run(spec: SplashSpec, work: EngineWork, reopen: Reopen) -> eframe::Result<i32> {
    let pending = std::rc::Rc::new(std::cell::RefCell::new(Some(ui::spawn_engine(work))));
    let rx_slot = pending.clone();

    let result = ui::run_window(WINDOW_TITLE, SPLASH, move |ctx, outcome| {
        Box::new(SplashApp {
            logo: ui::load_logo(ctx),
            title: spec.title(),
            spec,
            rx: rx_slot.borrow_mut().take(),
            pacer: ui::Pacer::paced(UPDATE_FIRST_PHASE, STEP_DWELL),
            error: None,
            restart_at: None,
            closing: false,
            reopen: Some(reopen),
            launcher_shown: None,
            copied: ui::Copied::default(),
            chrome: ui::Chrome::default(),
            grown: false,
            outcome,
        })
    });
    let Err(e) = result else {
        return result;
    };
    let Some(rx) = pending.borrow_mut().take() else {
        return Err(e);
    };
    ilog!("{WINDOW_TITLE}: the window could not open ({e}), running without it");
    Ok(wait_without_window(rx))
}

// Waits for the update work to finish with no window and returns its exit code.
fn wait_without_window(rx: std::sync::mpsc::Receiver<EngineEvent>) -> i32 {
    let result = rx
        .iter()
        .find_map(|event| match event {
            EngineEvent::Finished => Some(Ok(())),
            EngineEvent::Cancelled => Some(Err(msg::EngineError::Cancelled)),
            EngineEvent::Failed(e) => Some(Err(msg::EngineError::Failed(e))),
            _ => None,
        })
        .unwrap_or_else(|| Err(msg::EngineError::Failed("the update stopped without a result".into())));
    crate::engine_exit_code(result, WINDOW_TITLE)
}

struct SplashApp {
    logo: Option<egui::TextureHandle>,
    title: String,
    spec: SplashSpec,
    rx: Option<std::sync::mpsc::Receiver<EngineEvent>>,
    pacer: ui::Pacer,
    error: Option<String>,
    restart_at: Option<std::time::Instant>,
    closing: bool,
    reopen: Option<Reopen>,
    launcher_shown: Option<win::NamedEvent>,
    copied: ui::Copied,
    chrome: ui::Chrome,
    grown: bool,
    outcome: std::rc::Rc<std::cell::Cell<i32>>,
}

impl SplashApp {
    // Handles the engine's events, recording a failure or closing on cancel.
    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Some(event) = ui::next_event(&mut self.rx, &mut self.pacer) {
            match event {
                EngineEvent::Warning(w) => ilog!("update warning: {w}"),
                EngineEvent::Finished => self.pacer.finish_as("Done"),
                EngineEvent::Cancelled => {
                    self.outcome.set(crate::exit::CANCELLED);
                    self.close_once(ctx);
                }
                EngineEvent::Failed(e) => {
                    self.error = Some(e);
                    self.outcome.set(crate::exit::FAILED);
                }
                EngineEvent::Status { .. } | EngineEvent::Committed => {}
            }
        }
    }

    // Closes the splash the first time it is asked, ignoring repeats.
    fn close_once(&mut self, ctx: &egui::Context) {
        if !self.closing {
            self.closing = true;
            ui::close(ctx);
        }
    }

    // Starts the updated launcher once and watches for the signal that its window is showing.
    fn start_launcher(&mut self) {
        let Some(reopen) = self.reopen.take() else {
            return;
        };
        let shown = win::NamedEvent::unset(win::LAUNCHER_SHOWN_EVENT);
        if reopen() {
            self.launcher_shown = shown;
        }
    }
}

impl eframe::App for SplashApp {
    // Gives the window's clear color so the glass background shows through.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        ui::clear_color()
    }

    // Draws a frame, blocks closing while work runs, and restarts the launcher or closes when done.
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        self.chrome.apply();
        self.drain_events(ctx);
        if self.rx.is_some() && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.pacer.tick();
        if self.error.is_none() && self.rx.is_none() && self.pacer.settled() {
            if !self.spec.relaunch {
                self.close_once(ctx);
            } else {
                let at = *self.restart_at.get_or_insert_with(std::time::Instant::now);
                self.start_launcher();
                let shown = self.launcher_shown.as_ref().is_some_and(win::NamedEvent::is_set);
                if shown || at.elapsed() >= LAUNCHER_WAIT {
                    self.close_once(ctx);
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
            }
        }
        let failed = self.error.is_some();
        if failed && !self.grown {
            self.grown = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(SPLASH[0], FAILED_HEIGHT)));
        }
        let restarting = self.restart_at.is_some();
        if !failed {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }

        let dim = if failed || restarting { 0.0 } else { 0.08 };
        compact(root, dim, failed, |body| {
            if failed {
                self.failure_panel(body, ctx);
            } else {
                self.progress_panel(body, restarting);
            }
        });
    }
}

impl SplashApp {
    // Draws the logo, title and large percent, then the steps with Download already done, the readout and the bar.
    fn progress_panel(&mut self, body: &mut egui::Ui, restarting: bool) {
        let percent = if restarting { 100.0 } else { self.pacer.percent() };
        body.horizontal(|row| {
            row.spacing_mut().item_spacing.x = 0.0;
            if let Some(logo) = &self.logo {
                let (rect, _) = row.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
                egui::Image::new(logo).corner_radius(egui::CornerRadius::same(10)).paint_at(row, rect);
                row.add_space(14.0);
            }
            let title = if restarting { "Restarting" } else { self.title.as_str() };
            row.label(ui::semibold(title, 16.0));
            if !restarting && percent >= 0.0 {
                row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |row| {
                    row.add_space(40.0);
                    ui::percent_figure(row, percent);
                });
            }
        });

        let phase = if restarting { "Reopening the launcher".to_string() } else { self.pacer.phase().to_string() };
        let stage = if restarting { 3 } else { 2 };
        ui::footer(body, |foot| {
            paint_steps(foot, stage);
            foot.add_space(26.0);
            foot.horizontal(|row| {
                row.label(RichText::new(phase).size(12.0).color(ui::tx(0.80)));
                if !restarting {
                    row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |row| {
                        row.label(RichText::new(format!("Step {stage} of 3")).size(12.0).color(ui::tx(0.55)));
                    });
                }
            });
            foot.add_space(12.0);
            ui::progress_bar(foot, egui::Id::unique("splash-progress"), ui::bar_fraction(percent), BAR_GLIDE);
        });
    }

    // Draws the update failed panel with its icon, advice, the raw details and the close actions.
    fn failure_panel(&mut self, body: &mut egui::Ui, ctx: &egui::Context) {
        let err = self.error.clone().unwrap_or_default();
        body.horizontal(|row| {
            row.spacing_mut().item_spacing.x = 0.0;
            let (tile, _) = row.allocate_exact_size(egui::vec2(38.0, 38.0), egui::Sense::hover());
            paint_failure_icon(row.painter(), tile);
            row.add_space(14.0);
            row.label(ui::semibold("Update failed", 16.0));
        });
        let friendly = ui::friendly_error(&err);
        body.scope(|g| {
            g.add_space(18.0);
            egui::ScrollArea::vertical()
                .max_height((g.available_height() - ui::ACTIONS_RESERVE).max(20.0))
                .auto_shrink([false, true])
                .show(g, |text| {
                    if !friendly.is_empty() {
                        ui::paragraph(text, friendly, 12.0, ui::tx(0.72), 464.0);
                        text.add_space(10.0);
                    }
                    egui::Frame::new()
                        .fill(Color32::from_black_alpha(77))
                        .stroke(egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(239, 68, 68, 102)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 10))
                        .show(text, |details| {
                            details.set_width(details.available_width());
                            let line = RichText::new(&err).font(ui::mono_font(ui::text::SM)).color(ui::tx(0.60));
                            details.add(egui::Label::new(line).wrap().selectable(true));
                        });
                });
        });

        if let Some(ui::Failure::Close) = ui::failure_actions(body, &mut self.copied, &err, false) {
            self.close_once(ctx);
        }
    }
}

// Draws the Download, Install and Restart steps: done ones checked, the current one ringed, the rest hollow.
fn paint_steps(ui_: &mut egui::Ui, current: usize) {
    const DOT: f32 = 16.0;
    let (rect, _) = ui_.allocate_exact_size(egui::vec2(ui_.available_width(), DOT), egui::Sense::hover());
    let painter = ui_.painter();
    let mut x = rect.min.x;
    for (i, label) in ["Download", "Install", "Restart"].into_iter().enumerate() {
        let step = i + 1;
        let center = egui::pos2(x + DOT / 2.0, rect.center().y);
        let (font, color) = if step < current {
            painter.circle_filled(center, DOT / 2.0, Color32::from_rgb(0xea, 0xea, 0xec));
            let at = |px: f32, py: f32| center + egui::vec2(px - 12.0, py - 12.0) * (10.0 / 24.0);
            let check = vec![at(20.0, 6.0), at(9.0, 17.0), at(4.0, 12.0)];
            painter.add(egui::Shape::line(check, egui::Stroke::new(1.5, Color32::from_rgb(0x12, 0x12, 0x16))));
            (egui::FontId::new(ui::text::SM, egui::FontFamily::Proportional), ui::tx(0.70))
        } else if step == current {
            painter.circle_stroke(center, DOT / 2.0 - 0.75, egui::Stroke::new(1.5, Color32::WHITE));
            painter.circle_filled(center, 3.0, Color32::WHITE);
            (ui::semibold_font(ui::text::SM), Color32::WHITE)
        } else {
            painter.circle_stroke(center, DOT / 2.0 - 0.75, egui::Stroke::new(1.5, ui::tx(0.30)));
            (egui::FontId::new(ui::text::SM, egui::FontFamily::Proportional), ui::tx(0.55))
        };
        let galley = painter.layout_no_wrap(label.to_owned(), font, color);
        let width = galley.size().x;
        painter.galley(egui::pos2(x + DOT + 7.0, rect.center().y - galley.size().y / 2.0), galley, color);
        x += DOT + 7.0 + width + 20.0;
    }
}

// Paints the red tile with an alert circle that stands in for the logo on the failure panel.
fn paint_failure_icon(painter: &egui::Painter, tile: egui::Rect) {
    painter.rect_filled(tile, CornerRadius::same(10), Color32::from_rgba_unmultiplied(239, 68, 68, 46));
    let ink = Color32::from_rgb(0xfc, 0xa5, 0xa5);
    let c = tile.center();
    let pen = egui::Stroke::new(1.5, ink);
    painter.circle_stroke(c, 7.5, pen);
    painter.line_segment([c + egui::vec2(0.0, -3.0), c], pen);
    painter.circle_filled(c + egui::vec2(0.0, 3.0), 0.9, ink);
}

// Lays out the compact splash with its blurred wallpaper, dim, titlebar buttons and padded body.
fn compact(root: &mut egui::Ui, dim: f32, closable: bool, body: impl FnOnce(&mut egui::Ui)) {
    let ctx = &root.ctx().clone();
    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui_| {
        let rect = ui_.max_rect();
        let painter = ui_.painter().with_clip_rect(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, ui::BG);
        if let Some(wall) = ui::wallpaper(ctx, true) {
            let dest = rect.expand(30.0);
            let uv = ui::cover_uv(wall.color.size_vec2(), dest, (0.20, 0.40));
            painter.image(wall.color.id(), dest, uv, Color32::WHITE);
        }
        ui::gradient(&painter, rect, false, &[(0.0, ui::scrim_color(0.60)), (1.0, ui::scrim_color(0.88))]);
        let dim =
            motion::tween(ctx, egui::Id::unique("peebify-splash-dim"), dim, motion::Spec::new(900, motion::Curve::Out));
        if dim > 0.001 {
            painter.rect_filled(rect, CornerRadius::ZERO, ui::scrim_color(dim));
        }

        ui::drag_strip(ui_, ctx, egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 42.0)), "titlebar-drag");
        ui::minimize_button(ui_, ctx, rect);
        ui::close_button(ui_, ctx, rect, closable);

        let inner = egui::Rect::from_min_max(
            rect.min + egui::vec2(SPLASH_PAD_X, SPLASH_PAD_TOP),
            rect.max - egui::vec2(SPLASH_PAD_X, SPLASH_PAD_BOTTOM),
        );
        let mut body_ui =
            ui_.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
        body_ui.spacing_mut().item_spacing.y = 0.0;
        body(&mut body_ui);
        ui::hold_close(ctx, closable);
    });
}

#[cfg(test)]
mod tests {
    use super::{is_older, SplashSpec};

    #[test]
    fn older_versions_are_detected_numerically() {
        assert!(is_older("5.0.0", "5.0.1"));
        assert!(is_older("5.0.9", "5.0.10"));
        assert!(is_older("5.1.0-beta.2", "5.1.0"));
        assert!(!is_older("5.0.1", "5.0.1"));
        assert!(!is_older("5.0", "5.0.0"));
        assert!(!is_older("5.1.0", "5.0.10"));
    }

    #[test]
    fn only_a_lower_target_is_a_downgrade() {
        let down = SplashSpec::update("5.0.0", Some("5.0.1"), true);
        assert_eq!(down.downgrade_from.as_deref(), Some("5.0.1"));
        assert_eq!(down.title(), "Downgrading to 5.0.0");

        let up = SplashSpec::update("5.0.1", Some("5.0.0"), true);
        assert_eq!(up.downgrade_from, None);
        assert_eq!(up.title(), "Updating to 5.0.1");

        assert_eq!(SplashSpec::update("5.0.1", None, true).downgrade_from, None);
    }
}
