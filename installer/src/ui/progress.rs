// ------------ Progress Pacing And Engine Thread ------------
// Progress pacing, the engine thread and the failure page shared by the setup windows.
// Each phase stays on screen for a moment so fast ones do not flicker past.

use eframe::egui::{self, RichText};

use super::widgets::{
    action_row, bullet_row, card, detail_box, footer, link, paragraph, primary_button, progress_bar, secondary_button,
    wide_secondary_button, Tone, BAR_STEADY,
};
use super::{apply_theme, page_title, prewarm, text, tx, viewport, DANGER_TEXT, NOTICE};

// Folds an engine phase into the step the progress screen names, or nothing for silent ones.
pub fn step_label(phase: &str) -> Option<&str> {
    Some(match phase {
        "Verifying installer…" => return None,
        "Closing Peebify Launcher…" => "Closing the launcher…",
        "Copying files…" | "Writing uninstaller…" | "Installing files…" => "Copying files…",
        "Registering with Windows…" | "Creating shortcuts…" => "Creating shortcuts…",
        "Checking Visual C++ runtime…" | "Finishing up…" => "Finishing up…",
        "Removing files…" | "Removing shortcuts and registry entries…" => "Removing files…",
        "Removing installed games…" => "Removing game files…",
        "Removing settings and data…" => "Removing settings & mods…",
        other => other,
    })
}

pub struct Pacer {
    phase: String,
    percent: f32,
    queue: std::collections::VecDeque<(String, f32)>,
    shown_at: std::time::Instant,
    dwell: std::time::Duration,
    reported: bool,
    finished: bool,
}

const PHASE_DWELL: std::time::Duration = std::time::Duration::from_millis(200);

impl Pacer {
    // Starts a pacer on the given phase at zero percent, already counting as shown.
    pub fn new(initial: impl Into<String>) -> Self {
        Self {
            phase: initial.into(),
            percent: 0.0,
            queue: std::collections::VecDeque::new(),
            shown_at: std::time::Instant::now(),
            dwell: PHASE_DWELL,
            reported: true,
            finished: false,
        }
    }

    // Starts a pacer with its own hold time whose first reported phase is shown right away.
    pub fn paced(initial: impl Into<String>, dwell: std::time::Duration) -> Self {
        Self { dwell, reported: false, ..Self::new(initial) }
    }

    // Queues a new phase, or moves the percent of the latest one when the phase is unchanged.
    pub fn push(&mut self, phase: String, percent: f32) {
        let current = self.queue.back().map(|(p, _)| p).unwrap_or(&self.phase);
        if current == &phase {
            self.advance(percent);
            return;
        }
        self.queue.push_back((phase, percent));
    }

    // Updates the percent of the newest phase, queued or on screen.
    pub fn advance(&mut self, percent: f32) {
        match self.queue.back_mut() {
            Some(last) => last.1 = percent,
            None => {
                self.percent = percent;
                self.reported = true;
            }
        }
    }

    // Takes an engine progress report, showing its step name or only moving the percent.
    pub fn report(&mut self, phase: &str, percent: f32) {
        match step_label(phase) {
            Some(label) => self.push(label.to_string(), percent),
            None => self.advance(percent),
        }
    }

    // Marks the work done, closing with Finishing up at a hundred percent.
    pub fn finish(&mut self) {
        self.finish_as("Finishing up…");
    }

    // Marks the work done, adding the given closing phase unless the last one already reached a hundred.
    pub fn finish_as(&mut self, closing: &str) {
        self.finished = true;
        let last = self.queue.back().map(|(_, p)| *p).unwrap_or(self.percent);
        if last < 100.0 {
            self.push(closing.to_string(), 100.0);
        }
        self.advance(100.0);
    }

    // Tells whether the phase on screen must stay a little longer.
    fn held(&self) -> bool {
        self.reported && self.shown_at.elapsed() < self.dwell
    }

    // Moves on to queued phases whose turn has come, called once per frame.
    pub fn tick(&mut self) {
        while !self.held() {
            let Some((phase, percent)) = self.queue.pop_front() else {
                break;
            };
            self.phase = phase;
            self.percent = percent;
            self.shown_at = std::time::Instant::now();
            self.reported = true;
        }
    }

    // Returns the phase now on screen.
    pub fn phase(&self) -> &str {
        &self.phase
    }

    // Returns the percent now on screen.
    pub fn percent(&self) -> f32 {
        self.percent
    }

    // Tells whether every queued phase has been shown and held.
    pub fn caught_up(&self) -> bool {
        self.queue.is_empty() && !self.held()
    }

    // Tells whether the work finished and the screen has shown every phase of it.
    pub fn settled(&self) -> bool {
        self.finished && self.caught_up()
    }
}

// Draws a progress label with its percent on the right, leaving the percent out when unknown.
pub fn progress_readout(ui: &mut egui::Ui, label: &str, percent: f32, label_size: f32, pct_size: f32) {
    ui.horizontal(|row| {
        row.label(RichText::new(label).size(label_size).color(tx(0.85)));
        if percent >= 0.0 {
            row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |row| {
                row.label(
                    RichText::new(format!("{}%", percent.round() as i32))
                        .size(pct_size)
                        .color(tx(0.55)),
                );
            });
        }
    });
}

// Draws the progress label, percent and bar as one block.
pub fn progress_block(ui: &mut egui::Ui, id: &'static str, label: &str, percent: f32) {
    ui.scope(|g| {
        g.add_space(26.0);
        progress_readout(g, label, percent, text::BASE, 12.0);
        g.add_space(10.0);
        progress_bar(g, egui::Id::unique(id), bar_fraction(percent), BAR_STEADY);
    });
}

// Draws the warnings in a notice card that scrolls past the given height.
pub fn warnings_card(ui: &mut egui::Ui, warnings: &[String], max_height: f32) {
    card(ui, Tone::Notice, 13, |card| {
        egui::ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([false, true])
            .show(card, |list| {
                for (i, warning) in warnings.iter().enumerate() {
                    if i > 0 {
                        list.add_space(10.0);
                    }
                    bullet_row(list, NOTICE, warning);
                }
            });
    });
}

// Opens a setup window, runs it until it closes, and returns the exit code it set.
pub fn run_window(
    title: &str,
    size: [f32; 2],
    build: impl FnOnce(&egui::Context, std::rc::Rc<std::cell::Cell<i32>>) -> Box<dyn eframe::App> + 'static,
) -> eframe::Result<i32> {
    let options = eframe::NativeOptions {
        viewport: viewport(size),
        centered: true,
        ..Default::default()
    };
    let outcome = std::rc::Rc::new(std::cell::Cell::new(crate::exit::OK));
    let slot = outcome.clone();
    prewarm();
    eframe::run_native(
        title,
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx);
            Ok(build(&cc.egui_ctx, slot))
        }),
    )?;
    Ok(outcome.get())
}

// Runs install or uninstall work on its own thread, ending its events with the outcome.
pub fn spawn_engine(
    work: impl FnOnce(&crate::msg::EventSink) -> Result<(), crate::msg::EngineError> + Send + 'static,
) -> std::sync::mpsc::Receiver<crate::msg::EngineEvent> {
    use crate::msg::{EngineError, EngineEvent};
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = work(&tx);
        let _ = match result {
            Ok(()) => tx.send(EngineEvent::Finished),
            Err(EngineError::Cancelled) => tx.send(EngineEvent::Cancelled),
            Err(EngineError::Failed(e)) => tx.send(EngineEvent::Failed(e)),
        };
    });
    rx
}

// Feeds progress reports to the pacer and returns the next other event, dropping the channel at the end.
pub fn next_event(
    rx: &mut Option<std::sync::mpsc::Receiver<crate::msg::EngineEvent>>,
    pacer: &mut Pacer,
) -> Option<crate::msg::EngineEvent> {
    use crate::msg::EngineEvent;
    loop {
        let event = rx.as_ref()?.try_recv().ok()?;
        match event {
            EngineEvent::Status { phase, percent } => pacer.report(&phase, percent),
            EngineEvent::Finished | EngineEvent::Cancelled | EngineEvent::Failed(_) => {
                *rx = None;
                return Some(event);
            }
            other => return Some(other),
        }
    }
}

// Tells whether an error text carries exactly the given Windows error code.
fn has_os_error(lower: &str, code: u32) -> bool {
    lower.match_indices("os error ").any(|(at, needle)| {
        let digits: String = lower[at + needle.len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse::<u32>() == Ok(code)
    })
}

// Returns plain advice for common install errors, or an empty text when none fits.
pub fn friendly_error(raw: &str) -> &'static str {
    let lower = raw.to_lowercase();
    if has_os_error(&lower, 5) || lower.contains("access is denied") {
        "Windows or security software blocked a file setup needed. Close Peebify \
         Launcher and any running game, allow setup in your antivirus, or choose a \
         different folder, then try again."
    } else if has_os_error(&lower, 112) || lower.contains("not enough space") {
        "The drive ran out of space partway through. \
         Free some room, or install to another drive, and try again."
    } else if has_os_error(&lower, 32) || lower.contains("being used by another process") {
        "A file setup needed was in use. Close Peebify Launcher and any running \
         game, then try again."
    } else if lower.contains("checksum") || lower.contains("corrupt") {
        "The download is damaged. Download setup again from peebify.net. \
         A partial download is the usual cause."
    } else {
        ""
    }
}

// Turns a percent into a bar fraction, keeping unknown progress negative.
pub fn bar_fraction(percent: f32) -> f32 {
    if percent < 0.0 {
        percent
    } else {
        percent / 100.0
    }
}

// Returns the launcher's logs folder, where the setup log lives.
pub fn log_dir() -> Option<std::path::PathBuf> {
    crate::consts::user_data_dir().map(|d| d.join("logs"))
}

#[derive(Default)]
pub struct Copied {
    at: Option<std::time::Instant>,
}

impl Copied {
    // Remembers that the details were just copied.
    pub fn mark(&mut self) {
        self.at = Some(std::time::Instant::now());
    }

    // Returns Copied for a moment after copying, then Copy details again.
    pub fn label(&self, ctx: &egui::Context) -> &'static str {
        const SHOWN: std::time::Duration = std::time::Duration::from_millis(1400);
        match self.at {
            Some(at) if at.elapsed() < SHOWN => {
                ctx.request_repaint_after(SHOWN - at.elapsed());
                "Copied"
            }
            _ => "Copy details",
        }
    }
}

pub enum Failure {
    Retry,
    Close,
}

// Draws the failure page with details, advice and actions, returning the choice the user made.
pub fn failure_page(
    ui: &mut egui::Ui,
    copied: &mut Copied,
    err: &str,
    title: &str,
    note: Option<&str>,
    retry: bool,
) -> Option<Failure> {
    page_title(ui, 12.0, title, 26.0);
    let friendly = friendly_error(err);
    ui.scope(|g| {
        g.add_space(18.0);
        detail_box(g, Tone::Danger, "Details", err, 170.0);
        if !friendly.is_empty() {
            g.add_space(10.0);
            paragraph(g, friendly, text::XS, tx(0.62), 400.0);
        }
        if let Some(note) = note {
            g.add_space(10.0);
            paragraph(g, note, text::XS, DANGER_TEXT, 400.0);
        }
    });
    failure_actions(ui, copied, err, retry)
}

// Draws the copy, log, retry and close actions, returning retry or close when chosen.
pub fn failure_actions(
    ui: &mut egui::Ui,
    copied: &mut Copied,
    err: &str,
    retry: bool,
) -> Option<Failure> {
    let ctx = ui.ctx().clone();
    let copy_label = copied.label(&ctx);
    let (mut copy, mut open_log, mut again, mut close) = (false, false, false, false);
    footer(ui, |foot| {
        foot.scope(|foot| {
            action_row_split(
                foot,
                |left| {
                    copy = wide_secondary_button(left, copy_label, 116.0).clicked();
                    left.add_space(14.0);
                    open_log = link(left, "Open log").clicked();
                },
                |right| {
                    if retry {
                        again = primary_button(right, "Retry").clicked();
                        right.add_space(10.0);
                        close = secondary_button(right, "Close").clicked();
                    } else {
                        close = primary_button(right, "Close").clicked();
                    }
                },
            );
        });
    });
    if copy {
        ctx.copy_text(err.to_string());
        copied.mark();
    } else if open_log {
        open_log_folder();
    } else if again {
        return Some(Failure::Retry);
    } else if close {
        return Some(Failure::Close);
    }
    None
}

// Lays out an action row with one group on the left and one on the right.
pub fn action_row_split(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    action_row(ui, false, |row| {
        left(row);
        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

// Opens the logs folder in Explorer.
pub fn open_log_folder() {
    if let Some(dir) = log_dir() {
        crate::win::open_folder(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::{friendly_error, step_label, Pacer};

    #[test]
    fn access_denied_never_suggests_administrator() {
        for raw in ["Access is denied. (os error 5)", "rename failed: ACCESS IS DENIED"] {
            let msg = friendly_error(raw);
            assert!(msg.contains("security software"));
            assert!(!msg.to_lowercase().contains("administrator"));
        }
    }

    #[test]
    fn os_error_codes_match_exactly() {
        for raw in [
            "copy failed: The network path was not found. (os error 53)",
            "read failed: An unexpected network error occurred. (os error 59)",
            "write failed (os error 320)",
            "write failed (os error 1120)",
        ] {
            assert_eq!(friendly_error(raw), "", "{raw}");
        }
        assert!(friendly_error("write failed (os error 112)").contains("ran out of space"));
        assert!(friendly_error("rename failed (os error 32)").contains("in use"));
        assert!(friendly_error("os error 5").contains("security software"));
    }

    #[test]
    fn finish_does_not_follow_done_with_finishing_up() {
        let mut pacer = Pacer::new("Preparing…");
        pacer.push("Done".to_string(), 100.0);
        pacer.finish();
        assert_eq!(pacer.queue.back().map(|(p, _)| p.as_str()), Some("Done"));

        let mut pacer = Pacer::new("Preparing…");
        pacer.push("Copying…".to_string(), 60.0);
        pacer.finish();
        assert_eq!(
            pacer.queue.back().map(|(p, pct)| (p.as_str(), *pct)),
            Some(("Finishing up…", 100.0))
        );
    }

    #[test]
    fn engine_phases_collapse_into_the_four_install_steps() {
        let mut pacer = Pacer::new("Copying files…");
        for (phase, pct) in [
            ("Verifying installer…", 2.0),
            ("Copying files…", 30.0),
            ("Writing uninstaller…", 68.0),
            ("Installing files…", 72.0),
            ("Registering with Windows…", 78.0),
            ("Creating shortcuts…", 82.0),
            ("Checking Visual C++ runtime…", 92.0),
            ("Finishing up…", 98.0),
        ] {
            pacer.report(phase, pct);
        }
        let labels: Vec<&str> = pacer.queue.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(labels, ["Creating shortcuts…", "Finishing up…"]);
        assert_eq!(pacer.queue.back().map(|(_, pct)| *pct), Some(98.0));
        assert_eq!(pacer.percent(), 72.0);
    }

    #[test]
    fn unknown_phases_pass_through_and_verification_is_silent() {
        assert_eq!(
            step_label("Downloading Visual C++ runtime…"),
            Some("Downloading Visual C++ runtime…")
        );        assert_eq!(step_label("Verifying installer…"), None);
        assert_eq!(step_label("Removing installed games…"), Some("Removing game files…"));
    }

    #[test]
    fn steps_done_before_the_window_drew_still_show_one_by_one_for_the_dwell() {
        let dwell = std::time::Duration::from_millis(40);
        let mut pacer = Pacer::paced("Closing the launcher…", dwell);
        for (phase, pct) in [
            ("Verifying update…", 10.0),
            ("Closing the launcher…", 40.0),
            ("Installing update…", 60.0),
            ("Installing update…", 85.0),
            ("Done", 100.0),
        ] {
            pacer.report(phase, pct);
        }
        pacer.finish_as("Done");
        pacer.tick();
        assert_eq!((pacer.phase(), pacer.percent()), ("Verifying update…", 10.0));
        let started = std::time::Instant::now();
        let mut shown = vec![(pacer.phase().to_string(), pacer.percent())];
        while !pacer.settled() {
            std::thread::sleep(std::time::Duration::from_millis(2));
            pacer.tick();
            if shown.last().map(|(phase, _)| phase.as_str()) != Some(pacer.phase()) {
                shown.push((pacer.phase().to_string(), pacer.percent()));
            }
        }
        let labels: Vec<(&str, f32)> = shown.iter().map(|(phase, pct)| (phase.as_str(), *pct)).collect();
        let expected =
            [("Verifying update…", 10.0), ("Closing the launcher…", 40.0), ("Installing update…", 85.0), ("Done", 100.0)];
        assert_eq!(labels, expected);
        assert!(started.elapsed() >= dwell * 4);
    }
}
