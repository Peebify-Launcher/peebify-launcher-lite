// ------------ Mod Progress Row ------------
// A thin progress bar with a message that shows while a mod is being downloaded or installed for this game.

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::NodeId;

use crate::views::app::Cx;
use crate::views::components::ui::panels::{BarSize, ProgressBar, ProgressProps};
use crate::views::components::ui::{flow, label, plain_text, plate};
use crate::views::lib::ipc_mods::ModProgress;
use crate::views::store::Changed;
use crate::views::theme::{self, white, RADIUS_UI};

// ------------ Shown Progress ------------
// Only the progress of the game on screen shows, clamped to 0..100 and rounded for its label.

// Returns the message and percent to show, only for this game, kept between 0 and 100.
pub fn shown_progress<'a>(progress: Option<&'a ModProgress>, game: &str) -> Option<(&'a str, f32)> {
    let progress = progress.filter(|progress| progress.game_id == game)?;
    let percent = if progress.percentage.is_nan() { 0.0 } else { progress.percentage.clamp(0.0, 100.0) };
    Some((progress.message.as_str(), percent as f32))
}

// ------------ The Row ------------
// A faint box (hairline white/8 over white/4) with the message and its percent above a small bar. Nothing takes room
// while no mod of this game is installing; a new install starts a fresh bar.

struct Shown {
    message: NodeId,
    percent: NodeId,
    bar: ProgressBar,
}

pub struct ModProgressRow {
    pub node: NodeId,
    shown: Option<Shown>,
}

impl ModProgressRow {
    // Returns the store changes the row redraws on.
    pub fn reads() -> Changed {
        Changed::MODS
    }

    // Plants the row hidden and shows it at once when this game has an install running.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, game: &str) -> ModProgressRow {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)));
                scene.set_style(node, hidden());
                node
            }
            None => parent,
        };
        let mut row = ModProgressRow { node, shown: None };
        row.update(cx, game);
        row
    }

    // Shows or updates the progress for this game, hiding the row when no install is running.
    pub fn update(&mut self, cx: &mut Cx<'_>, game: &str) {
        let progress = shown_progress(cx.stores.mods.progress.as_ref(), game).map(|(text, at)| (text.to_string(), at));
        match (progress, self.shown.take()) {
            (Some((message, percent)), kept) => {
                let shown = match kept {
                    Some(shown) => shown,
                    None => self.show(cx, &message, percent),
                };
                self.shown = Some(self.dress(cx, shown, message, percent));
            }
            (None, Some(shown)) => {
                shown.bar.remove(cx);
                if let Some(scene) = cx.scene() {
                    scene.remove(shown.message);
                    scene.remove(shown.percent);
                    scene.set_style(self.node, hidden());
                }
            }
            (None, None) => {}
        }
    }

    // Passes an event to the progress bar, telling whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.shown.as_mut().is_some_and(|shown| shown.bar.event(cx, event))
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Opens the row and plants its message, percent and a fresh bar.
    fn show(&self, cx: &mut Cx<'_>, message: &str, percent: f32) -> Shown {
        let (text, number) = match cx.scene() {
            Some(scene) => {
                scene.set_style(self.node, card());
                let line = scene.add(self.node, Content::Group);
                let margin = Edges { bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(line, Style { align: Align::Center, justify: Align::Between, margin, ..flow() });
                let text = scene.add(line, plain_text());
                let number = scene.add(line, plain_text());
                scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                let margin = Edges { left: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(number, Style { margin, shrink: 0.0, ..flow() });
                (text, number)
            }
            None => (self.node, self.node),
        };
        let props =
            ProgressProps { value: percent, size: BarSize::Sm, aria: Some(message.to_string()), compact: false };
        let bar = ProgressBar::plant(cx, self.node, props);
        Shown { message: text, percent: number, bar }
    }

    // Writes the message and rounded percent and moves the bar.
    fn dress(&self, cx: &mut Cx<'_>, mut shown: Shown, message: String, percent: f32) -> Shown {
        if let Some(scene) = cx.scene() {
            let mut text = label(&message, theme::sans(12.5, 400), white(0.6));
            text.trim = Trim::Ellipsis;
            scene.set_content(shown.message, Content::Text(text));
            let mut number = label(&format!("{}%", percent.round()), theme::sans(12.5, 400), white(0.6));
            number.tabular = true;
            scene.set_content(shown.percent, Content::Text(number));
        }
        let props = ProgressProps { value: percent, size: BarSize::Sm, aria: Some(message), compact: false };
        shown.bar.set(cx, props);
        shown
    }
}

// Returns the row's box style with its padding and bottom margin.
fn card() -> Style {
    let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { top: 13.0, right: 17.0, bottom: 13.0, left: 17.0 };
    Style { direction: Direction::Column, margin, padding, ..flow() }
}

// Returns the row's style while it takes no room.
fn hidden() -> Style {
    Style { display: Display::None, ..card() }
}

// ------------ Tests ------------
// Only this game's install shows, and its percent stays in range.

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(game: &str, percentage: f64) -> ModProgress {
        ModProgress {
            game_id: game.to_string(),
            message: "Installing".to_string(),
            percentage,
            done: false,
            failed: false,
        }
    }

    #[test]
    fn only_this_games_install_shows_and_its_percent_stays_in_range() {
        assert_eq!(shown_progress(None, "wuwa"), None);
        assert_eq!(shown_progress(Some(&progress("zzz", 40.0)), "wuwa"), None);
        assert_eq!(shown_progress(Some(&progress("wuwa", 40.5)), "wuwa"), Some(("Installing", 40.5)));
        assert_eq!(shown_progress(Some(&progress("wuwa", 140.0)), "wuwa"), Some(("Installing", 100.0)));
        assert_eq!(shown_progress(Some(&progress("wuwa", -3.0)), "wuwa"), Some(("Installing", 0.0)));
        assert_eq!(shown_progress(Some(&progress("wuwa", f64::NAN)), "wuwa"), Some(("Installing", 0.0)));
        let card = card();
        assert_eq!((card.padding.left, card.padding.top, card.margin.bottom), (17.0, 13.0, Dim::Px(16.0)));
        assert_eq!(hidden().display, Display::None);
    }
}
